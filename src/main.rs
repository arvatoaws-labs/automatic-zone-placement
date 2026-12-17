//! Automatic zone placement lookup service.
//!
//! Maps an FQDN or IP address to the availability zone of the subnet it belongs to.
//!
//! Environment variables:
//! - `PORT` (default 8080)
//! - `SUBNETS_FILE` (default `subnets.json`)
//! - `LOG_LEVEL`: DEBUG, INFO (default), WARNING, ERROR, CRITICAL
//! - `DNS_CACHE_TTL` in seconds (default 300), `DNS_CACHE_MAXSIZE` (default 1000)
//!
//! `automatic-zone-placement healthcheck` checks `http://127.0.0.1:$PORT/healthz` and exits
//! with 0 if it answers 200, for container health checks in images without a shell.

mod api;
mod dns_cache;
mod metrics;
mod resolver;
mod subnets;

use std::net::{Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{error, info, warn};
use tracing_subscriber::filter::LevelFilter;

use crate::api::AppState;
use crate::dns_cache::DnsCache;
use crate::metrics::Metrics;
use crate::resolver::SystemResolver;
use crate::subnets::Subnets;

fn main() -> ExitCode {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start the async runtime");

    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        return runtime.block_on(healthcheck());
    }
    runtime.block_on(run())
}

async fn run() -> ExitCode {
    init_logging();

    let port: u16 = match env_parse("PORT", 8080) {
        Ok(port) => port,
        Err(e) => return fail(&e),
    };
    let ttl: u64 = match env_parse("DNS_CACHE_TTL", 300) {
        Ok(ttl) => ttl,
        Err(e) => return fail(&e),
    };
    let maxsize: usize = match env_parse("DNS_CACHE_MAXSIZE", 1000) {
        Ok(maxsize) => maxsize,
        Err(e) => return fail(&e),
    };
    info!("DNS cache initialized with TTL: {ttl} seconds, max size: {maxsize}");

    let subnets_file = PathBuf::from(std::env::var("SUBNETS_FILE").unwrap_or_else(|_| "subnets.json".into()));
    if !subnets_file.exists() {
        return fail(&format!("Subnet file {} not found.", subnets_file.display()));
    }
    let subnets = match Subnets::load(&subnets_file) {
        Ok(subnets) => subnets,
        Err(e) => return fail(&e),
    };
    info!("Loaded subnet data from {}", subnets_file.display());
    info!("Successfully loaded {} subnet mappings.", subnets.len());

    let state = Arc::new(AppState {
        subnets,
        cache: DnsCache::new(maxsize, Duration::from_secs(ttl)),
        cache_ttl: Duration::from_secs(ttl),
        metrics: Metrics::default(),
        resolver: Arc::new(SystemResolver),
    });

    // Listen on all IPv4 and IPv6 addresses. Fall back to IPv4 only if IPv6 is disabled.
    let listener = match TcpListener::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))).await {
        Ok(listener) => listener,
        Err(_) => match TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port))).await {
            Ok(listener) => listener,
            Err(e) => return fail(&format!("Failed to listen on port {port}: {e}")),
        },
    };
    info!("Starting server on http://0.0.0.0:{port}");

    if let Err(e) = axum::serve(listener, api::router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        return fail(&format!("Server error: {e}"));
    }
    info!("Server has shut down.");
    ExitCode::SUCCESS
}

fn fail(message: &str) -> ExitCode {
    error!("{message}");
    ExitCode::from(1)
}

fn env_parse<T: std::str::FromStr>(name: &str, default: T) -> Result<T, String> {
    match std::env::var(name) {
        Ok(value) => value
            .trim()
            .parse()
            .map_err(|_| format!("Invalid value for {name}: {value:?}")),
        Err(_) => Ok(default),
    }
}

/// LOG_LEVEL uses the Python level names. CRITICAL maps to ERROR.
fn init_logging() {
    let raw = std::env::var("LOG_LEVEL").unwrap_or_else(|_| "INFO".into());
    let level = match raw.trim().to_uppercase().as_str() {
        "DEBUG" => Some(LevelFilter::DEBUG),
        "INFO" => Some(LevelFilter::INFO),
        "WARNING" | "WARN" => Some(LevelFilter::WARN),
        "ERROR" | "CRITICAL" => Some(LevelFilter::ERROR),
        _ => None,
    };
    tracing_subscriber::fmt()
        .with_max_level(level.unwrap_or(LevelFilter::INFO))
        .with_target(false)
        .with_ansi(false)
        .with_writer(std::io::stdout)
        .init();
    if level.is_none() {
        warn!("Invalid LOG_LEVEL '{raw}', defaulting to INFO");
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => info!("Received SIGINT. Shutting down gracefully..."),
        () = terminate => info!("Received SIGTERM. Shutting down gracefully..."),
    }
}

/// Minimal HTTP client for the container health check (no shell, curl or wget in the image).
async fn healthcheck() -> ExitCode {
    let port: u16 = env_parse("PORT", 8080).unwrap_or(8080);
    let check = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .ok()?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.ok()?;
        Some(response.starts_with(b"HTTP/1.1 200 ") || response.starts_with(b"HTTP/1.0 200 "))
    };
    match tokio::time::timeout(Duration::from_secs(5), check).await {
        Ok(Some(true)) => ExitCode::SUCCESS,
        _ => ExitCode::from(1),
    }
}
