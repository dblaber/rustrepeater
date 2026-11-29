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
    /// Relays that carried the **most recent** frame from this node: `Some(0)`
    /// means the frame came from the node itself — this antenna heard it, not a
    /// repeater's copy — which is the entire content of "direct". `None` means no
    /// frame we have heard from it carried a hop count we could interpret.
    ///
    /// It is the last frame's count, not the best ever, on purpose: "can I reach
    /// it now" is the question a repeater operator asks, and the best-ever count
    /// answers a different one. [`Neighbour::direct_seen`] keeps the other half.
    #[serde(default)]
    pub hops: Option<u8>,
    /// Last time we heard this node at zero hops (`0` = never). A node that is
    /// usually in range and is not right now is a different fact from one we
    /// have only ever heard through someone else, and only a timestamp can tell
    /// them apart.
    #[serde(default)]
    pub direct_seen: u64,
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
                hops: None,
                direct_seen: 0,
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
    /// `rssi`/`snr4` are `Option` because `GetPacketStatus` can fail: a failed
    /// read is not a measurement of 0 dBm (which would read as "this node is
    /// next to us"), and must not overwrite the last real one.
    pub fn note_mt(
        &mut self,
        from: u32,
        rssi: Option<i8>,
        snr4: Option<i8>,
        hops: Option<u8>,
        now: u64,
    ) {
        let id = format!("mt:{from:08X}");
        let r = self.touch(&id, PROTO_MT, now);
        note_signal(r, rssi, snr4);
        note_hops(r, hops, now);
    }

    /// Heard a MeshCore advert; `key` identifies the sender, `a` decodes it,
    /// `hops` is how many path entries the frame carried (`0` = it came from the
    /// advertiser itself).
    pub fn note_mc_advert(
        &mut self,
        key: &str,
        a: &rr_meshcore::relay::Advert,
        rssi: Option<i8>,
        snr4: Option<i8>,
        hops: Option<u8>,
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
        note_signal(r, rssi, snr4);
        note_hops(r, hops, now);
        fresh
    }
}

/// Record how the frame reached us. Zero relays is the only sighting that can be
/// called direct, and it stamps [`Neighbour::direct_seen`] so a node that is out
/// of range *today* still shows when it was last in range.
///
/// `None` (a header whose hop pair makes no sense, so nothing was learned)
/// leaves both fields alone rather than downgrading a known answer to unknown —
/// the same rule [`note_signal`] applies to a failed `GetPacketStatus`.
fn note_hops(r: &mut Neighbour, hops: Option<u8>, now: u64) {
    let Some(hops) = hops else { return };
    r.hops = Some(hops);
    if hops == 0 {
        r.direct_seen = now;
    }
}

