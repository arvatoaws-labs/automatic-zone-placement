//! In-memory DNS cache with a fixed TTL and a maximum size (least recently used entries are
//! evicted first), equivalent to the cachetools.TTLCache used by the Python service.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Entry {
    ip: IpAddr,
    expires: Instant,
    inserted: u64,
    last_used: u64,
}

#[derive(Default)]
struct Inner {
    map: HashMap<String, Entry>,
    counter: u64,
}

impl Inner {
    fn tick(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    fn purge_expired(&mut self, now: Instant) {
        self.map.retain(|_, e| e.expires > now);
    }
}

pub struct DnsCache {
    inner: Mutex<Inner>,
    ttl: Duration,
    maxsize: usize,
}

impl DnsCache {
    pub fn new(maxsize: usize, ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            ttl,
            maxsize,
        }
    }

    pub fn maxsize(&self) -> usize {
        self.maxsize
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A panic while holding the lock cannot leave the map inconsistent, keep using it.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns the cached address if present and not expired.
    pub fn get(&self, name: &str) -> Option<IpAddr> {
        self.get_at(name, Instant::now())
    }

    fn get_at(&self, name: &str, now: Instant) -> Option<IpAddr> {
        let mut inner = self.lock();
        let tick = inner.tick();
        match inner.map.get_mut(name) {
            Some(entry) if entry.expires > now => {
                entry.last_used = tick;
                Some(entry.ip)
            }
            Some(_) => {
                inner.map.remove(name);
                None
            }
            None => None,
        }
    }

    /// Stores an address. Returns the number of entries afterwards.
    pub fn set(&self, name: &str, ip: IpAddr) -> usize {
        self.set_at(name, ip, Instant::now())
    }

    fn set_at(&self, name: &str, ip: IpAddr, now: Instant) -> usize {
        let mut inner = self.lock();
        if self.maxsize == 0 {
            return inner.map.len();
        }
        inner.purge_expired(now);
        if !inner.map.contains_key(name)
            && inner.map.len() >= self.maxsize
            && let Some(lru) = inner
                .map
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
        {
            inner.map.remove(&lru);
        }
        let tick = inner.tick();
        let inserted = inner.map.get(name).map_or(tick, |e| e.inserted);
        inner.map.insert(
            name.to_string(),
            Entry {
                ip,
                expires: now + self.ttl,
                inserted,
                last_used: tick,
            },
        );
        inner.map.len()
    }

    pub fn clear(&self) {
        self.lock().map.clear();
    }

    /// Names of the non-expired entries, in insertion order.
    pub fn entries(&self) -> Vec<String> {
        self.entries_at(Instant::now())
    }

    fn entries_at(&self, now: Instant) -> Vec<String> {
        let mut inner = self.lock();
        inner.purge_expired(now);
        let mut entries: Vec<(&String, u64)> = inner.map.iter().map(|(k, e)| (k, e.inserted)).collect();
        entries.sort_by_key(|(_, inserted)| *inserted);
        entries.into_iter().map(|(k, _)| k.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn get_and_set() {
        let cache = DnsCache::new(10, Duration::from_secs(60));
        assert_eq!(cache.get("a"), None);
        assert_eq!(cache.set("a", ip("10.0.0.1")), 1);
        assert_eq!(cache.get("a"), Some(ip("10.0.0.1")));
        assert_eq!(cache.get("A"), None, "keys are case sensitive");
    }

    #[test]
    fn entries_expire() {
        let cache = DnsCache::new(10, Duration::from_secs(60));
        let now = Instant::now();
        cache.set_at("a", ip("10.0.0.1"), now);
        assert!(cache.get_at("a", now + Duration::from_secs(59)).is_some());
        assert!(cache.get_at("a", now + Duration::from_secs(60)).is_none());
        assert!(cache.entries_at(now + Duration::from_secs(61)).is_empty());
    }

    #[test]
    fn evicts_least_recently_used() {
        let cache = DnsCache::new(2, Duration::from_secs(60));
        cache.set("a", ip("10.0.0.1"));
        cache.set("b", ip("10.0.0.2"));
        cache.get("a");
        cache.set("c", ip("10.0.0.3"));
        assert_eq!(cache.entries(), vec!["a", "c"]);
    }

    #[test]
    fn entries_in_insertion_order_and_clear() {
        let cache = DnsCache::new(10, Duration::from_secs(60));
        for name in ["c", "a", "b"] {
            cache.set(name, ip("10.0.0.1"));
        }
        cache.set("c", ip("10.0.0.2"));
        assert_eq!(cache.entries(), vec!["c", "a", "b"]);
        cache.clear();
        assert!(cache.entries().is_empty());
    }

    #[test]
    fn maxsize_zero_disables_cache() {
        let cache = DnsCache::new(0, Duration::from_secs(60));
        assert_eq!(cache.set("a", ip("10.0.0.1")), 0);
        assert_eq!(cache.get("a"), None);
    }
}
