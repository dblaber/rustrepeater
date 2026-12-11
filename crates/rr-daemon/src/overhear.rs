//! Directed packets overheard that do not name us (`[retry] overhear`).
//!
//! Ported from the reference firmware's `yayrf-core/src/overhear.rs` (the
//! compile-time `overhear` feature becomes the daemon's config gate: the
//! table is always compiled, and the engine only reaches it when
//! `[retry] overhear = true`).
//!
//! A MeshCore relay that hears a directed packet for another next hop stands
//! in for it at once, by a way known to work. Each such send is queued with a
//! tag and watched here: a copy heard further along before it goes cancels it,
//! one heard after it was sent counts it as late (the packet had gone on
//! without us). The engine says what counts as further along.
//!
//! The stand-in is never a fabricated route: the engine builds its path only
//! from a hash further down the heard path, a link proven to work
//! ([`rr_meshcore::links`]) or a route learned the way we would send
//! ([`rr_meshcore::routes`]) — and `no_route` is a counted, valid outcome.

/// Sends watched at once.
pub const WATCHES: usize = 8;
/// A watch is dropped this long after it was queued.
pub const WATCH_MS: u64 = 60_000;

/// One queued stand-in send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watch {
    /// Packet key (as the retry tracker's).
    pub key: u64,
    /// Its tag in the TX queue.
    pub tag: u16,
    /// Hashes left in the path of the copy we heard.
    pub left: u8,
    /// Hashes left in our own copy's path.
    pub ours: u8,
    /// Signature of the path of the copy we heard.
    pub sig: u64,
    /// Queued at, ms.
    pub at: u64,
    /// It went out.
    pub sent: bool,
    /// Cancelled: kept so the packet is not taken on again.
    pub cancelled: bool,
}

/// Counters (`get retry.overhear`). Every `sent` is a transmit attempt, never
/// a delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Directed packets heard that we could stand in for.
    pub candidates: u32,
    /// Of those, with no way known.
    pub no_route: u32,
    /// Stand-in sends queued.
    pub queued: u32,
    /// Cancelled before sending: a copy further along was heard.
    pub cancelled: u32,
    /// Sent.
    pub sent: u32,
    /// Sent, and then a copy further along that was not ours' forward was
    /// heard: the packet may not have needed us.
    pub late: u32,
}

/// Watched sends.
#[derive(Clone, Debug, Default)]
pub struct Watches {
    list: Vec<Watch>,
    /// Counters.
    pub stats: Stats,
    /// The last watch cancelled or counted late, and what cancelled it
    /// (`get retry.overhear`, for the bench): the copy's hashes left and
    /// path signature.
    pub last: Option<(Watch, u8, u64)>,
}

impl Watches {
    /// A send of packet `key` is being considered.
    pub fn candidate(&mut self) {
        self.stats.candidates = self.stats.candidates.wrapping_add(1);
    }

    /// No way to send it.
    pub fn no_route(&mut self) {
        self.stats.no_route = self.stats.no_route.wrapping_add(1);
    }

    /// Already watching (or sent) `key`. Read by the module's tests; the
    /// engine's guard is [`Watches::blocks`], which is stricter.
    #[allow(dead_code)]
    pub fn has(&self, key: u64) -> bool {
        self.list.iter().any(|w| w.key == key)
    }

    /// A copy of `key` with `left` hashes to go may not be taken on: one is
    /// watched or sent, or one cancelled had no more to go. A copy further
    /// along than a cancelled one is a new place to stand in: the hop that
    /// cancelled ours passed it on, and its next may be the silent one.
    pub fn blocks(&self, key: u64, left: u8) -> bool {
        self.list
            .iter()
            .any(|w| w.key == key && (!w.cancelled || w.left <= left))
    }

    /// Watch a queued send. Returns false when the table is full of live
    /// watches (the send should not be queued).
    pub fn add(&mut self, w: Watch) -> bool {
        self.list
            .retain(|e| w.at.saturating_sub(e.at) < WATCH_MS && e.key != w.key);
        if self.list.len() >= WATCHES {
            if let Some(i) = self.list.iter().position(|e| e.sent || e.cancelled) {
                self.list.swap_remove(i);
            }
        }
        if self.list.len() >= WATCHES {
            return false;
        }
        self.list.push(w);
        self.stats.queued = self.stats.queued.wrapping_add(1);
        true
    }

    /// The watch for `key`, if any. Read by the module's tests and a bench
    /// that wants to see what is being watched; nothing else in the daemon does.
    #[allow(dead_code)]
    pub fn get(&self, key: u64) -> Option<&Watch> {
        self.list.iter().find(|w| w.key == key)
    }

