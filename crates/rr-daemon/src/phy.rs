//! LoRa PHY failure capture.
//!
//! A CRC or header error is still a hearing, but it is not a decoded frame.
//! This module keeps the bytes the scan loop could read and the small amount of
//! framing it can safely read from them. Nothing here decrypts, verifies an
//! identity, or turns damaged header bytes into a neighbour assertion.

use crate::neighbours::NodeRow;

/// Bounded, per-process history for the PHY viewer. Like the snoop ring, this
/// is deliberately not persisted: a restart starts a fresh diagnostic window.
pub const PHY_CAP: usize = 500;

/// The viewer's failure label. CRC takes precedence when both IRQ bits are
/// latched, because the buffer status is then the more useful evidence.
pub fn failure_kind(irq: u16) -> &'static str {
    if irq & rustmesh_sx1262::IRQ_CRC_ERROR != 0 {
        "crc"
    } else {
        "header"
    }
}

/// Whether this is a header-only failure for the separate metrics series.
pub fn is_header_only(irq: u16) -> bool {
    irq & rustmesh_sx1262::IRQ_HEADER_ERROR != 0 && irq & rustmesh_sx1262::IRQ_CRC_ERROR == 0
}

/// One LoRa reception that ended in `CRC_ERROR` or `HEADER_ERROR`.
///
/// `len`/`offset` are the chip's buffer-status answer. `raw` is what the FIFO
/// read actually returned; it can be empty or shorter than `len` when a read
/// fails or the chip reports an inconsistent shape. Optional addressing fields
/// are best-effort reads from those bytes, never verified identities.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PhyFailure {
    pub seq: u64,
    pub ts: u64,
    pub protocol: String,
    pub slot: String,
    /// `crc` when `CRC_ERROR` was present, otherwise `header`.
    pub kind: String,
    pub irq: u16,
    pub len: usize,
    pub offset: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snr: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hop_limit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hop_start: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_hash: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hops: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mc_dest_hash: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mc_src_hash: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_error: Option<String>,
    #[serde(skip_serializing)]
    pub raw: Vec<u8>,
}

impl PhyFailure {
    /// Build one record without doing any radio I/O. The scan loop supplies the
    /// bytes it already read; all parsing is length-checked and best-effort.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        protocol: &str,
        slot: &str,
        kind: &str,
        irq: u16,
        len: usize,
        offset: u8,
        raw: Vec<u8>,
        rssi: Option<i8>,
        snr4: Option<i8>,
        read_error: Option<String>,
    ) -> Self {
        let mut out = Self {
            protocol: protocol.to_string(),
            slot: slot.to_string(),
            kind: kind.to_string(),
            irq,
            len,
            offset,
            rssi,
            snr: snr4.map(|s| f32::from(s) / 4.0),
            read_error,
            raw,
            ..Self::default()
        };
        if protocol == "meshtastic" {
            if let Some(h) = rustmesh_meshtastic::RadioHeader::decode(&out.raw) {
                out.from = Some(format!("{:08X}", h.from));
                out.to = Some(format!("{:08X}", h.to));
                out.id = Some(format!("{:08X}", h.id));
                out.hop_limit = Some(h.hop_limit);
                out.hop_start = Some(h.hop_start);
                out.channel_hash = Some(h.channel_hash);
            }
        } else if protocol == "meshcore" {
            if let Some(frame) = rustmesh_meshcore::Frame::parse(&out.raw) {
                out.packet = Some(frame.type_name().to_string());
                out.path = Some(crate::hex::encode(frame.path));
                out.hops = Some(frame.path_hops() as u8);
                if let Some((dest, src)) = frame.unicast_hashes().or_else(|| frame.anon_hashes()) {
                    out.mc_dest_hash = Some(dest);
                    out.mc_src_hash = Some(src);
                }
            }
        }
        out
    }
}

/// The read-only shape served by `/api/phy/failures`.
///
/// The bytes are hex, not text. `header_hex` and `payload_hex` are split only
/// when the protocol's framing parser accepted the damaged bytes; otherwise the
/// whole FIFO dump remains available and the split is absent.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PhyFailureView {
    #[serde(flatten)]
    pub failure: PhyFailure,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_hex: Option<String>,
    /// Whether the header address matches a row in the current neighbour table.
    pub from_known: bool,
    pub to_known: bool,
    /// An announced name is a claim, not a verified identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_name: Option<String>,
    pub summary: String,
    pub caveats: Vec<String>,
}

