//! Neighbour table: who we can hear, per airframe.
//!
//! Meshtastic gives us a cleartext `from` in every radio header, so MT
//! neighbours are simply the nodes we hear. MeshCore has no cleartext sender
//! (flood paths carry 3-byte identity hashes), so MC neighbours come from
//! `ADVERT` packets: keyed by the first path hash, or by a hash of the
//! advert payload when the path is empty, and enriched with the advert's
//! name/type/position.
//!
//! The table is capped and TTL-pruned, mirrored into the companion socket
//! (`ctl nodes`) and persisted with the rest of the daemon state.

use serde::{Deserialize, Serialize};

pub const PROTO_MT: &str = "meshtastic";
pub const PROTO_MC: &str = "meshcore";

/// One heard neighbour. `id` is a display key, not a MeshCore/Meshtastic
/// identity: `mt:<8-hex node>` or `mc:<6-hex identity/advert hash>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Neighbour {
    pub id: String,
    pub proto: String,
    pub name: Option<String>,
    /// MeshCore advert type name (chat/repeater/room/sensor), absent for MT.
    pub kind: Option<String>,
    pub heard: u32,
    pub last_seen: u64,
    pub rssi: Option<i8>,
    /// Best SNR seen (dB × 4, the radio's own unit).
    pub snr4: Option<i8>,
    /// Position in degrees × 1e6 (MeshCore adverts).
    pub lat: Option<i32>,
    pub lon: Option<i32>,
}

#[derive(Debug)]
pub struct Table {
    cap: usize,
    ttl_s: u64,
    rows: Vec<Neighbour>,
}

impl Table {
    /// `ttl_s` drops entries not heard from recently; `cap` bounds the file
    /// and the socket reply.
    pub fn new(cap: usize, ttl_s: u64) -> Self {
        Self {
            cap,
            ttl_s,
            rows: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&Neighbour> {
        self.rows.iter().find(|r| r.id == id)
    }

    /// Most recently heard first.
    pub fn snapshot(&self) -> Vec<Neighbour> {
        let mut rows = self.rows.clone();
        rows.sort_by_key(|r| std::cmp::Reverse(r.last_seen));
        rows
    }

    pub fn load(&mut self, rows: Vec<Neighbour>, now: u64) {
        self.rows = rows;
        self.prune(now);
    }

    pub fn prune(&mut self, now: u64) {
        let ttl = self.ttl_s;
        self.rows
            .retain(|r| now.saturating_sub(r.last_seen) <= ttl || r.last_seen == 0);
    }

    fn touch(&mut self, id: &str, proto: &str, now: u64) -> &mut Neighbour {
        if self.rows.iter().position(|r| r.id == id).is_none() {
            if self.rows.len() >= self.cap {
                // Evict the stalest row to keep the table bounded.
                let worst = self
                    .rows
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| r.last_seen)
                    .map(|(i, _)| i);
                if let Some(i) = worst {
                    self.rows.remove(i);
                }
            }
            self.rows.push(Neighbour {
                id: id.to_string(),
                proto: proto.to_string(),
                name: None,
                kind: None,
                heard: 0,
                last_seen: 0,
                rssi: None,
                snr4: None,
                lat: None,
                lon: None,
            });
        }
        let r = self
            .rows
            .iter_mut()
            .find(|r| r.id == id)
            .expect("row just inserted");
        r.heard += 1;
        r.last_seen = now;
        r
    }

    /// Heard a Meshtastic frame from `from` (cleartext header).
    pub fn note_mt(&mut self, from: u32, rssi: i8, snr4: i8, now: u64) {
        let id = format!("mt:{from:08X}");
        let r = self.touch(&id, PROTO_MT, now);
        r.rssi = Some(rssi);
        r.snr4 = Some(snr4.max(r.snr4.unwrap_or(i8::MIN)));
    }

    /// Heard a MeshCore advert; `key` identifies the sender, `a` decodes it.
    pub fn note_mc_advert(
        &mut self,
        key: &str,
        a: &rr_meshcore::relay::Advert,
        rssi: i8,
        snr4: i8,
        now: u64,
    ) -> bool {
        let id = format!("mc:{key}");
        let fresh = self.get(&id).is_none();
        let r = self.touch(&id, PROTO_MC, now);
        r.kind = Some(rr_meshcore::relay::adv_type_name(a.adv_type).to_string());
        if let Some(n) = a.name.as_deref().map(str::trim) {
            if !n.is_empty() {
                r.name = Some(n.to_string());
            }
        }
        if a.lat.is_some() {
            r.lat = a.lat;
            r.lon = a.lon;
        }
        r.rssi = Some(rssi);
        r.snr4 = Some(snr4.max(r.snr4.unwrap_or(i8::MIN)));
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advert(name: &str, adv_type: u8) -> rr_meshcore::relay::Advert {
        rr_meshcore::relay::Advert {
            pubkey: [0xAA; 32],
            timestamp: 1_795_572_832,
            adv_type,
            name: Some(name.to_string()),
            lat: Some(37_123_456),
            lon: Some(-122_123_456),
        }
    }

    #[test]
    fn advert_rows_merge_and_count() {
        let mut t = Table::new(8, 3600);
        assert!(t.note_mc_advert("aabbcc", &advert("repeater-1", 2), -70, 24, 100));
        assert!(!t.note_mc_advert("aabbcc", &advert("repeater-1", 2), -66, 30, 120));
        let r = t.get("mc:aabbcc").unwrap();
        assert_eq!(r.heard, 2);
        assert_eq!(r.name.as_deref(), Some("repeater-1"));
        assert_eq!(r.kind.as_deref(), Some("repeater"));
        assert_eq!((r.rssi, r.snr4), (Some(-66), Some(30)));
        assert_eq!(r.lat, Some(37_123_456));
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn mt_and_mc_coexist_and_prune() {
        let mut t = Table::new(8, 100);
        t.note_mt(0xDEAD_BEEF, -80, 8, 1000);
        t.note_mc_advert("112233", &advert("c", 1), -70, 8, 1001);
        assert_eq!(t.len(), 2);
        assert_eq!(t.get("mt:DEADBEEF").unwrap().proto, PROTO_MT);
        assert_eq!(t.snapshot()[0].id, "mc:112233", "newest first");
        t.prune(1200); // 199 s > ttl
        assert!(t.is_empty());
    }

    #[test]
    fn cap_evicts_stalest() {
        let mut t = Table::new(2, 3600);
        for (i, id) in ["aa", "bb", "cc"].iter().enumerate() {
            t.note_mc_advert(id, &advert("x", 1), -70, 0, 100 + i as u64);
        }
        assert_eq!(t.len(), 2);
        assert!(t.get("mc:aa").is_none(), "stalest evicted");
    }

    #[test]
    fn mc_rows_key_on_the_advertised_node() {
        // The engine keys adverts on Advert::node_id() (a public-key prefix,
        // as in MeshCore), never on the flood path — a relayed advert carries
        // the relay's hash, and a zero-hop advert has no path at all.
        let mut t = Table::new(8, 3600);
        let a = advert("corruptedstack", 1);
        assert_eq!(a.node_id(), "aaaaaa");
        t.note_mc_advert(&a.node_id(), &a, -70, 8, 10);
        assert!(t.get("mc:aaaaaa").is_some());
    }
}
