//! Routes from here to repeaters that were seen working the way we would
//! send, for standing in on directed packets (`[retry] overhear`).
//!
//! Ported from the reference firmware's `yayrf-core/src/meshcore/routes.rs`
//! (heapless → std, feature gate → the daemon's config gate). Two sources,
//! each a chain of hops in the direction of travel whose first hop hears us:
//!
//! - a flood path after our own hash: each relay after us heard the one
//!   before it;
//! - a directed packet's path from our own hash on, or from a hop on it
//!   that hears us (`links`): its sender chose it from an exchange that
//!   worked (MeshCore takes paths from PATH returns).
//!
//! The shortest route seen to each repeater is kept, a newer one of the
//! same length replacing it. Flood paths read backwards would give more
//! routes, but links are often one-way: those routes cost delivery in
//! simulation with asymmetry. Only 2- and 3-byte hashes, as for [`crate::mc_links`].

/// Repeaters routed to.
pub const ROUTES: usize = 64;
/// Longest route kept, hops.
pub const MAX_HOPS: usize = 8;
/// A route is used when seen within this many seconds.
pub const ROUTE_TTL_S: u32 = 6 * 60 * 60;
const HASH_MAX: usize = 3;

/// A route to one repeater.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    /// The repeater's hash (`size` bytes used).
    pub to: [u8; HASH_MAX],
    /// Hash size of `path`.
    pub size: u8,
    /// Its hops from us, first to last (the last is `to`), `size` bytes each.
    pub path: Vec<u8>,
    /// Monotonic seconds when last seen.
    pub last_s: u32,
}

impl Route {
    /// Hops.
    pub fn hops(&self) -> usize {
        self.path.len() / self.size as usize
    }
}

/// Route table.
#[derive(Clone, Debug, Default)]
pub struct Routes {
    list: Vec<Route>,
}

fn same(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().min(b.len()).min(HASH_MAX);
    n >= 2 && a[..n] == b[..n]
}

impl Routes {
    /// Entries.
    #[allow(dead_code)] // public API of the library crate this module moved out of; the scan loop has no caller for it yet
    pub fn entries(&self) -> &[Route] {
        &self.list
    }

    /// Learn a chain of hops that works in the direction we would send
    /// (`hs` bytes per hash, the first hop hearing us): a route to each hop
    /// on it, up to that hop.
    pub fn note_forward(&mut self, chain: &[u8], hs: usize, now_s: u32) {
        if !(2..=HASH_MAX).contains(&hs) {
            return;
        }
        let n = (chain.len() / hs).min(MAX_HOPS);
        for j in 0..n {
            let mut route: Vec<u8> = Vec::new();
            route.extend_from_slice(&chain[..(j + 1) * hs]);
            self.put(&chain[j * hs..(j + 1) * hs], hs, route, now_s);
        }
    }

    fn put(&mut self, to: &[u8], hs: usize, path: Vec<u8>, now_s: u32) {
        let hops = path.len() / hs;
        if let Some(r) = self
            .list
            .iter_mut()
            .find(|r| same(&r.to[..r.size as usize], to))
        {
            let stale = now_s.saturating_sub(r.last_s) > ROUTE_TTL_S;
            if stale || hops < r.hops() || (hops == r.hops() && hs >= r.size as usize) {
                let mut t = [0; HASH_MAX];
                t[..hs].copy_from_slice(to);
                (r.to, r.size, r.path, r.last_s) = (t, hs as u8, path, now_s);
            }
            return;
        }
        if self.list.len() >= ROUTES {
            let oldest = (0..self.list.len())
                .min_by_key(|&i| self.list[i].last_s)
                .unwrap_or(0);
            self.list.swap_remove(oldest);
        }
        let mut t = [0; HASH_MAX];
        t[..hs].copy_from_slice(to);
        self.list.push(Route {
            to: t,
            size: hs as u8,
            path,
            last_s: now_s,
        });
    }

    /// A fresh route to the repeater `to` usable with `hs`-byte hashes.
    pub fn to(&self, to: &[u8], hs: usize, now_s: u32) -> Option<&Route> {
        self.list.iter().find(|r| {
            r.size as usize >= hs
                && same(&r.to[..r.size as usize], to)
                && now_s.saturating_sub(r.last_s) <= ROUTE_TTL_S
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forward_chain_routes_to_each_hop_on_it_in_order() {
        let mut t = Routes::default();
        let (a, b, c) = ([0xA0, 0xA1], [0xB0, 0xB1], [0xC0, 0xC1]);
        t.note_forward(&[a, b, c].concat(), 2, 10);
        assert_eq!(t.to(&a, 2, 10).unwrap().path.as_slice(), &a);
        assert_eq!(
            t.to(&c, 2, 10).unwrap().path.as_slice(),
            &[a, b, c].concat()
        );
        // A shorter way to C replaces it; a longer one does not, until stale.
        t.note_forward(&[b, c].concat(), 2, 20);
        assert_eq!(t.to(&c, 2, 20).unwrap().hops(), 2);
        t.note_forward(&[a, b, a, c].concat(), 2, 30);
        assert_eq!(t.to(&c, 2, 30).unwrap().hops(), 2);
        assert!(t.to(&c, 2, 20 + ROUTE_TTL_S + 1).is_none());
        // 1-byte hashes teach nothing; a 3-byte route serves 2-byte paths.
        t.note_forward(&[0xD0], 1, 10);
        assert!(t.to(&[0xD0], 1, 10).is_none());
        t.note_forward(&[0xD0, 0xD1, 0xD2], 3, 10);
        assert!(t.to(&[0xD0, 0xD1], 2, 10).is_some());
        assert!(
            t.to(&b, 3, 10).is_none(),
            "a 2-byte route cannot fill 3-byte paths"
        );
    }
}
