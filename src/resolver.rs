//! DNS resolution through the system resolver (getaddrinfo), IPv4 only, like Python's
//! `socket.gethostbyname()`. Honours /etc/hosts, /etc/resolv.conf search domains and ndots.

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;

pub trait Resolver: Send + Sync {
    /// Returns the first IPv4 address of the name, or None if it cannot be resolved.
    fn resolve_ipv4<'a>(&'a self, name: &'a str)
    -> Pin<Box<dyn Future<Output = Option<IpAddr>> + Send + 'a>>;
}

pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve_ipv4<'a>(
        &'a self,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<IpAddr>> + Send + 'a>> {
        Box::pin(async move {
            // lookup_host runs getaddrinfo on the blocking thread pool.
            let addrs = tokio::net::lookup_host((name, 0)).await.ok()?;
            addrs.map(|addr: SocketAddr| addr.ip()).find(IpAddr::is_ipv4)
        })
    }
}
