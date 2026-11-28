//! Warm pool of one worker (vault/CONTRACT.md §6): free isolates bound to a
//! version, kept until they expire after `idle_ttl_ms` or are evicted.
//!
//! The pool is generic over what it holds so its rules can be tested
//! without V8. `max_idle_total` caps the free isolates of the whole
//! process: every worker's pool shares one counter, and a worker that
//! pushes the total over the cap evicts its own least recently used ones
//! (vault/CONTRACT.md D24).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use crate::store::VersionKey;

struct Idle<T> {
    item: T,
    /// Generation of the project secrets the isolate was bound with.
    generation: u64,
    /// When it became free.
    since: Instant,
}

pub struct WarmPool<T> {
    /// Free items per version, oldest first.
    free: HashMap<VersionKey, Vec<Idle<T>>>,
    len: usize,
    ttl: Duration,
    max_idle_total: usize,
    /// Free items in every pool of the process.
    total: Arc<AtomicUsize>,
}

impl<T> WarmPool<T> {
    pub fn new(ttl: Duration, max_idle_total: usize, total: Arc<AtomicUsize>) -> WarmPool<T> {
        WarmPool {
            free: HashMap::new(),
            len: 0,
            ttl,
            max_idle_total,
            total,
        }
    }

    /// Takes the most recently freed item bound to exactly `key` with the
    /// secrets `generation`. Items of older versions of the same function,
    /// or of `key` with other secrets, are never used again: dropped.
    pub fn take(&mut self, key: &VersionKey, generation: u64) -> Option<T> {
        self.free
            .retain(|k, _| k.0 != key.0 || k.1 != key.1 || k.2 >= key.2);
        let item = self.free.get_mut(key).and_then(|idle| {
            idle.retain(|i| i.generation == generation);
            idle.pop()
        });
        self.sync();
        item.map(|i| i.item)
    }

    /// Returns a free `item` to `key`, then evicts least recently used
    /// items while the process holds more than `max_idle_total`.
    pub fn put(&mut self, key: VersionKey, generation: u64, item: T, now: Instant) {
        self.free.entry(key).or_default().push(Idle {
            item,
            generation,
            since: now,
        });
        self.sync();
        while self.total.load(Ordering::SeqCst) > self.max_idle_total && self.evict_lru() {}
    }

    /// Drops the least recently used item; false if the pool is empty.
    pub fn evict_lru(&mut self) -> bool {
        let oldest = self
            .free
            .iter()
            .filter_map(|(key, idle)| idle.first().map(|i| (i.since, key)))
            .min_by_key(|(since, _)| *since)
            .map(|(_, key)| key.clone());
        let Some(key) = oldest else {
            return false;
        };
        if let Some(idle) = self.free.get_mut(&key) {
            idle.remove(0);
        }
        self.sync();
        true
    }

    /// Drops the items free for `idle_ttl_ms` or more at `now` and returns
    /// how many.
    pub fn expire(&mut self, now: Instant) -> usize {
        let ttl = self.ttl;
        for idle in self.free.values_mut() {
            idle.retain(|i| now.saturating_duration_since(i.since) < ttl);
        }
        let before = self.len;
        self.sync();
        before - self.len
    }

    /// Drops the items of `project`, or all of them, and returns how many.
    pub fn recycle(&mut self, project: Option<&str>) -> usize {
        self.free
            .retain(|key, _| project.is_some_and(|p| p != key.0));
        let before = self.len;
        self.sync();
        before - self.len
    }

    /// Drops the items of version `key` and returns how many.
    pub fn remove(&mut self, key: &VersionKey) -> usize {
        let removed = self.free.remove(key).map_or(0, |idle| idle.len());
        self.sync();
        removed
    }

    /// Free items per version.
    pub fn counts(&self) -> HashMap<VersionKey, usize> {
        self.free
            .iter()
            .map(|(key, idle)| (key.clone(), idle.len()))
            .collect()
    }

    /// Forgets empty versions and brings the shared total up to date.
    fn sync(&mut self) {
        self.free.retain(|_, idle| !idle.is_empty());
        let len = self.free.values().map(Vec::len).sum();
        if len > self.len {
            self.total.fetch_add(len - self.len, Ordering::SeqCst);
        } else {
            self.total.fetch_sub(self.len - len, Ordering::SeqCst);
        }
        self.len = len;
    }
}

/// Resident set size of this process in MiB, from `/proc/self/statm`.
pub fn rss_mb() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    Some((pages * page_size) >> 20)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(function: &str, version: u64) -> VersionKey {
        ("p".into(), function.into(), version)
    }

    fn pool(max_idle_total: usize) -> WarmPool<&'static str> {
        WarmPool::new(Duration::from_secs(60), max_idle_total, Arc::default())
    }

    #[test]
    fn evicts_least_recently_used_past_max_idle_total() {
        let mut pool = pool(2);
        let t0 = Instant::now();
        pool.put(key("a", 1), 0, "a", t0);
        pool.put(key("b", 1), 0, "b", t0 + Duration::from_secs(1));
        pool.put(key("c", 1), 0, "c", t0 + Duration::from_secs(2));
        assert_eq!(pool.total.load(Ordering::SeqCst), 2);
        assert_eq!(pool.take(&key("a", 1), 0), None);
        assert_eq!(pool.take(&key("b", 1), 0), Some("b"));
        assert_eq!(pool.take(&key("c", 1), 0), Some("c"));
        assert_eq!(pool.total.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_cap_is_shared_by_every_worker() {
        let total = Arc::new(AtomicUsize::new(0));
        let mut first = WarmPool::new(Duration::from_secs(60), 1, total.clone());
        let mut second = WarmPool::new(Duration::from_secs(60), 1, total.clone());
        first.put(key("a", 1), 0, "a", Instant::now());
        second.put(key("b", 1), 0, "b", Instant::now());
        assert_eq!(total.load(Ordering::SeqCst), 1);
        assert_eq!(first.take(&key("a", 1), 0), Some("a"));
        assert_eq!(second.take(&key("b", 1), 0), None);
    }

    #[test]
    fn expires_after_idle_ttl() {
        let mut pool = pool(64);
        let t0 = Instant::now();
        pool.put(key("a", 1), 0, "old", t0);
        pool.put(key("a", 1), 0, "new", t0 + Duration::from_secs(30));
        assert_eq!(pool.expire(t0 + Duration::from_millis(59_999)), 0);
        assert_eq!(pool.expire(t0 + Duration::from_secs(60)), 1);
        assert_eq!(pool.take(&key("a", 1), 0), Some("new"));
        assert_eq!(pool.take(&key("a", 1), 0), None);
    }

    #[test]
    fn a_bound_item_is_never_handed_to_another_version() {
        let mut pool = pool(64);
        let now = Instant::now();
        pool.put(key("a", 1), 0, "a1", now);
        pool.put(key("a", 2), 0, "a2", now);
        assert_eq!(pool.take(&key("b", 1), 0), None);
        assert_eq!(pool.take(&("q".into(), "a".into(), 1), 0), None);
        assert_eq!(pool.take(&key("a", 1), 0), Some("a1"));
        // A newer version drops the free items of the older ones.
        assert_eq!(pool.take(&key("a", 3), 0), None);
        assert_eq!(pool.take(&key("a", 2), 0), None);

        pool.put(key("a", 4), 1, "a4", now);
        assert_eq!(pool.take(&key("a", 4), 2), None);
        assert_eq!(pool.total.load(Ordering::SeqCst), 0);
    }
}