/// Record a radio measurement, keeping the previous best when this frame's
/// `GetPacketStatus` failed.
fn note_signal(r: &mut Neighbour, rssi: Option<i8>, snr4: Option<i8>) {
    if rssi.is_some() {
        r.rssi = rssi;
    }
    r.snr4 = snr4.max(r.snr4);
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

    /// A node we usually hear directly and do not hear directly *now* is a
    /// different fact from one we have only ever heard through a repeater, and
    /// the two numbers separate them: `hops` is the latest frame, `direct_seen`
    /// the last time it was us who heard it.
    ///
    /// The shapes are the captured pair in `examples/airframes-live.hexl`: the
    /// advert as the node sent it (`11 00 …`, no path) and the same advert as a
    /// repeater copied it (`11 01 35 …`, one path entry).
    #[test]
    fn a_relayed_copy_does_not_erase_that_we_heard_the_node_itself() {
        let mut t = Table::new(8, 3600);
        t.note_mc_advert(
            "b40142",
            &advert("Corruptedstack Rep", 2),
            Some(-71),
            Some(28),
            Some(0),
            100,
        );
        assert_eq!(
            (
                t.get("mc:b40142").unwrap().hops,
                t.get("mc:b40142").unwrap().direct_seen
            ),
            (Some(0), 100)
        );
        // A repeater's copy arrives later. Still the same node (fact 19: the
        // advertiser's identity is in the payload, never the flood path).
        t.note_mc_advert(
            "b40142",
            &advert("Corruptedstack Rep", 2),
            Some(-88),
            Some(12),
            Some(1),
            140,
        );
        let r = t.get("mc:b40142").unwrap();
        assert_eq!(r.hops, Some(1), "the latest sighting is not direct");
        assert_eq!(r.direct_seen, 100, "and we have not forgotten that it was");
        // RSSI is the *last* frame's level (only SNR keeps a best-ever), so the
        // row now reports the relayed copy's −88. That is exactly why the hop
        // count has to travel with it: that reading describes the repeater.
        assert_eq!(r.rssi, Some(-88), "the row reports the frame we last heard");
        assert_eq!(r.snr4, Some(28), "while SNR keeps the best ever heard");

        // A node we have only ever heard through someone else.
        t.note_mc_advert(
            "350000",
            &advert("Deadc0de", 2),
            Some(-80),
            Some(8),
            Some(2),
            200,
        );
        let r = t.get("mc:350000").unwrap();
        assert_eq!((r.hops, r.direct_seen), (Some(2), 0), "never direct");
    }

    #[test]
    fn advert_rows_merge_and_count() {
        let mut t = Table::new(8, 3600);
        assert!(t.note_mc_advert(
            "aabbcc",
            &advert("repeater-1", 2),
            Some(-70),
            Some(24),
            Some(0),
            100
        ));
        assert!(!t.note_mc_advert(
            "aabbcc",
            &advert("repeater-1", 2),
            Some(-66),
            Some(30),
            Some(1),
            120
        ));
        let r = t.get("mc:aabbcc").unwrap();
        assert_eq!(r.heard, 2);
        assert_eq!(r.name.as_deref(), Some("repeater-1"));
        assert_eq!(r.kind.as_deref(), Some("repeater"));
        assert_eq!((r.rssi, r.snr4), (Some(-66), Some(30)));
        assert_eq!(r.lat, Some(37_123_456));
        // The second advert came in on someone else's flood path, and the row
        // reports the frame we last heard, not the best one ever.
        assert_eq!(r.hops, Some(1));
        assert_eq!(r.direct_seen, 100, "zero-hop sighting, at the first advert");
        assert_eq!(t.len(), 1);
    }

    /// A frame whose `GetPacketStatus` read failed reports no measurement.
    /// Recording that as `0` dBm did happen, and it is worse than nothing: it
    /// reads as an exceptionally strong signal (the live log carried `rssi=0`
    /// for frames a second receiver measured at −1 dBm), it beats every real
    /// reading in any "best RSSI" comparison, and it silently overwrites the
    /// last honest number.
    #[test]
    fn a_failed_radio_read_keeps_the_last_real_measurement() {
        let mut t = Table::new(8, 3600);
        t.note_mt(0xF00D_1A2B, Some(-55), Some(50), Some(0), 100);
        t.note_mt(0xF00D_1A2B, None, None, None, 120);
        let r = t.get("mt:F00D1A2B").unwrap();
        assert_eq!((r.rssi, r.snr4), (Some(-55), Some(50)));
        assert_eq!(r.heard, 2, "the frame was still heard");
    }

    #[test]
    fn mt_and_mc_coexist_and_prune() {
        let mut t = Table::new(8, 100);
        t.note_mt(0xDEAD_BEEF, Some(-80), Some(8), Some(2), 1000);
        t.note_mc_advert("112233", &advert("c", 1), Some(-70), Some(8), Some(0), 1001);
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
            t.note_mc_advert(
                id,
                &advert("x", 1),
                Some(-70),
                Some(0),
                Some(0),
                100 + i as u64,
            );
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
        t.note_mc_advert(&a.node_id(), &a, Some(-70), Some(8), Some(0), 10);
        assert!(t.get("mc:aaaaaa").is_some());
    }
}
