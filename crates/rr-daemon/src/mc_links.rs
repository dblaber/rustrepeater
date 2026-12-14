//! Links this repeater has seen work, for standing in on directed packets
//! (`[retry] overhear`).
//!
//! Ported from the reference firmware's `yayrf-core/src/meshcore/links.rs`
//! (heapless → std, feature gate → the daemon's config gate). A flood's path
//! lists its relays in order, so two entries side by side say that the second
//! heard the first: a link, in the direction a packet would travel it. Kept
//! from the paths that pass by:
//!
//! - the entry after our own hash (that relay hears us), and the one after
//!   that (it hears that relay);
//! - any pair whose first entry is a relay known to hear us.
//!
//! These are the links one and two hops out from here, which is what a stand-in
//! needs. A directed packet with the path `N1, N2, ...` left after the sender,
//! whose next hop `N1` stays silent, can go on:
//!
//! - straight to `N2` (`N1` skipped), when `N2` hears us;
//! - by a relay `M` that hears us and that `N2` hears, in `N1`'s place.
//!
//! Only paths with 2- or 3-byte hashes are learned from or rewritten: a
//! 1-byte hash names about one repeater in 256, too many to tell apart on a
//! mesh of hundreds. A link counts once it was seen in [`LINK_MIN`] packets,
//! the last time within [`LINK_TTL_S`]. Copies of one flood share their path
//! up to where they split, so a link they share is counted once (the packet
//! hash, the same for every copy, is the counter).

/// Links remembered.
pub const LINKS: usize = 48;
/// A link is used when it was last seen within this many seconds.
pub const LINK_TTL_S: u32 = 6 * 60 * 60;
/// And at least this many times.
pub const LINK_MIN: u8 = 2;
/// Longest path hash.
const HASH_MAX: usize = 3;

/// `to` was heard relaying a flood right after `from`: it hears `from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    /// The relay heard.
    pub from: [u8; HASH_MAX],
    /// The relay that heard it.
    pub to: [u8; HASH_MAX],
    /// Hash bytes known of both (2 or 3).
    pub size: u8,
    /// Packets it was seen in, saturating.
    pub count: u8,
    /// The last of those packets (low bits of its hash).
    pub pkt: u32,
    /// Monotonic seconds when last seen.
    pub last_s: u32,
}

/// How a directed packet goes on past a silent next hop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // public API of the library crate this module moved out of; the scan loop has no caller for it yet
pub enum Detour {
    /// Drop the next hop from the path: the one after it hears us.
    Skip,
    /// Put this relay in the next hop's place.
    Via([u8; HASH_MAX]),
}

/// Link table.
#[derive(Clone, Debug, Default)]
pub struct Links {
    list: Vec<Link>,
}

fn pad(h: &[u8]) -> [u8; HASH_MAX] {
    let mut out = [0; HASH_MAX];
    let n = h.len().min(HASH_MAX);
    out[..n].copy_from_slice(&h[..n]);
    out
}

/// Two hashes name the same node as far as both are known (2 bytes at
/// least).
fn same(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().min(b.len()).min(HASH_MAX);
    n >= 2 && a[..n] == b[..n]
}

impl Links {
    /// Entries.
    #[allow(dead_code)] // public API of the library crate this module moved out of; the scan loop has no caller for it yet
    pub fn entries(&self) -> &[Link] {
        &self.list
    }

    /// Learn from a flood's path (`hs` bytes per hash); `own` is our public
    /// key, `pkt` the packet's hash, the same for every copy.
    pub fn note_path(&mut self, path: &[u8], hs: usize, own: &[u8], pkt: u32, now_s: u32) {
        if !(2..=HASH_MAX).contains(&hs) || own.len() < hs {
            return;
        }
        let hop = |i: usize| path.get(i * hs..(i + 1) * hs);
        let n = path.len() / hs;
        let ours = (0..n).find(|&i| hop(i) == Some(&own[..hs]));
        for i in 0..n.saturating_sub(1) {
            let (Some(a), Some(b)) = (hop(i), hop(i + 1)) else {
                break;
            };
            // After our hash: the relay that hears us, and the one that
            // hears it. Elsewhere: only from a relay known to hear us.
            let after_us = ours.is_some_and(|o| i == o || i == o + 1);
            if after_us || self.hears_us(a, own) {
                self.note(a, b, pkt, now_s);
            }
        }
    }

