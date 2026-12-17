"""
Black-box HTTP contract tests for the lookup service.

The tests start the service as a subprocess and only talk HTTP to it, so they work for any
implementation. Set AZP_SERVICE_CMD to the command that starts the service, e.g.

    AZP_SERVICE_CMD=target/release/automatic-zone-placement pytest tests/contract

The service is started with PORT=<free port> and SUBNETS_FILE=<temporary file>.
"""

import http.client
import json
import os
import re
import shlex
import socket
import subprocess
import tempfile
import time

import pytest

SUBNETS = [
    {"CIDRBlock": "192.168.0.0/19", "AvailabilityZone": "eu-central-1b", "AvailabilityZoneId": "euc1-az3"},
    {"CIDRBlock": "192.168.32.0/19", "AvailabilityZone": "eu-central-1a", "AvailabilityZoneId": "euc1-az2"},
    # "localhost" resolves to 127.0.0.1, used for DNS based lookups without network access
    {"CIDRBlock": "127.0.0.0/8", "AvailabilityZone": "eu-central-1c", "AvailabilityZoneId": "euc1-az1"},
    {"CIDRBlock": "2001:db8::/32", "AvailabilityZone": "eu-central-1a", "AvailabilityZoneId": "euc1-az2"},
]

ZONE_1A = '{"zone": "eu-central-1a", "zoneId": "euc1-az2"}'
ZONE_1B = '{"zone": "eu-central-1b", "zoneId": "euc1-az3"}'
ZONE_1C = '{"zone": "eu-central-1c", "zoneId": "euc1-az1"}'

SERVICE_CMD = os.environ.get("AZP_SERVICE_CMD")
pytestmark = pytest.mark.skipif(not SERVICE_CMD, reason="AZP_SERVICE_CMD not set")


def _free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _start(subnets_content, extra_env=None):
    """Starts the service, returns (process, port, subnets_path)."""
    fd, subnets_path = tempfile.mkstemp(suffix=".json")
    with os.fdopen(fd, "w") as f:
        f.write(subnets_content)
    port = _free_port()
    env = dict(os.environ, PORT=str(port), SUBNETS_FILE=subnets_path, LOG_LEVEL="DEBUG")
    env.update(extra_env or {})
    proc = subprocess.Popen(
        shlex.split(SERVICE_CMD), env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
    )
    return proc, port, subnets_path


def _wait_ready(proc, port, timeout=15):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"service exited with {proc.returncode}:\n{proc.stdout.read()}")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError("service did not start in time")


@pytest.fixture(scope="module")
def service():
    proc, port, subnets_path = _start(json.dumps(SUBNETS), {"DNS_CACHE_TTL": "300", "DNS_CACHE_MAXSIZE": "100"})
    try:
        _wait_ready(proc, port)
        yield port
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
        os.unlink(subnets_path)


def request(port, path, method="GET"):
    """Sends a request with the path exactly as given. Returns (status, content_type, body)."""
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        conn.request(method, path)
        resp = conn.getresponse()
        return resp.status, resp.getheader("Content-Type"), resp.read().decode()
    finally:
        conn.close()


def metric(port, name, labels=None):
    """Returns the value of a metric sample from /metrics (0 if absent)."""
    _, _, body = request(port, "/metrics")
    label_str = ""
    if labels:
        label_str = "{" + ",".join(f'{k}="{v}"' for k, v in labels.items()) + "}"
    m = re.search(r"^" + re.escape(name + label_str) + r" (\S+)$", body, re.M)
    return float(m.group(1)) if m else 0.0


# --- health -------------------------------------------------------------------------------------

@pytest.mark.parametrize("path", ["/healthz", "/readyz"])
def test_health(service, path):
    assert request(service, path) == (200, "application/json", '{"status": "ok"}')


# --- /ip/ ---------------------------------------------------------------------------------------

@pytest.mark.parametrize("path,status,body", [
    ("/ip/192.168.0.10", 200, ZONE_1B),
    ("/ip/192.168.33.1", 200, ZONE_1A),
    ("/ip/2001:db8::1", 200, ZONE_1A),
    ("/ip/10.0.0.1", 404, '{"error": "Zone not found for the given IP"}'),
    ("/ip/fd00::1", 404, '{"error": "Zone not found for the given IP"}'),
    ("/ip/not-an-ip", 400, '{"error": "Invalid IP address format"}'),
    ("/ip/192.168.0.300", 400, '{"error": "Invalid IP address format"}'),
    ("/ip/", 404, '{"error": "Not Found. Please provide an IP address in the path, e.g., /ip/192.168.0.1"}'),
])
def test_ip(service, path, status, body):
    assert request(service, path) == (status, "application/json", body)


