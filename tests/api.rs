//! Black-box API tests (port of the HTTP contract tests).
//!
//! These start the service binary and only talk HTTP to it, so they pin down the public
//! behaviour of every endpoint, status code, response body and metric.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const PORTAL: &str = env!("CARGO_BIN_EXE_automatic-zone-placement");
static SERVICE_ID: AtomicU64 = AtomicU64::new(0);

const SUBNETS: &str = r##"[
    {"CIDRBlock": "192.168.0.0/19", "AvailabilityZone": "eu-central-1b", "AvailabilityZoneId": "euc1-az3"},
    {"CIDRBlock": "192.168.32.0/19", "AvailabilityZone": "eu-central-1a", "AvailabilityZoneId": "euc1-az2"},
    {"CIDRBlock": "127.0.0.0/8", "AvailabilityZone": "eu-central-1c", "AvailabilityZoneId": "euc1-az1"},
    {"CIDRBlock": "2001:db8::/32", "AvailabilityZone": "eu-central-1a", "AvailabilityZoneId": "euc1-az2"}
]"##;

const ZONE_1A: &str = r#"{"zone": "eu-central-1a", "zoneId": "euc1-az2"}"#;
const ZONE_1B: &str = r#"{"zone": "eu-central-1b", "zoneId": "euc1-az3"}"#;
const ZONE_1C: &str = r#"{"zone": "eu-central-1c", "zoneId": "euc1-az1"}"#;

