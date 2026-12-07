//! Seen-packet cache: keeps the last `cap` (from, id) transmissions so the same
//! packet heard twice (multi-slot scan, multi-radio, or just our own echo) is not
//! relayed again.
//!
//! The TTL is an option, not a rule: firmware's `PacketHistory`
//! (`fw:src/mesh/PacketHistory.cpp:85-86,108`) finds a live `(sender, id)` row
//! with **no timestamp test at all** — a packet stops being a dupe only when the
//! ring wraps around and evicts it. A `ttl` of zero reproduces that exactly, and
//! is the default (gap 17: a 600 s expiry on a 160-entry ring could re-relay a
//! packet that was still sitting in the table, which is the one thing a seen
//! cache exists to prevent). A non-zero TTL is an operator's choice to shrink the
//! effective window below what the ring holds.
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Entry {
    from: u32,
    id: u32,
    at: Instant,
    /// Wall-clock seconds the packet was heard, for state persistence.
    unix: u64,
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
        self.check_and_record_unix(from, id, now, unix_now())
    }

    /// As [`Self::check_and_record`], with an explicit wall-clock stamp so
    /// persisted state survives process restarts.
    ///
    /// A `ttl` of zero never expires a row: while the ring holds the `(from,
    /// id)` it is a dupe, which is firmware's behaviour (see the module doc).
    pub fn check_and_record_unix(&mut self, from: u32, id: u32, now: Instant, unix: u64) -> bool {
        for e in &self.ring {
            if e.from == from
                && e.id == id
                && (self.ttl.is_zero() || now.duration_since(e.at) <= self.ttl)
            {
                return false;
            }
        }
        let entry = Entry {
            from,
            id,
            at: now,
            unix,
        };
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

    /// `(from, id, unix-secs)` snapshot for state persistence.
    pub fn snapshot(&self) -> Vec<(u32, u32, u64)> {
        self.ring.iter().map(|e| (e.from, e.id, e.unix)).collect()
    }

    /// Restore a snapshot persisted by a previous run; with a non-zero TTL,
    /// drops anything older than it at load time (clocks provided by the
    /// caller). A zero TTL keeps every row, which is firmware's answer: the
    /// table it restores into has no expiry either.
    pub fn restore(&mut self, entries: &[(u32, u32, u64)], now: Instant, unix_now: u64) {
        let stale = self.ttl.as_secs();
        self.ring.clear();
        self.next = 0;
        for &(from, id, unix) in entries {
            if self.ttl.is_zero() || unix_now.saturating_sub(unix) <= stale {
                self.ring.push(Entry {
                    from,
                    id,
                    at: now,
                    unix,
                });
            }
        }
        self.next = 0; // fresh start; ring fills in order
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_restore_roundtrip() {
        use crate::dedup::unix_now;
        let mut c = SeenCache::new(4, Duration::from_secs(600));
        c.check_and_record(1, 10, Instant::now());
        c.check_and_record(2, 20, Instant::now());
        let snap = c.snapshot();
        let mut d = SeenCache::new(4, Duration::from_secs(600));
        d.restore(&snap, Instant::now(), unix_now());
        assert_eq!(d.len(), 2);
        assert!(!d.check_and_record(1, 10, Instant::now()));
        let mut e = SeenCache::new(4, Duration::from_secs(600));
        e.restore(
            &[(9, 9, unix_now().saturating_sub(601))],
            Instant::now(),
            unix_now(),
        );
        assert!(e.is_empty());
    }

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