# --- /fqdn/ -------------------------------------------------------------------------------------

@pytest.mark.parametrize("path,status,body", [
    ("/fqdn/localhost", 200, ZONE_1C),
    ("/fqdn/LOCALHOST", 200, ZONE_1C),
    ("/fqdn/192.168.0.10", 200, ZONE_1B),
    ("/fqdn/2001:db8::1", 200, ZONE_1A),
    ("/fqdn/10.0.0.1", 404, '{"error": "Zone not found for the given IP"}'),
    ("/fqdn/nonexistent.invalid", 404, '{"error": "FQDN not found or could not be resolved"}'),
    ("/fqdn/invalid_host!", 400, '{"error": "Invalid FQDN format"}'),
    ("/fqdn/-start.example.com", 400, '{"error": "Invalid FQDN format"}'),
    ("/fqdn/end-.example.com", 400, '{"error": "Invalid FQDN format"}'),
    ("/fqdn/a..b", 400, '{"error": "Invalid FQDN format"}'),
    ("/fqdn/trailing.dot.", 400, '{"error": "Invalid FQDN format"}'),
    ("/fqdn/" + "a" * 64 + ".com", 400, '{"error": "Invalid FQDN format"}'),
    ("/fqdn/" + ".".join(["a" * 63] * 4), 400, '{"error": "Invalid FQDN format"}'),  # 255 chars
    ("/fqdn/a/b", 400, '{"error": "Invalid FQDN format"}'),
    ("/fqdn/localhost?x=1", 400, '{"error": "Invalid FQDN format"}'),
    ("/fqdn/", 404, '{"error": "Not Found. Please provide a FQDN or IP address in the path, e.g., /fqdn/my.database.com"}'),
])
def test_fqdn(service, path, status, body):
    assert request(service, path) == (status, "application/json", body)


def test_fqdn_max_length_label_is_valid(service):
    # 63 character labels are valid, the name is resolved (and fails) instead of being rejected
    status, _, body = request(service, "/fqdn/" + "a" * 63 + ".invalid")
    assert (status, body) == (404, '{"error": "FQDN not found or could not be resolved"}')


# --- unknown paths and methods ------------------------------------------------------------------

@pytest.mark.parametrize("path", ["/", "/unknown", "/host/localhost", "/localhost", "/healthz?probe=1", "/FQDN/localhost"])
def test_unknown_paths(service, path):
    assert request(service, path) == (
        404, "application/json", '{"error": "Not Found. Please use /fqdn/<hostname_or_ip> or /ip/<ip_address>"}'
    )


@pytest.mark.parametrize("method", ["POST", "PUT", "DELETE"])
def test_unsupported_methods(service, method):
    status, _, _ = request(service, "/healthz", method)
    assert status == 501


# --- cache --------------------------------------------------------------------------------------

def test_cache_stats_and_reset(service):
    status, ctype, body = request(service, "/cache/reset")
    assert (status, ctype, body) == (200, "application/json", '{"status": "cache reseted"}')
    assert request(service, "/cache/stats")[2] == '{"total_entries": 0, "entries": [], "maxsize": 100, "ttl": 300}'

    request(service, "/fqdn/localhost")
    request(service, "/fqdn/192.168.0.10")       # IPs are not cached
    request(service, "/fqdn/nonexistent.invalid")  # failures are not cached

    assert request(service, "/cache/stats") == (
        200, "application/json", '{"total_entries": 1, "entries": ["localhost"], "maxsize": 100, "ttl": 300}'
    )
    assert metric(service, "dns_cache_size") == 1

    request(service, "/cache/reset")
    assert request(service, "/cache/stats")[2] == '{"total_entries": 0, "entries": [], "maxsize": 100, "ttl": 300}'
    assert metric(service, "dns_cache_size") == 0