/// A running service on an ephemeral port, killed on drop.
struct Service {
    port: u16,
    child: Option<std::process::Child>,
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Service {
    fn spawn() -> Self {
        let id = SERVICE_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("azp-api-test-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("subnets.json");
        std::fs::write(&file, SUBNETS).unwrap();

        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut child = Command::new(PORTAL)
            .env("PORT", port.to_string())
            .env("SUBNETS_FILE", &file)
            .env("DNS_CACHE_TTL", "300")
            .env("DNS_CACHE_MAXSIZE", "100")
            .env("LOG_LEVEL", "ERROR")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(code) = child.try_wait().ok().flatten().and_then(|st| st.code()) {
                panic!("service exited early with {code}");
            }
            if port_open(port) {
                break;
            }
            assert!(Instant::now() < deadline, "service did not start in time");
            thread::sleep(Duration::from_millis(50));
        }
        Self {
            port,
            child: Some(child),
        }
    }

    /// Returns (status, content-type, body) for a GET with the path exactly as given.
    fn get(&self, path: &str) -> (u16, Option<String>, String) {
        request(self.port, "GET", path).unwrap_or_else(|e| panic!("request {path}: {e}"))
    }
}

/// Minimal HTTP/1.1 client: one request, connection closed by the server.
/// Connect errors are retried briefly, the service may still be binding the port.
fn request(port: u16, method: &str, path: &str) -> Result<(u16, Option<String>, String), String> {
    let mut stream = None;
    let mut last_error = String::new();
    for _ in 0..20 {
        match std::net::TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => {
                last_error = e.to_string();
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let mut stream = match stream {
        Some(s) => s,
        None => return Err(last_error),
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    let request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).map_err(|e| e.to_string())?;

    let mut raw = String::new();
    stream.read_to_string(&mut raw).map_err(|e| e.to_string())?;
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let mut lines = head.lines();
    let status_line = lines.next().ok_or("empty response")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("malformed status line")?
        .parse()
        .map_err(|e: std::num::ParseIntError| e.to_string())?;
    let content_type = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.trim().to_string());
    Ok((status, content_type, body.to_string()))
}

fn port_open(port: u16) -> bool {
    let addr = std::net::SocketAddr::new("127.0.0.1".parse().unwrap(), port);
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

/// Returns the value of a metric sample (0 if absent).
fn metric(port: u16, name: &str, labels: &[(&str, &str)]) -> f64 {
    let (_, _, body) = request(port, "GET", "/metrics").expect("metrics");
    let mut sample = name.to_string();
    if !labels.is_empty() {
        sample.push('{');
        sample.push_str(
            &labels
                .iter()
                .map(|(k, v)| format!("{k}=\"{v}\""))
                .collect::<Vec<_>>()
                .join(","),
        );
        sample.push('}');
    }
    body.lines()
        .find_map(|line| line.strip_prefix(&sample))
        .and_then(|rest| rest.trim().parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn count(port: u16, path: &str, status: &str) -> f64 {
    metric(
        port,
        "http_requests_total",
        &[("method", "GET"), ("path", path), ("status", status)],
    )
}

// ---------- health ----------

#[test]
fn health_and_readiness() {
    let s = Service::spawn();
    for path in ["/healthz", "/readyz"] {
        let (status, ctype, body) = s.get(path);
        assert_eq!(
            (status, ctype.as_deref(), body.as_str()),
            (200, Some("application/json"), r#"{"status": "ok"}"#)
        );
    }
}

// ---------- /ip/ ----------

#[test]
fn ip() {
    let s = Service::spawn();
    for (path, expected_status, expected_body) in [
        ("/ip/192.168.0.10", 200, ZONE_1B),
        ("/ip/192.168.33.1", 200, ZONE_1A),
        ("/ip/2001:db8::1", 200, ZONE_1A),
        (
            "/ip/10.0.0.1",
            404,
            r#"{"error": "Zone not found for the given IP"}"#,
        ),
        (
            "/ip/fd00::1",
            404,
            r#"{"error": "Zone not found for the given IP"}"#,
        ),
        ("/ip/not-an-ip", 400, r#"{"error": "Invalid IP address format"}"#),
        (
            "/ip/192.168.0.300",
            400,
            r#"{"error": "Invalid IP address format"}"#,
        ),
        (
            "/ip/",
            404,
            r#"{"error": "Not Found. Please provide an IP address in the path, e.g., /ip/192.168.0.1"}"#,
        ),
    ] {
        let (st, ctype, body) = s.get(path);
        assert_eq!(
            (st, ctype.as_deref(), body.as_str()),
            (expected_status, Some("application/json"), expected_body),
            "{path}"
        );
    }
}

// ---------- /fqdn/ ----------

#[test]
fn fqdn() {
    let s = Service::spawn();
    for (path, expected_status, expected_body) in [
        ("/fqdn/localhost", 200, ZONE_1C),
        ("/fqdn/LOCALHOST", 200, ZONE_1C),
        ("/fqdn/192.168.0.10", 200, ZONE_1B),
        ("/fqdn/2001:db8::1", 200, ZONE_1A),
        (
            "/fqdn/10.0.0.1",
            404,
            r#"{"error": "Zone not found for the given IP"}"#,
        ),
        (
            "/fqdn/nonexistent.invalid",
            404,
            r#"{"error": "FQDN not found or could not be resolved"}"#,
        ),
        ("/fqdn/invalid_host!", 400, r#"{"error": "Invalid FQDN format"}"#),
        (
            "/fqdn/-start.example.com",
            400,
            r#"{"error": "Invalid FQDN format"}"#,
        ),
        (
            "/fqdn/end-.example.com",
            400,
            r#"{"error": "Invalid FQDN format"}"#,
        ),
        ("/fqdn/a..b", 400, r#"{"error": "Invalid FQDN format"}"#),
        ("/fqdn/trailing.dot.", 400, r#"{"error": "Invalid FQDN format"}"#),
        ("/fqdn/a/b", 400, r#"{"error": "Invalid FQDN format"}"#),
        ("/fqdn/localhost?x=1", 400, r#"{"error": "Invalid FQDN format"}"#),
        (
            "/fqdn/",
            404,
            r#"{"error": "Not Found. Please provide a FQDN or IP address in the path, e.g., /fqdn/my.database.com"}"#,
        ),
    ] {
        let (st, ctype, body) = s.get(path);
        assert_eq!(
            (st, ctype.as_deref(), body.as_str()),
            (expected_status, Some("application/json"), expected_body),
            "{path}"
        );
    }
    // 64 char labels and 255 char names are rejected
    for name in ["a".repeat(64) + ".com", vec!["a".repeat(63); 4].join(".")] {
        let (st, _, body) = s.get(&format!("/fqdn/{name}"));
        assert_eq!(st, 400, "{name}");
        assert_eq!(body, r#"{"error": "Invalid FQDN format"}"#, "{name}");
    }
    // 63 char labels are valid, they are resolved (and fail) instead of being rejected
    let (st, _, body) = s.get(&format!("/fqdn/{}", "a".repeat(63) + ".invalid"));
    assert_eq!(st, 404);
    assert_eq!(body, r#"{"error": "FQDN not found or could not be resolved"}"#);
}

// ---------- unknown paths and methods ----------

#[test]
fn unknown_paths() {
    let s = Service::spawn();
    for path in [
        "/",
        "/unknown",
        "/host/localhost",
        "/localhost",
        "/healthz?probe=1",
        "/FQDN/localhost",
    ] {
        let (status, ctype, body) = s.get(path);
        assert_eq!(
            (status, ctype.as_deref(), body.as_str()),
            (
                404,
                Some("application/json"),
                r#"{"error": "Not Found. Please use /fqdn/<hostname_or_ip> or /ip/<ip_address>"}"#
            ),
            "{path}"
        );
    }
}

#[test]
fn unsupported_methods() {
    let s = Service::spawn();
    for method in ["POST", "PUT", "DELETE"] {
        let status = request(s.port, method, "/healthz").unwrap().0;
        assert_eq!(status, 501, "{method}");
    }
}

// ---------- cache ----------

#[test]
fn cache_stats_and_reset() {
    let s = Service::spawn();
    let (status, ctype, body) = s.get("/cache/reset");
    assert_eq!(
        (status, ctype.as_deref(), body.as_str()),
        (200, Some("application/json"), r#"{"status": "cache reseted"}"#)
    );
    assert_eq!(
        s.get("/cache/stats").2,
        r#"{"total_entries": 0, "entries": [], "maxsize": 100, "ttl": 300}"#
    );

    s.get("/fqdn/localhost");
    s.get("/fqdn/192.168.0.10"); // IPs are not cached
    s.get("/fqdn/nonexistent.invalid"); // failures are not cached

    assert_eq!(
        s.get("/cache/stats").2,
        r#"{"total_entries": 1, "entries": ["localhost"], "maxsize": 100, "ttl": 300}"#
    );
    assert_eq!(metric(s.port, "dns_cache_size", &[]), 1.0);

    s.get("/cache/reset");
    assert_eq!(
        s.get("/cache/stats").2,
        r#"{"total_entries": 0, "entries": [], "maxsize": 100, "ttl": 300}"#
    );
    assert_eq!(metric(s.port, "dns_cache_size", &[]), 0.0);
}

#[test]
fn dns_cache_hits_and_misses() {
    let s = Service::spawn();
    s.get("/cache/reset");
    let lookups = metric(s.port, "dns_lookups_total", &[]);
    let hits = metric(s.port, "dns_cache_hits_total", &[]);
    let misses = metric(s.port, "dns_cache_misses_total", &[]);

    s.get("/fqdn/localhost"); // miss -> DNS lookup
    s.get("/fqdn/localhost"); // hit

    assert_eq!(metric(s.port, "dns_lookups_total", &[]), lookups + 1.0);
    assert_eq!(metric(s.port, "dns_cache_misses_total", &[]), misses + 1.0);
    assert_eq!(metric(s.port, "dns_cache_hits_total", &[]), hits + 1.0);
}

// ---------- metrics ----------

#[test]
fn metrics_format() {
    let s = Service::spawn();
    let (status, ctype, body) = s.get("/metrics");
    assert_eq!(status, 200);
    assert!(ctype.unwrap().starts_with("text/plain"));
    for name in [
        "http_requests_total",
        "dns_lookups_total",
        "dns_lookups_success_total",
        "dns_lookups_failure_total",
        "dns_cache_hits_total",
        "dns_cache_misses_total",
        "zone_lookups_success_total",
        "zone_lookups_failure_total",
        "dns_cache_size",
    ] {
        let base = name.strip_suffix("_total").unwrap_or(name);
        let found = body.lines().any(|l| {
            (l.starts_with(&format!("# TYPE {name} ")) || l.starts_with(&format!("# TYPE {base} ")))
                && (l.ends_with(" counter") || l.ends_with(" gauge"))
        });
        assert!(found, "missing # TYPE line for {name}");
    }
}

#[test]
fn request_counter_labels() {
    let s = Service::spawn();
    for (path, label, status) in [
        ("/fqdn/192.168.0.10", "/fqdn", "200"), // IP via /fqdn/ counts as /fqdn
        ("/ip/192.168.0.10", "/ip", "200"),
        ("/fqdn/localhost", "/fqdn", "200"),
        ("/fqdn/bad_host!", "/fqdn", "400"),
        ("/ip/10.0.0.1", "/ip", "404"),
        ("/healthz", "/healthz", "200"),
        ("/cache/stats", "/cache/stats", "200"),
    ] {
        let before = count(s.port, label, status);
        s.get(path);
        assert_eq!(count(s.port, label, status), before + 1.0, "{path}");
    }
}

#[test]
fn zone_and_dns_counters() {
    let s = Service::spawn();
    s.get("/cache/reset");
    let before = |name: &str| metric(s.port, name, &[]);
    let zone_ok = before("zone_lookups_success_total");
    let zone_err = before("zone_lookups_failure_total");
    let dns_ok = before("dns_lookups_success_total");
    let dns_err = before("dns_lookups_failure_total");

    s.get("/ip/192.168.0.10"); // zone success
    s.get("/ip/10.0.0.1"); // zone failure
    s.get("/fqdn/localhost"); // dns success + zone success
    s.get("/fqdn/nonexistent.invalid"); // dns failure

    assert_eq!(before("zone_lookups_success_total"), zone_ok + 2.0);
    assert_eq!(before("zone_lookups_failure_total"), zone_err + 1.0);
    assert_eq!(before("dns_lookups_success_total"), dns_ok + 1.0);
    assert_eq!(before("dns_lookups_failure_total"), dns_err + 1.0);
}

// ---------- startup ----------

fn spawn_exiting(subnets: &str) -> std::io::Result<std::process::Output> {
    let id = SERVICE_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("azp-api-test-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("subnets.json");
    std::fs::write(&file, subnets)?;
    Command::new(PORTAL)
        .env("PORT", "0")
        .env("SUBNETS_FILE", &file)
        .env("LOG_LEVEL", "ERROR")
        .output()
}

#[test]
fn invalid_subnets_file_exits_with_error() {
    for (name, content) in [
        ("not json", "not json"),
        (
            "missing key",
            r#"[{"CIDRBlock": "192.168.0.0/19", "AvailabilityZone": "eu-central-1a"}]"#,
        ),
        (
            "not a cidr",
            r#"[{"CIDRBlock": "not-a-cidr", "AvailabilityZone": "a", "AvailabilityZoneId": "b"}]"#,
        ),
        (
            "host bits set",
            r#"[{"CIDRBlock": "192.168.0.1/19", "AvailabilityZone": "a", "AvailabilityZoneId": "b"}]"#,
        ),
    ] {
        let output = spawn_exiting(content).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(output.status.code(), Some(1), "{name} should exit with 1");
    }
}

#[test]
fn missing_subnets_file_exits_with_error() {
    let output = Command::new(PORTAL)
        .env("PORT", "0")
        .env("SUBNETS_FILE", "/nonexistent/subnets.json")
        .env("LOG_LEVEL", "ERROR")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn sigterm_shuts_down_gracefully() {
    let mut s = Service::spawn();
    let child = s.child.as_mut().unwrap();
    let pid = child.id() as i32;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    assert_eq!(child.wait().unwrap().code(), Some(0));
}
