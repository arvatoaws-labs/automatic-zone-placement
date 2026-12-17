//! HTTP API, compatible with the Python lookup service (2.x).
//!
//! | Path | Response |
//! |---|---|
//! | `/healthz`, `/readyz` | `{"status": "ok"}` |
//! | `/fqdn/<fqdn or ip>` | zone of the address (FQDNs are resolved via DNS, IPs are looked up directly) |
//! | `/ip/<ip>` | zone of the address |
//! | `/cache/stats`, `/cache/reset` | DNS cache statistics / clear the DNS cache |
//! | `/metrics` | Prometheus metrics |

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tracing::{debug, error, info, warn};

use crate::dns_cache::DnsCache;
use crate::metrics::{self, Metrics};
use crate::resolver::Resolver;
use crate::subnets::Subnets;

pub struct AppState {
    pub subnets: Subnets,
    pub cache: DnsCache,
    pub cache_ttl: Duration,
    pub metrics: Metrics,
    pub resolver: Arc<dyn Resolver>,
}

pub fn router(state: Arc<AppState>) -> Router {
    // All routing is done by hand: paths are matched exactly as sent (no percent-decoding,
    // query strings are part of the path), like in the Python service.
    Router::new().fallback(handle).with_state(state)
}

async fn handle(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let method = request.method().clone();
    let path = request
        .uri()
        .path_and_query()
        .map_or_else(|| request.uri().path().to_string(), |pq| pq.as_str().to_string());

    let response = if method == Method::GET {
        route(&state, &path).await
    } else {
        // http.server answers unsupported methods with 501 and does not count them.
        Response::builder()
            .status(StatusCode::NOT_IMPLEMENTED)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from("Unsupported method"))
            .expect("static response")
    };
    info!("{method} {path} {}", response.status().as_u16());
    response
}

async fn route(state: &AppState, path: &str) -> Response {
    match path {
        "/healthz" | "/readyz" => {
            state.metrics.http_request("GET", path, 200);
            return json_response(200, json!({"status": "ok"}));
        }
        "/metrics" => {
            // Render first, then count: the scrape is included in the next one (same as before).
            let body = state.metrics.render();
            state.metrics.http_request("GET", "/metrics", 200);
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, metrics::CONTENT_TYPE)
                .body(Body::from(body))
                .expect("static response");
        }
        "/cache/stats" => {
            let entries = state.cache.entries();
            state.metrics.http_request("GET", "/cache/stats", 200);
            return json_response(
                200,
                json!({
                    "total_entries": entries.len(),
                    "entries": entries,
                    "maxsize": state.cache.maxsize(),
                    "ttl": state.cache_ttl.as_secs(),
                }),
            );
        }
        "/cache/reset" => {
            state.cache.clear();
            state.metrics.dns_cache_size.set(0);
            info!("DNS cache has been reset.");
            state.metrics.http_request("GET", "/cache/reset", 200);
            return json_response(200, json!({"status": "cache reseted"}));
        }
        _ => {}
    }

    if let Some(value) = path.strip_prefix("/ip/") {
        if value.is_empty() {
            return error_response(
                state,
                "/ip",
                404,
                "Not Found. Please provide an IP address in the path, e.g., /ip/192.168.0.1",
            );
        }
        return ip_lookup(state, value, "/ip");
    }

    if let Some(value) = path.strip_prefix("/fqdn/") {
        if value.is_empty() {
            return error_response(
                state,
                "/fqdn",
                404,
                "Not Found. Please provide a FQDN or IP address in the path, e.g., /fqdn/my.database.com",
            );
        }
        // IP addresses are looked up directly, without DNS. The request is still counted
        // under /fqdn, the endpoint the client called.
        if value.parse::<IpAddr>().is_ok() {
            return ip_lookup(state, value, "/fqdn");
        }
        return fqdn_lookup(state, value).await;
    }

    error_response(
        state,
        path,
        404,
        "Not Found. Please use /fqdn/<hostname_or_ip> or /ip/<ip_address>",
    )
}

/// Looks up the zone of an IP address. `metric_path` is the endpoint the client called (/ip or
/// /fqdn), used as the "path" label of http_requests_total.
fn ip_lookup(state: &AppState, value: &str, metric_path: &str) -> Response {
    info!("Received lookup request for IP: {value}");
    match value.parse::<IpAddr>() {
        Ok(ip) => zone_response(state, ip, metric_path, "Zone not found for the given IP"),
        Err(_) => {
            warn!("Invalid IP address format: {value}");
            error_response(state, metric_path, 400, "Invalid IP address format")
        }
    }
}

async fn fqdn_lookup(state: &AppState, fqdn: &str) -> Response {
    if !is_valid_fqdn(fqdn) {
        warn!("Invalid FQDN format: {fqdn}");
        return error_response(state, "/fqdn", 400, "Invalid FQDN format");
    }

    info!("Received lookup request for FQDN: {fqdn}");
    match resolve_cached(state, fqdn).await {
        Some(ip) => {
            info!("Resolved {fqdn} to IP address: {ip}");
            zone_response(state, ip, "/fqdn", "Zone not found for the given FQDN's IP")
        }
        None => error_response(state, "/fqdn", 404, "FQDN not found or could not be resolved"),
    }
}

