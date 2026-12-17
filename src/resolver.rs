//! DNS resolution through the system resolver (getaddrinfo), IPv4 only, like Python's
//! `socket.gethostbyname()`. Honours /etc/hosts, /etc/resolv.conf search domains and ndots.

use std::net::{IpAddr, SocketAddr};

/// Returns the first IPv4 address of the name, or None if it cannot be resolved.
pub async fn resolve_ipv4(name: &str) -> Option<IpAddr> {
    // lookup_host runs getaddrinfo on the blocking thread pool.
    let addrs = tokio::net::lookup_host((name, 0)).await.ok()?;
    addrs.map(|addr: SocketAddr| addr.ip()).find(IpAddr::is_ipv4)
}