    /// A copy of `key` further along was heard (`further` decides, given the
    /// watch): cancel ours if still queued (returns its tag), or count it
    /// late if sent. Either way the watch stays until it ages out, so the
    /// packet is not taken on again.
    pub fn heard(&mut self, key: u64, further: impl Fn(&Watch) -> bool) -> Option<u16> {
        let w = self
            .list
            .iter_mut()
            .find(|w| w.key == key && !w.cancelled && further(w))?;
        w.cancelled = true;
        self.last = Some((*w, 0, 0));
        if w.sent {
            self.stats.late = self.stats.late.wrapping_add(1);
            None
        } else {
            self.stats.cancelled = self.stats.cancelled.wrapping_add(1);
            Some(w.tag)
        }
    }

    /// Note what cancelled the last watch: the copy heard's hashes left
    /// (`progress`) and path signature.
    pub fn note_cause(&mut self, progress: u8, sig: u64) {
        if let Some((_, p, s)) = self.last.as_mut() {
            (*p, *s) = (progress, sig);
        }
    }

    /// The send tagged `tag` went out: true if it was one of ours.
    pub fn on_sent(&mut self, tag: u16) -> bool {
        match self.list.iter_mut().find(|w| w.tag == tag && !w.sent) {
            Some(w) => {
                w.sent = true;
                self.stats.sent = self.stats.sent.wrapping_add(1);
                true
            }
            None => false,
        }
    }

    /// Watches live now (tests).
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// True when nothing is watched.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

/// Signature of a MeshCore path (FNV-1a over its bytes and length), to match
/// a directed packet's forward: a copy with the same path as the one we heard
/// is the same packet travelling on, not a new place to stand in.
pub fn path_sig(path: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ path.len() as u64;
    for &b in path {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_further_along_cancels_a_queued_send_and_counts_a_sent_one_late() {
        let mut w = Watches::default();
        let watch = |key, tag| Watch {
            key,
            tag,
            left: 3,
            ours: 2,
            at: 0,
            ..Default::default()
        };
        assert!(w.add(watch(1, 10)));
        assert!(w.add(watch(2, 11)));
        assert!(w.has(1));
        // Not further along: nothing.
        assert_eq!(w.heard(1, |x| x.left > 3), None);
        assert_eq!(w.heard(1, |x| x.left > 2), Some(10));
        assert!(w.has(1), "kept, not taken on again");
        assert_eq!(w.heard(1, |_| true), None, "once");
        assert!(w.on_sent(11));
        assert!(!w.on_sent(11), "once");
        assert_eq!(w.heard(2, |_| true), None);
        assert_eq!(
            (
                w.stats.queued,
                w.stats.cancelled,
                w.stats.sent,
                w.stats.late
            ),
            (2, 1, 1, 1)
        );
        // Watches age out.
        assert!(w.add(watch(3, 12)));
        assert!(w.add(Watch {
            at: WATCH_MS,
            ..watch(4, 13)
        }));
        assert!(!w.has(3));
    }

    #[test]
    fn a_full_table_refuses_a_new_watch_but_yields_a_finished_one() {
        let mut w = Watches::default();
        for tag in 0..WATCHES as u16 {
            assert!(w.add(Watch {
                key: tag as u64,
                tag,
                at: 0,
                ..Default::default()
            }));
        }
        // All live: nothing new fits.
        assert!(!w.add(Watch {
            key: 99,
            tag: 99,
            at: 0,
            ..Default::default()
        }));
        // One sent: the new watch takes its place.
        assert!(w.on_sent(0));
        assert!(w.add(Watch {
            key: 99,
            tag: 99,
            at: 0,
            ..Default::default()
        }));
        assert!(w.has(99));
        assert!(!w.has(0), "the sent watch made room");
    }

    #[test]
    fn a_cancelled_watch_blocks_only_up_to_its_own_place() {
        let mut w = Watches::default();
        w.add(Watch {
            key: 1,
            tag: 10,
            left: 3,
            ours: 2,
            at: 0,
            ..Default::default()
        });
        assert!(w.blocks(1, 3), "watching: blocked");
        assert!(w.heard(1, |_| true).is_some());
        // Cancelled with `left` 3: a copy with 3 or fewer left is still
        // blocked (the cancelling hop may not have passed it on), a copy
        // further along (2 left) is a new place to stand in.
        assert!(w.blocks(1, 3));
        assert!(!w.blocks(1, 2));
        assert!(!w.blocks(2, 3), "another packet is free");
    }

    #[test]
    fn path_sig_separates_paths_and_is_stable() {
        let a = path_sig(&[0xA0, 0xA1, 0xB0]);
        assert_eq!(a, path_sig(&[0xA0, 0xA1, 0xB0]));
        assert_ne!(a, path_sig(&[0xA0, 0xA1, 0xB1]));
        assert_ne!(a, path_sig(&[0xA0, 0xA1]));
        // FNV-1a's offset basis folded with the length, as the reference.
        assert_eq!(path_sig(&[]), 0xcbf2_9ce4_8422_2325);
    }
}