impl PhyFailureView {
    pub fn of(e: &PhyFailure, neighbours: &[NodeRow]) -> Self {
        let raw_hex = (!e.raw.is_empty()).then(|| crate::hex::encode(&e.raw));
        let mut header_hex = None;
        let mut payload_hex = None;

        if e.protocol == "meshtastic" && e.raw.len() >= rustmesh_meshtastic::HEADER_LEN {
            header_hex = Some(crate::hex::encode(
                &e.raw[..rustmesh_meshtastic::HEADER_LEN],
            ));
            if e.raw.len() > rustmesh_meshtastic::HEADER_LEN {
                payload_hex = Some(crate::hex::encode(
                    &e.raw[rustmesh_meshtastic::HEADER_LEN..],
                ));
            }
        } else if e.protocol == "meshcore" {
            if let Some(frame) = rustmesh_meshcore::Frame::parse(&e.raw) {
                let header_len = e.raw.len().saturating_sub(frame.payload.len());
                header_hex = Some(crate::hex::encode(&e.raw[..header_len]));
                payload_hex = Some(crate::hex::encode(frame.payload));
            }
        }

        let known = |id: Option<&str>| {
            let id = id?;
            neighbours.iter().find(|row| {
                row.base.proto == "meshtastic" && row.base.node().eq_ignore_ascii_case(id)
            })
        };
        let from_row = known(e.from.as_deref());
        let to_row = known(e.to.as_deref());
        let name = |row: Option<&NodeRow>| {
            row.and_then(|row| {
                row.base
                    .name
                    .as_ref()
                    .or(row.extra.short_name.as_ref())
                    .cloned()
            })
        };

        let protocol = match e.protocol.as_str() {
            "meshtastic" => "Meshtastic",
            "meshcore" => "MeshCore",
            _ => "LoRa",
        };
        let failure = match e.kind.as_str() {
            "crc" => "CRC failure",
            "header" => "header failure",
            _ => "PHY failure",
        };
        let mut summary = format!("{protocol} {failure} on {}", e.slot);
        if !e.raw.is_empty() {
            summary.push_str(&format!(" · {} bytes captured", e.raw.len()));
        }
        if let Some(from) = e.from.as_deref() {
            summary.push_str(&format!(" · from {from} (unverified header)"));
        }

        let mut caveats = vec![
            "CRC/header errors do not authenticate the remaining bytes; addresses and framing are unverified reads.".to_string(),
        ];
        if let Some(error) = e.read_error.as_deref() {
            caveats.push(format!("FIFO read failed: {error}"));
        }
        if e.raw.is_empty() {
            caveats.push("No FIFO bytes were captured; there is nothing to decode.".to_string());
        } else if e.protocol == "meshtastic" && e.raw.len() < rustmesh_meshtastic::HEADER_LEN {
            caveats.push(
                "Fewer than 16 bytes: no complete Meshtastic radio header was read.".to_string(),
            );
        } else if e.protocol == "meshcore" && rustmesh_meshcore::Frame::parse(&e.raw).is_none() {
            caveats.push(
                "MeshCore framing did not parse; only the raw FIFO bytes are shown.".to_string(),
            );
        } else if e.protocol != "meshtastic" && e.protocol != "meshcore" {
            caveats
                .push("Protocol is not recognised; only the raw FIFO bytes are shown.".to_string());
        }

        Self {
            failure: e.clone(),
            raw_hex,
            header_hex,
            payload_hex,
            from_known: from_row.is_some(),
            to_known: to_row.is_some(),
            from_name: name(from_row),
            to_name: name(to_row),
            summary,
            caveats,
        }
    }
}

/// One header source's tally across the retained ring — the "which node
/// fails most" answer, served from the same honest bytes as the rows.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PhySourceTally {
    /// The header's `from`, uppercase hex — an unverified read of
    /// possibly damaged bytes, never a verified identity.
    pub from: String,
    pub count: usize,
    pub crc: usize,
    pub header: usize,
    /// The newest ring seq carrying this source: the ordering tie-break,
    /// and the answer to "when was it last seen".
    pub last_seq: u64,
    /// Whether the address matches a row in the current neighbour table.
    pub known: bool,
    /// An announced name is a claim, not a verified identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Tally the retained failures by header `from`, most-failed first with
