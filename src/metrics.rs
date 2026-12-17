//! Prometheus metrics in the classic text exposition format.
//!
//! Names, help texts, types and labels are the same as in the Python service, so existing
//! scrapes, dashboards and alerts keep working.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Same content type as the Python prometheus_client (0.27) sends for the text format.
pub const CONTENT_TYPE: &str = "text/plain; version=1.0.0; charset=utf-8";

#[derive(Default)]
pub struct Counter(AtomicU64);

impl Counter {
    pub fn inc(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
pub struct Gauge(AtomicU64);

impl Gauge {
    pub fn set(&self, value: u64) {
        self.0.store(value, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
pub struct Metrics {
    /// http_requests_total, keyed by (method, path, status)
    http_requests: Mutex<BTreeMap<(String, String, u16), u64>>,
    pub dns_lookups: Counter,
    pub dns_lookups_success: Counter,
    pub dns_lookups_failure: Counter,
    pub dns_cache_hits: Counter,
    pub dns_cache_misses: Counter,
    pub zone_lookups_success: Counter,
    pub zone_lookups_failure: Counter,
    pub dns_cache_size: Gauge,
}

impl Metrics {
    pub fn http_request(&self, method: &str, path: &str, status: u16) {
        let mut requests = self.http_requests.lock().unwrap_or_else(|e| e.into_inner());
        *requests
            .entry((method.to_string(), path.to_string(), status))
            .or_default() += 1;
    }

    pub fn render(&self) -> String {
        let mut out = String::new();

        header(
            &mut out,
            "http_requests_total",
            "Total number of HTTP requests",
            "counter",
        );
        let requests = self.http_requests.lock().unwrap_or_else(|e| e.into_inner());
        for ((method, path, status), value) in requests.iter() {
            let _ = writeln!(
                out,
                "http_requests_total{{method=\"{}\",path=\"{}\",status=\"{status}\"}} {value}.0",
                escape(method),
                escape(path),
            );
        }
        drop(requests);

        let counters: [(&str, &str, &Counter); 7] = [
            (
                "dns_lookups_total",
                "Total number of DNS lookups performed",
                &self.dns_lookups,
            ),
            (
                "dns_lookups_success_total",
                "Total number of successful DNS lookups",
                &self.dns_lookups_success,
            ),
            (
                "dns_lookups_failure_total",
                "Total number of failed DNS lookups",
                &self.dns_lookups_failure,
            ),
            (
                "dns_cache_hits_total",
                "Total number of DNS cache hits",
                &self.dns_cache_hits,
            ),
            (
                "dns_cache_misses_total",
                "Total number of DNS cache misses",
                &self.dns_cache_misses,
            ),
            (
                "zone_lookups_success_total",
                "Total number of successful zone lookups",
                &self.zone_lookups_success,
            ),
            (
                "zone_lookups_failure_total",
                "Total number of failed zone lookups",
                &self.zone_lookups_failure,
            ),
        ];
        for (name, help, counter) in counters {
            header(&mut out, name, help, "counter");
            let _ = writeln!(out, "{name} {}.0", counter.get());
        }

        header(
            &mut out,
            "dns_cache_size",
            "Current number of entries in DNS cache",
            "gauge",
        );
        let _ = writeln!(out, "dns_cache_size {}.0", self.dns_cache_size.get());
        out
    }
}

fn header(out: &mut String, name: &str, help: &str, kind: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

/// Escapes a label value (backslash, double quote and line feed).
fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_text_format() {
        let metrics = Metrics::default();
        metrics.http_request("GET", "/fqdn", 200);
        metrics.http_request("GET", "/fqdn", 200);
        metrics.http_request("GET", "/x\"y", 404);
        metrics.dns_lookups.inc();
        metrics.dns_cache_size.set(3);

        let text = metrics.render();
        assert!(text.contains("# TYPE http_requests_total counter\n"));
        assert!(text.contains("http_requests_total{method=\"GET\",path=\"/fqdn\",status=\"200\"} 2.0\n"));
        assert!(text.contains("http_requests_total{method=\"GET\",path=\"/x\\\"y\",status=\"404\"} 1.0\n"));
        assert!(text.contains("# HELP dns_lookups_total Total number of DNS lookups performed\n"));
        assert!(text.contains("dns_lookups_total 1.0\n"));
        assert!(text.contains("dns_cache_misses_total 0.0\n"));
        assert!(text.contains("# TYPE dns_cache_size gauge\ndns_cache_size 3.0\n"));
    }
}