    fn hears_us(&self, relay: &[u8], own: &[u8]) -> bool {
        self.list
            .iter()
            .any(|l| same(&l.from[..l.size as usize], own) && same(&l.to[..l.size as usize], relay))
    }

    fn note(&mut self, from: &[u8], to: &[u8], pkt: u32, now_s: u32) {
        if same(from, to) {
            return;
        }
        let known = self
            .list
            .iter_mut()
            .find(|l| same(&l.from[..l.size as usize], from) && same(&l.to[..l.size as usize], to));
        if let Some(l) = known {
            if l.pkt != pkt {
                l.count = l.count.saturating_add(1);
                l.pkt = pkt;
            }
            l.last_s = now_s;
            // A longer hash of the same pair says more.
            if from.len() > l.size as usize {
                (l.from, l.to, l.size) = (pad(from), pad(to), from.len() as u8);
            }
            return;
        }
        if self.list.len() >= LINKS {
            let oldest = (0..self.list.len())
                .min_by_key(|&i| self.list[i].last_s)
                .unwrap_or(0);
            self.list.swap_remove(oldest);
        }
        self.list.push(Link {
            from: pad(from),
            to: pad(to),
            size: from.len().min(HASH_MAX) as u8,
            count: 1,
            pkt,
            last_s: now_s,
        });
    }

    /// Times `to` was seen to hear `from`, when that is recent and often
    /// enough to use.
    pub fn good(&self, from: &[u8], to: &[u8], now_s: u32) -> Option<u8> {
        self.list
            .iter()
            .find(|l| same(&l.from[..l.size as usize], from) && same(&l.to[..l.size as usize], to))
            .filter(|l| l.count >= LINK_MIN && now_s.saturating_sub(l.last_s) <= LINK_TTL_S)
            .map(|l| l.count)
    }

