//! Seen-packet cache: keeps the last `cap` (from, id) transmissions with a
//! TTL so the same packet heard twice (multi-slot scan, multi-radio, or just
//! our own echo) is not relayed again.

use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Entry {
    from: u32,
    id: u32,
    at: Instant,
}

pub struct SeenCache {
    ring: Vec<Entry>,
    next: usize,
    ttl: Duration,
}

impl SeenCache {
    pub fn new(cap: usize, ttl: Duration) -> Self {
        Self {
            ring: Vec::with_capacity(cap),
            next: 0,
            ttl,
        }
    }

    /// True if this packet has *not* been seen recently (and records it).
    pub fn check_and_record(&mut self, from: u32, id: u32, now: Instant) -> bool {
        for e in &self.ring {
            if e.from == from && e.id == id && now.duration_since(e.at) <= self.ttl {
                return false;
            }
        }
        let entry = Entry { from, id, at: now };
        if self.ring.len() < self.ring.capacity() {
            self.ring.push(entry);
        } else {
            self.ring[self.next] = entry;
            self.next = (self.next + 1) % self.ring.len();
        }
        true
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedups_recent_and_admits_old() {
        let t0 = Instant::now();
        let mut c = SeenCache::new(4, Duration::from_millis(50));
        assert!(c.check_and_record(1, 10, t0));
        assert!(!c.check_and_record(1, 10, t0));
        assert!(c.check_and_record(1, 11, t0)); // different id
        assert!(c.check_and_record(2, 10, t0)); // different sender
        let later = t0 + Duration::from_millis(80);
        assert!(c.check_and_record(1, 10, later)); // TTL expired
    }

    #[test]
    fn ring_evicts_oldest() {
        let t0 = Instant::now();
        let mut c = SeenCache::new(2, Duration::from_secs(60));
        assert!(c.check_and_record(1, 1, t0));
        assert!(c.check_and_record(2, 2, t0));
        assert!(c.check_and_record(3, 3, t0)); // evicts (1,1)
        assert!(c.check_and_record(1, 1, t0));
        assert!(!c.check_and_record(3, 3, t0));
    }
}