def test_dns_cache_hits_and_misses(service):
    request(service, "/cache/reset")
    lookups, hits, misses = (metric(service, n) for n in ("dns_lookups_total", "dns_cache_hits_total", "dns_cache_misses_total"))

    request(service, "/fqdn/localhost")  # miss -> DNS lookup
    request(service, "/fqdn/localhost")  # hit

    assert metric(service, "dns_lookups_total") == lookups + 1
    assert metric(service, "dns_cache_misses_total") == misses + 1
    assert metric(service, "dns_cache_hits_total") == hits + 1


# --- metrics ------------------------------------------------------------------------------------

METRIC_NAMES = [
    "http_requests_total", "dns_lookups_total", "dns_lookups_success_total", "dns_lookups_failure_total",
    "dns_cache_hits_total", "dns_cache_misses_total", "zone_lookups_success_total", "zone_lookups_failure_total",
    "dns_cache_size",
]


def test_metrics_format(service):
    status, ctype, body = request(service, "/metrics")
    assert status == 200
    assert ctype.startswith("text/plain")
    for name in METRIC_NAMES:
        base = name[:-len("_total")] if name.endswith("_total") else name
        assert re.search(rf"^# TYPE ({re.escape(name)}|{re.escape(base)}) (counter|gauge)$", body, re.M), name


def test_request_counter_labels(service):
    def count(path, status):
        return metric(service, "http_requests_total", {"method": "GET", "path": path, "status": status})

    cases = [
        ("/fqdn/192.168.0.10", "/fqdn", "200"),   # IP via /fqdn/ counts as /fqdn
        ("/ip/192.168.0.10", "/ip", "200"),
        ("/fqdn/localhost", "/fqdn", "200"),
        ("/fqdn/bad_host!", "/fqdn", "400"),
        ("/ip/10.0.0.1", "/ip", "404"),
        ("/healthz", "/healthz", "200"),
        ("/cache/stats", "/cache/stats", "200"),
    ]
    for path, label, status in cases:
        before = count(label, status)
        request(service, path)
        assert count(label, status) == before + 1, path


def test_zone_and_dns_counters(service):
    request(service, "/cache/reset")
    names = ["zone_lookups_success_total", "zone_lookups_failure_total", "dns_lookups_success_total", "dns_lookups_failure_total"]
    before = {n: metric(service, n) for n in names}

    request(service, "/ip/192.168.0.10")           # zone success
    request(service, "/ip/10.0.0.1")               # zone failure
    request(service, "/fqdn/localhost")            # dns success + zone success
    request(service, "/fqdn/nonexistent.invalid")  # dns failure

    assert metric(service, "zone_lookups_success_total") == before["zone_lookups_success_total"] + 2
    assert metric(service, "zone_lookups_failure_total") == before["zone_lookups_failure_total"] + 1
    assert metric(service, "dns_lookups_success_total") == before["dns_lookups_success_total"] + 1
    assert metric(service, "dns_lookups_failure_total") == before["dns_lookups_failure_total"] + 1


# --- startup ------------------------------------------------------------------------------------

@pytest.mark.parametrize("content", [
    "not json",
    '[{"CIDRBlock": "192.168.0.0/19", "AvailabilityZone": "eu-central-1a"}]',   # missing key
    '[{"CIDRBlock": "not-a-cidr", "AvailabilityZone": "a", "AvailabilityZoneId": "b"}]',
    '[{"CIDRBlock": "192.168.0.1/19", "AvailabilityZone": "a", "AvailabilityZoneId": "b"}]',  # host bits set
])
def test_invalid_subnets_file_exits_with_error(content):
    proc, _, subnets_path = _start(content)
    try:
        assert proc.wait(timeout=15) == 1
    finally:
        os.unlink(subnets_path)


def test_missing_subnets_file_path_exits_with_error():
    env = dict(os.environ, PORT=str(_free_port()), SUBNETS_FILE="/nonexistent/subnets.json")
    proc = subprocess.run(shlex.split(SERVICE_CMD), env=env, capture_output=True, timeout=15)
    assert proc.returncode == 1


def test_sigterm_shuts_down_gracefully():
    proc, port, subnets_path = _start(json.dumps(SUBNETS))
    try:
        _wait_ready(proc, port)
        proc.terminate()
        assert proc.wait(timeout=10) == 0
    finally:
        if proc.poll() is None:
            proc.kill()
        os.unlink(subnets_path)