/// recency breaking ties. Rows with no readable sender — MeshCore frames
/// carry no sender at all, and a short damaged header or a failed FIFO
/// read leaves nothing to read — are never attributed to a source; the
/// returned count says how many were skipped, so a tally can never
/// silently pass itself off for the whole picture.
pub fn top_sources(
    rows: &[PhyFailure],
    neighbours: &[NodeRow],
    limit: usize,
) -> (Vec<PhySourceTally>, usize) {
    let mut tally: Vec<PhySourceTally> = Vec::new();
    let mut unsourced = 0usize;
    for e in rows {
        let Some(from) = e.from.as_deref() else {
            unsourced += 1;
            continue;
        };
        let idx = match tally.iter().position(|t| t.from.eq_ignore_ascii_case(from)) {
            Some(i) => i,
            None => {
                tally.push(PhySourceTally {
                    from: from.to_uppercase(),
                    ..Default::default()
                });
                tally.len() - 1
            }
        };
        let t = &mut tally[idx];
        t.count += 1;
        if e.kind == "header" {
            t.header += 1;
        } else {
            t.crc += 1;
        }
        t.last_seq = t.last_seq.max(e.seq);
    }
    // Resolve names once per tally row, not once per failure row.
    for t in &mut tally {
        if let Some(row) = neighbours.iter().find(|row| {
            row.base.proto == "meshtastic" && row.base.node().eq_ignore_ascii_case(&t.from)
        }) {
            t.known = true;
            t.name = row
                .base
                .name
                .clone()
                .or_else(|| row.extra.short_name.clone());
        }
    }
    tally.sort_by(|a, b| b.count.cmp(&a.count).then(b.last_seq.cmp(&a.last_seq)));
    tally.truncate(limit);
    (tally, unsourced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::neighbours::{Neighbour, NodeExtra};

    fn mt_from(from: u32, kind: &str, seq: u64) -> PhyFailure {
        let h = rustmesh_meshtastic::RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from,
            id: 0x1234_5678,
            hop_limit: 5,
            hop_start: 7,
            channel_hash: 0x08,
            want_ack: false,
            via_mqtt: false,
            next_hop: 0,
            relay_node: 0,
        };
        let mut raw = h.encode().to_vec();
        raw.extend_from_slice(&[0xaa]);
        let mut e = PhyFailure::new(
            "meshtastic",
            "longfast",
            kind,
            if kind == "header" { 0x22 } else { 0x42 },
            raw.len(),
            0,
            raw,
            None,
            None,
            None,
        );
        e.seq = seq;
        e
    }

    #[test]
    fn the_tally_groups_by_sender_and_never_invents_one_for_a_senderless_failure() {
        let raw = rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_TXT_MSG, &[1, 2, 3]);
        let mut mc = PhyFailure::new(
            "meshcore",
            "meshcore-us",
            "crc",
            0x42,
            raw.len(),
            0,
            raw,
            None,
            None,
            None,
        );
        mc.seq = 5;
        let mut short = PhyFailure::new(
            "meshtastic",
            "longfast",
            "crc",
            0x42,
            3,
            0,
            vec![1, 2, 3],
            None,
            None,
            None,
        );
        short.seq = 6;
        let rows = vec![
            mt_from(0xDEAD_BEEF, "crc", 1),
            mt_from(0xDEAD_BEEF, "crc", 2),
            mt_from(0xDEAD_BEEF, "header", 3),
            mt_from(0xBEEF_DEAD, "crc", 4),
            mc,
            short,
        ];
        let (tally, unsourced) = top_sources(&rows, &[], 8);
        assert_eq!(unsourced, 2);
        assert_eq!(tally.len(), 2);
        assert_eq!(tally[0].from, "DEADBEEF");
        assert_eq!(tally[0].count, 3);
        assert_eq!(tally[0].crc, 2);
        assert_eq!(tally[0].header, 1);
        assert_eq!(tally[0].last_seq, 3);
        assert_eq!(tally[1].from, "BEEFDEAD");
        assert_eq!(tally[1].count, 1);
    }

    #[test]
    fn the_tally_breaks_ties_by_recency_and_names_known_sources_as_claims() {
        let rows = vec![
            mt_from(0x1111_1111, "crc", 10),
            mt_from(0x2222_2222, "crc", 20),
        ];
        let (tally, _) = top_sources(&rows, &[], 8);
        assert_eq!(tally[0].from, "22222222");
        assert_eq!(tally[1].from, "11111111");

        let row = NodeRow::new(
            Neighbour {
                id: "mt:11111111".into(),
                proto: "meshtastic".into(),
                name: Some("announced".into()),
                ..Neighbour::default()
            },
            NodeExtra::default(),
        );
        let (tally, _) = top_sources(&rows, &[row], 8);
        let known = tally.iter().find(|t| t.from == "11111111").unwrap();
        assert!(known.known);
        assert_eq!(known.name.as_deref(), Some("announced"));
        assert!(!tally.iter().find(|t| t.from == "22222222").unwrap().known);
    }

    fn mt_frame() -> Vec<u8> {
        let h = rustmesh_meshtastic::RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from: 0xDEAD_BEEF,
            id: 0x1234_5678,
            hop_limit: 5,
            hop_start: 7,
            channel_hash: 0x78,
            want_ack: false,
            via_mqtt: false,
            next_hop: 0,
            relay_node: 0,
        };
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        frame
    }

    #[test]
    fn a_short_or_unreadable_failure_still_has_an_honest_view() {
        let short = PhyFailure::new(
            "meshtastic",
            "longfast",
            "header",
            0x20,
            4,
            0,
            vec![1, 2, 3, 4],
            None,
            None,
            Some("read failed".into()),
        );
        let view = PhyFailureView::of(&short, &[]);
        assert!(view.raw_hex.is_some());
        assert!(view.header_hex.is_none());
        assert!(view.failure.from.is_none());
        assert!(view.caveats.iter().any(|c| c.contains("16 bytes")));
        assert!(view.caveats.iter().any(|c| c.contains("read failed")));

        let empty = PhyFailure::new(
            "meshcore",
            "meshcore-us",
            "crc",
            0x40,
            0,
            0,
            Vec::new(),
            None,
            None,
            None,
        );
        let view = PhyFailureView::of(&empty, &[]);
        assert!(view.raw_hex.is_none());
        assert!(view.caveats.iter().any(|c| c.contains("nothing to decode")));
    }

    #[test]
    fn a_known_meshtastic_sender_is_a_claim_not_a_verified_identity() {
        let row = NodeRow::new(
            Neighbour {
                id: "mt:DEADBEEF".into(),
                proto: "meshtastic".into(),
                name: Some("known neighbour".into()),
                ..Neighbour::default()
            },
            NodeExtra::default(),
        );
        let failure = PhyFailure::new(
            "meshtastic",
            "longfast",
            "crc",
            0x42,
            19,
            0,
            mt_frame(),
            Some(-70),
            Some(40),
            None,
        );
        let view = PhyFailureView::of(&failure, &[row]);
        assert_eq!(view.failure.from.as_deref(), Some("DEADBEEF"));
        assert_eq!(view.failure.to.as_deref(), Some("FFFFFFFF"));
        assert!(view.from_known);
        assert_eq!(view.from_name.as_deref(), Some("known neighbour"));
        assert!(!view.to_known);
        assert_eq!(view.header_hex.as_ref().map(String::len), Some(32));
        assert_eq!(view.payload_hex.as_ref().map(String::len), Some(6));
    }

    #[test]
    fn meshcore_hashes_are_read_as_hashes_not_invented_addresses() {
        let raw = rustmesh_meshcore::build_flood_frame(
            rustmesh_meshcore::PT_TXT_MSG,
            &[0x4d, 0x7d, 0xaa, 0xbb],
        );
        let failure = PhyFailure::new(
            "meshcore",
            "meshcore-us",
            "crc",
            0x42,
            raw.len(),
            0,
            raw,
            None,
            None,
            None,
        );
        let view = PhyFailureView::of(&failure, &[]);
        assert_eq!(view.failure.packet.as_deref(), Some("TXT"));
        assert_eq!(view.failure.mc_dest_hash, Some(0x4d));
        assert_eq!(view.failure.mc_src_hash, Some(0x7d));
        assert!(view.failure.from.is_none());
        assert!(view.header_hex.is_some());
        assert!(view.payload_hex.is_some());
    }

    #[test]
    fn irq_classification_is_a_partition_and_malformed_bytes_are_safe() {
        assert_eq!(failure_kind(0x40), "crc");
        assert_eq!(failure_kind(0x20), "header");
        assert_eq!(failure_kind(0x60), "crc");
        assert!(!is_header_only(0x60));
        assert!(is_header_only(0x20));

        for raw in [vec![0xff], vec![0x00, 0x00, 0x00], vec![0xff; 64]] {
            let failure = PhyFailure::new(
                "meshcore",
                "meshcore-us",
                "header",
                0x20,
                raw.len(),
                0,
                raw,
                None,
                None,
                None,
            );
            let view = PhyFailureView::of(&failure, &[]);
            assert!(!view.summary.is_empty());
            assert!(!view.caveats.is_empty());
        }
    }
}
