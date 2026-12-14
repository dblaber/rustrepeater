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
    /// The highest `hop_limit` seen for this packet, or `None` when no copy
    /// carried one. Firmware keeps the maximum on purpose
    /// (`fw:src/mesh/PacketHistory.cpp:175-178`, "so upgrades aren't lost when a
    /// later copy has fewer hops remaining"): overwriting it would make a third
    /// copy look like an upgrade after an ordinary weaker one (3 → 2 → **3**).
    hops: Option<u8>,
}

/// What recording a hearing told us. Both halves come out of firmware's one
/// `wasSeenRecently` call (`fw:src/mesh/PacketHistory.h:81-82`), which reports
/// "already seen" and "hop-limit upgrade" out of the same table walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hearing {
    /// `false` = this `(from, id)` is already in the ring: a duplicate.
    pub fresh: bool,
    /// A duplicate whose `hop_limit` beats every copy recorded so far. Firmware
    /// hands this copy to `perhapsHandleUpgradedPacket`
    /// (`fw:src/mesh/FloodingRouter.cpp:34-37`) instead of the dupe path, so a
    /// repeater can swap a queued copy for a better one. Only a hearing that
    /// carried a hop limit can report this: a record filled in from a copy with
    /// no hop information (`None`) answers `false` and takes the number on
    /// faith, because guessing an upgrade would drop a queued relay.
    pub upgraded: bool,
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
    ///
    /// The hop-limit-blind form of [`Self::record`]: use it where no hop limit
    /// was parsed (the MeshCore path, a bridge shift's pre-record), and it
    /// simply never reports an upgrade.
    pub fn check_and_record(&mut self, from: u32, id: u32, now: Instant) -> bool {
        self.record(from, id, now, unix_now(), None).fresh
    }

    /// As [`Self::check_and_record`], with an explicit wall-clock stamp so
    /// persisted state survives process restarts.
    #[allow(dead_code)] // public API of the library crate this module moved out of; the scan loop has no caller for it yet
    pub fn check_and_record_unix(&mut self, from: u32, id: u32, now: Instant, unix: u64) -> bool {
        self.record(from, id, now, unix, None).fresh
    }

    /// Record one hearing of `(from, id)` and say what it means.
    ///
    /// `hops` is the copy's `hop_limit`, or `None` when the caller has no hop
    /// information for it. The row keeps the **maximum** ever seen, and a
    /// duplicate that beats it reports `upgraded` — firmware's
    /// `wasSeenRecently` + `getHighestHopLimit` pair
    /// (`fw:src/mesh/PacketHistory.cpp:109-118,175-178`). Firmware returns
    /// `seenRecently = true` for an upgraded copy too (`PacketHistory.cpp:109`
    /// is never cleared; the caller branches on the upgrade flag first,
    /// `FloodingRouter.cpp:34-37`), so `fresh` stays `false` here and the
    /// caller decides which path the copy takes.
    ///
    /// A `ttl` of zero never expires a row: while the ring holds the `(from,
    /// id)` it is a dupe, which is firmware's behaviour (see the module doc).
    pub fn record(
        &mut self,
        from: u32,
        id: u32,
        now: Instant,
        unix: u64,
        hops: Option<u8>,
    ) -> Hearing {
        for e in &mut self.ring {
            if e.from == from
                && e.id == id
                && (self.ttl.is_zero() || now.duration_since(e.at) <= self.ttl)
            {
                let upgraded = match (e.hops, hops) {
                    (Some(best), Some(new)) => new > best,
                    // Nothing recorded yet (a row restored from disk, or one
                    // first seen without hop information): adopt the number and
                    // call it no upgrade. A fresh run has an empty TX queue, so
                    // there is no queued copy to swap even if it were higher.
                    (None, _) => false,
                    // A copy with no hop limit cannot beat anything.
                    (_, None) => false,
                };
                // The maximum, never the latest — see `Entry::hops`. A copy with
                // no hop information leaves the recorded best alone.
                e.hops = match (e.hops, hops) {
                    (Some(best), Some(new)) => Some(best.max(new)),
                    (best @ Some(_), None) => best,
                    (None, new) => new,
                };
                // A fresh hearing of an expired row falls through and re-inserts,
                // which is what the loop condition is for: an expired match is
                // not a match at all.
                return Hearing {
                    fresh: false,
                    upgraded,
                };
            }
        }
        let entry = Entry {
            from,
            id,
            at: now,
            unix,
            hops,
        };
        if self.ring.len() < self.ring.capacity() {
            self.ring.push(entry);
        } else {
            self.ring[self.next] = entry;
            self.next = (self.next + 1) % self.ring.len();
        }
        Hearing {
            fresh: true,
            upgraded: false,
        }
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    #[allow(dead_code)] // public API of the library crate this module moved out of; the scan loop has no caller for it yet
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
    ///
    /// Restored rows carry no hop-limit maximum: the persisted tuple is the
    /// `(from, id, unix)` the state file has always held, and the first copy
    /// heard after the restart adopts its own number. That cannot drop a relay —
    /// an upgrade only ever removes a *queued* item, a fresh run's queue is
    /// empty, and the removal compares against the queued item's own hop limit,
    /// so the verdict stays honest whichever maximum the row remembers.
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
                    hops: None,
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

    /// Audit gap 17's grade: with firmware's default zero TTL a `(from, id)` is
    /// still a dupe however far the clock runs, because firmware's
    /// `PacketHistory` table has no timestamp field at all
    /// (`fw:src/mesh/PacketHistory.cpp:104-118`) — a row is only ever lost when
    /// the ring wraps and overwrites it. A non-zero TTL is still honoured, and
    /// the capacity cap still applies at zero: no expiry is not an infinite
    /// table. `restore` agrees with `record` — a persisted row survives the load
    /// at zero TTL and is dropped by age at a non-zero one.
    #[test]
    fn a_zero_ttl_row_is_a_dupe_until_the_ring_evicts_it() {
        use crate::dedup::unix_now;
        let t0 = Instant::now();
        let mut c = SeenCache::new(4, Duration::ZERO);
        assert!(c.check_and_record(1, 10, t0));
        assert!(
            !c.check_and_record(1, 10, t0 + Duration::from_secs(3_600)),
            "an hour later is still a dupe at zero TTL"
        );
        assert!(
            !c.check_and_record(1, 10, t0 + Duration::from_secs(86_400 * 365)),
            "and at any stamp"
        );
        // Eviction is the only way a row dies.
        for i in 2..=5 {
            assert!(c.check_and_record(1, 10 + i, t0), "cap 4: row {i} in");
        }
        assert!(
            c.check_and_record(1, 10, t0),
            "(1,10) left with the oldest row, so it is fresh again"
        );
        // A windowed cache still expires; that path is unchanged.
        let mut w = SeenCache::new(4, Duration::from_millis(50));
        assert!(w.check_and_record(1, 10, t0));
        assert!(!w.check_and_record(1, 10, t0 + Duration::from_millis(20)));
        assert!(w.check_and_record(1, 10, t0 + Duration::from_millis(80)));
        // The two halves of persistence agree with the two halves of `record`.
        let stamp = [(7u32, 77u32, unix_now().saturating_sub(10_000))];
        let mut kept = SeenCache::new(4, Duration::ZERO);
        kept.restore(&stamp, t0, unix_now());
        assert_eq!(kept.len(), 1, "zero TTL keeps a 10 000 s old row");
        assert!(!kept.check_and_record(7, 77, t0), "and it dedups at once");
        let mut dropped = SeenCache::new(4, Duration::from_secs(600));
        dropped.restore(&stamp, t0, unix_now());
        assert!(dropped.is_empty(), "a 600 s TTL drops it at load");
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

    /// The record keeps the **highest** hop limit ever seen, not the last one
    /// (`fw:src/mesh/PacketHistory.cpp:175-178`). A weaker copy must not make a
    /// later ordinary one look like an upgrade.
    #[test]
    fn an_upgrade_beats_the_best_copy_ever_seen() {
        let t0 = Instant::now();
        let mut c = SeenCache::new(4, Duration::from_secs(60));
        assert_eq!(
            c.record(1, 10, t0, 0, Some(3)),
            Hearing {
                fresh: true,
                upgraded: false
            }
        );
        // 2 hops left: an ordinary dupe, and the record still remembers 3.
        assert_eq!(
            c.record(1, 10, t0, 0, Some(2)),
            Hearing {
                fresh: false,
                upgraded: false
            }
        );
        // 3 again — this is the case a "last seen" record would get wrong,
        // calling 2 → 3 an upgrade.
        assert_eq!(
            c.record(1, 10, t0, 0, Some(3)),
            Hearing {
                fresh: false,
                upgraded: false
            }
        );
        // Only a copy above the best ever seen is an upgrade.
        assert_eq!(
            c.record(1, 10, t0, 0, Some(4)),
            Hearing {
                fresh: false,
                upgraded: true
            }
        );
        // …and after it, 4 is the new bar.
        assert_eq!(
            c.record(1, 10, t0, 0, Some(3)),
            Hearing {
                fresh: false,
                upgraded: false
            }
        );
    }

    /// A copy without hop information can neither be an upgrade nor move the
    /// recorded bar: the number is not there to compare, and inventing a verdict
    /// would drop a queued relay.
    #[test]
    fn a_hearing_without_hop_limit_reports_nothing() {
        let t0 = Instant::now();
        let mut c = SeenCache::new(4, Duration::from_secs(60));
        // First sight has no hop limit: it adopts none, and stays fresh.
        assert!(c.record(1, 10, t0, 0, None).fresh);
        // Still no hop limit: no upgrade possible either way.
        assert_eq!(
            c.record(1, 10, t0, 0, None),
            Hearing {
                fresh: false,
                upgraded: false
            }
        );
        // A number after a `None` row is adopted, not called an upgrade — the
        // row recorded no maximum to beat.
        assert_eq!(
            c.record(1, 10, t0, 0, Some(7)),
            Hearing {
                fresh: false,
                upgraded: false
            }
        );
        // Now the bar is 7: above it is an upgrade, below is not.
        assert!(c.record(1, 10, t0, 0, Some(8)).upgraded);
        // A hopless copy leaves the bar at 8, so 8 is still not an upgrade.
        assert!(!c.record(1, 10, t0, 0, None).upgraded);
        assert!(!c.record(1, 10, t0, 0, Some(8)).upgraded);
        assert!(c.record(1, 10, t0, 0, Some(9)).upgraded);
    }
}