async fn resolve_cached(state: &AppState, fqdn: &str) -> Option<IpAddr> {
    if let Some(ip) = state.cache.get(fqdn) {
        debug!("DNS cache hit for {fqdn}: {ip}");
        state.metrics.dns_cache_hits.inc();
        return Some(ip);
    }
    state.metrics.dns_cache_misses.inc();

    state.metrics.dns_lookups.inc();
    match state.resolver.resolve_ipv4(fqdn).await {
        Some(ip) => {
            state.metrics.dns_lookups_success.inc();
            debug!("Resolved lookup request for FQDN from DNS: {fqdn} -> {ip}");
            let size = state.cache.set(fqdn, ip);
            state.metrics.dns_cache_size.set(size as u64);
            Some(ip)
        }
        None => {
            error!("DNS lookup failed for FQDN: {fqdn}");
            state.metrics.dns_lookups_failure.inc();
            None
        }
    }
}

fn zone_response(state: &AppState, ip: IpAddr, metric_path: &str, not_found: &str) -> Response {
    match state.subnets.zone_for(ip) {
        Some(zone) => {
            info!(
                "Found matching zone data for IP {ip}, zone: {}, zoneId: {}",
                zone.name, zone.id
            );
            state.metrics.zone_lookups_success.inc();
            state.metrics.http_request("GET", metric_path, 200);
            json_response(200, json!({"zone": zone.name, "zoneId": zone.id}))
        }
        None => {
            warn!("No matching zone found for IP {ip}");
            state.metrics.zone_lookups_failure.inc();
            error_response(state, metric_path, 404, not_found)
        }
    }
}

/// RFC 1123 host name: labels of 1-63 letters, digits and hyphens, not starting or ending with a
/// hyphen, separated by dots, at most 253 characters, no trailing dot.
pub fn is_valid_fqdn(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|label| {
            let bytes = label.as_bytes();
            (1..=63).contains(&bytes.len())
                && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
                && bytes[0] != b'-'
                && bytes[bytes.len() - 1] != b'-'
        })
}

fn error_response(state: &AppState, metric_path: &str, status: u16, message: &str) -> Response {
    state.metrics.http_request("GET", metric_path, status);
    json_response(status, json!({"error": message}))
}

fn json_response(status: u16, value: Value) -> Response {
    (
        StatusCode::from_u16(status).expect("valid status"),
        [(header::CONTENT_TYPE, "application/json")],
        python_json(&value),
    )
        .into_response()
}

/// Serializes JSON like Python's `json.dumps()` with default separators (`", "` and `": "`), so
/// responses are byte-for-byte identical to the Python service.
fn python_json(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out);
    out
}

fn write_python_json(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&python_string(key));
                out.push_str(": ");
                write_python_json(item, out);
            }
            out.push('}');
        }
        Value::String(s) => out.push_str(&python_string(s)),
        other => out.push_str(&other.to_string()),
    }
}

/// JSON string with non-ASCII characters escaped as \uXXXX (Python's ensure_ascii=True).
fn python_string(s: &str) -> String {
    let encoded = serde_json::to_string(s).expect("string serialization");
    let mut out = String::with_capacity(encoded.len());
    for c in encoded.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fqdn_validation() {
        for valid in [
            "localhost",
            "db.example.com",
            "a-b.c",
            "A1.b2",
            &"a".repeat(63),
            "123.example",
        ] {
            assert!(is_valid_fqdn(valid), "{valid}");
        }
        let too_long = vec!["a".repeat(63); 4].join(".");
        for invalid in [
            "",
            "-a.com",
            "a-.com",
            "a..b",
            "trailing.",
            ".leading",
            "a_b.com",
            "a!b",
            "a/b",
            "a b",
            "ä.com",
            &"a".repeat(64),
            &too_long,
        ] {
            assert!(!is_valid_fqdn(invalid), "{invalid}");
        }
    }

    #[test]
    fn json_like_python() {
        let value = json!({"zone": "eu-central-1a", "zoneId": "euc1-az2"});
        assert_eq!(
            python_json(&value),
            r#"{"zone": "eu-central-1a", "zoneId": "euc1-az2"}"#
        );
        let value = json!({"total_entries": 2, "entries": ["a", "b"], "maxsize": 10, "ttl": 300});
        assert_eq!(
            python_json(&value),
            r#"{"total_entries": 2, "entries": ["a", "b"], "maxsize": 10, "ttl": 300}"#
        );
        assert_eq!(python_json(&json!({"entries": []})), r#"{"entries": []}"#);
        assert_eq!(python_json(&json!("ä\"\n😀")), r#""\u00e4\"\n\ud83d\ude00""#);
    }
}