    /// A way past the silent first hop of `path` (what is left after our
    /// own hash, `hs` bytes per hash), or `None`: 1-byte hashes, no hop
    /// after the silent one, or no link known.
    #[allow(dead_code)] // public API of the library crate this module moved out of; the scan loop has no caller for it yet
    pub fn detour(&self, path: &[u8], hs: usize, own: &[u8], now_s: u32) -> Option<Detour> {
        if !(2..=HASH_MAX).contains(&hs) || own.len() < hs || path.len() < 2 * hs {
            return None;
        }
        let (silent, next) = (&path[..hs], &path[hs..2 * hs]);
        if self.good(own, next, now_s).is_some() {
            return Some(Detour::Skip);
        }
        // The relay whose weaker link of the two was seen most.
        self.list
            .iter()
            .filter(|l| l.size as usize >= hs && same(&l.from[..l.size as usize], own))
            .map(|l| &l.to[..hs])
            .filter(|m| !same(m, silent) && !same(m, next) && !path.chunks(hs).any(|h| h == *m))
            .filter_map(|m| {
                let ours = self.good(own, m, now_s)?;
                let theirs = self.good(m, next, now_s)?;
                Some((ours.min(theirs), m))
            })
            .max_by_key(|c| c.0)
            .map(|(_, m)| Detour::Via(pad(m)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: [u8; 4] = [0x10, 0x11, 0x12, 0x13];

    fn path(hops: &[[u8; 2]]) -> Vec<u8> {
        hops.iter().flatten().copied().collect()
    }

    #[test]
    fn links_come_from_the_hops_after_us_and_need_two_sightings() {
        let mut t = Links::default();
        let (a, b, c) = ([0xA0, 0xA1], [0xB0, 0xB1], [0xC0, 0xC1]);
        // Before us, nothing is learned: A, then us, then B, then C.
        t.note_path(&path(&[a, [0x10, 0x11], b, c]), 2, &US, 100, 100);
        assert_eq!(t.entries().len(), 2);
        assert_eq!(t.good(&US, &b, 100), None, "seen once");
        t.note_path(&path(&[[0x10, 0x11], b, c]), 2, &US, 200, 200);
        assert_eq!(t.good(&US, &b, 200), Some(2));
        assert_eq!(t.good(&b, &c, 200), Some(2));
        assert_eq!(t.good(&a, &US, 200), None, "who we hear is not kept");
        assert_eq!(t.good(&b, &US, 200), None, "a link has a direction");
        assert_eq!(t.good(&US, &b, 200 + LINK_TTL_S + 1), None, "stale");
        // A path we are not on teaches only what a relay that hears us hears.
        t.note_path(&path(&[c, a, b, a]), 2, &US, 300, 300);
        assert_eq!(t.entries().len(), 3, "b -> a, not c -> a or a -> b");
        // 1-byte hashes teach nothing.
        t.note_path(&[0x10, 0xB0, 0xC0], 1, &US, 400, 400);
        assert_eq!(t.entries().len(), 3);
    }

    #[test]
    fn copies_of_one_flood_count_once() {
        let mut t = Links::default();
        let (b, c) = ([0xB0, 0xB1], [0xC0, 0xC1]);
        // One flood heard twice: as B sent it, and as C sent it on.
        t.note_path(&path(&[[0x10, 0x11], b]), 2, &US, 7, 100);
        t.note_path(&path(&[[0x10, 0x11], b, c]), 2, &US, 7, 101);
        assert_eq!(t.good(&US, &b, 101), None, "one packet");
        assert_eq!(
            t.entries().iter().find(|l| l.to[..2] == b).unwrap().last_s,
            101
        );
        t.note_path(&path(&[[0x10, 0x11], b]), 2, &US, 8, 200);
        assert_eq!(t.good(&US, &b, 200), Some(2));
    }

    #[test]
    fn a_three_byte_hash_matches_the_two_byte_one_and_replaces_it() {
        let mut t = Links::default();
        t.note_path(&[0x10, 0x11, 0xB0, 0xB1], 2, &US, 100, 100);
        t.note_path(&[0x10, 0x11, 0x12, 0xB0, 0xB1, 0xB2], 3, &US, 200, 200);
        assert_eq!(t.entries().len(), 1);
        assert_eq!(t.entries()[0].size, 3);
        assert_eq!(t.good(&US, &[0xB0, 0xB1], 200), Some(2));
        assert_eq!(t.good(&US, &[0xB0, 0xB1, 0xB2], 200), Some(2));
        assert_eq!(t.good(&US, &[0xB0, 0xB1, 0xFF], 200), None);
    }

    #[test]
    fn detour_skips_the_silent_hop_or_goes_around_it() {
        let (n1, n2, n3, m) = ([0xA0, 0xA1], [0xB0, 0xB1], [0xC0, 0xC1], [0xD0, 0xD1]);
        let left = path(&[n1, n2, n3]);
        let mut t = Links::default();
        assert_eq!(t.detour(&left, 2, &US, 0), None, "nothing known");
        // M hears us, and N2 hears M.
        for now in [10, 20] {
            t.note_path(&path(&[[0x10, 0x11], m, n2]), 2, &US, now, now);
        }
        assert_eq!(t.detour(&left, 2, &US, 30), Some(Detour::Via(pad(&m))));
        assert_eq!(
            t.detour(&path(&[n1]), 2, &US, 30),
            None,
            "no hop after the silent one"
        );
        assert_eq!(
            t.detour(&path(&[m, n2]), 2, &US, 30),
            None,
            "M is the silent one"
        );
        assert_eq!(
            t.detour(&[0xA0, 0xB0, 0xC0], 1, &US, 30),
            None,
            "1-byte hashes"
        );
        // N2 hears us too: skipping is shorter.
        for now in [40, 50] {
            t.note_path(&path(&[[0x10, 0x11], n2]), 2, &US, now, now);
        }
        assert_eq!(t.detour(&left, 2, &US, 60), Some(Detour::Skip));
        assert_eq!(t.detour(&left, 2, &US, 60 + LINK_TTL_S), None, "all stale");
    }
}
