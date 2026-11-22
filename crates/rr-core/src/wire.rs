//! Over-the-air frame codecs.

/// Meshtastic LoRa radio frame (2.x).
///
/// Wire layout (little endian), exactly 16 bytes ahead of the encrypted
/// payload:
///
/// ```text
/// 0..4   to        (0xFFFFFFFF = broadcast)
/// 4..8   from
/// 8..12  id
/// 12     flags: bits 2:0 hop_limit, bits 7:5 hop_start
/// 13     channel hash (low byte of the channel-name FNV — opaque relay hint)
/// 14     next_hop   (last byte, 0 = unset)
/// 15     relay_node (last byte of last relaying node)
/// ```
pub mod meshtastic {
    /// Total header length in bytes.
    pub const HEADER_LEN: usize = 16;
    /// Broadcast destination.
    pub const BROADCAST: u32 = 0xFFFF_FFFF;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RadioHeader {
        pub to: u32,
        pub from: u32,
        pub id: u32,
        pub hop_limit: u8,
        pub hop_start: u8,
        pub channel_hash: u8,
        pub next_hop: u8,
        pub relay_node: u8,
    }

    impl RadioHeader {
        pub fn decode(f: &[u8]) -> Option<Self> {
            if f.len() < HEADER_LEN {
                return None;
            }
            let g = |o: usize| u32::from_le_bytes([f[o], f[o + 1], f[o + 2], f[o + 3]]);
            Some(Self {
                to: g(0),
                from: g(4),
                id: g(8),
                hop_limit: f[12] & 0x07,
                hop_start: (f[12] >> 5) & 0x07,
                channel_hash: f[13],
                next_hop: f[14],
                relay_node: f[15],
            })
        }

        pub fn encode(&self) -> [u8; HEADER_LEN] {
            let mut o = [0u8; HEADER_LEN];
            o[0..4].copy_from_slice(&self.to.to_le_bytes());
            o[4..8].copy_from_slice(&self.from.to_le_bytes());
            o[8..12].copy_from_slice(&self.id.to_le_bytes());
            o[12] = (self.hop_limit & 0x07) | ((self.hop_start & 0x07) << 5);
            o[13] = self.channel_hash;
            o[14] = self.next_hop;
            o[15] = self.relay_node;
            o
        }

        pub fn is_broadcast(&self) -> bool {
            self.to == BROADCAST
        }
    }

    /// Router re-broadcast verdict for a received frame (isolated-network
    /// repeater rules, Meshtastic 2.x ROUTER semantics, no decryption).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Verdict {
        /// Retransmit: decrement hop_limit, stamp relay_node with `self_id`.
        Relay,
        /// Originator of this packet, or hop_limit exhausted, or unicast we
        /// are not the next hop for: stay silent.
        Skip,
    }

    pub fn rebroadcast_verdict(h: &RadioHeader, self_id: Option<u32>) -> Verdict {
        if Some(h.from) == self_id || !h.is_broadcast() || h.hop_limit == 0 {
            Verdict::Skip
        } else {
            Verdict::Relay
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn sample() -> RadioHeader {
            RadioHeader {
                to: BROADCAST,
                from: 0xDE_AD_BE_EF,
                id: 0x1234_5678,
                hop_limit: 3,
                hop_start: 3,
                channel_hash: 0x52,
                next_hop: 0,
                relay_node: 0xAB,
            }
        }

        #[test]
        fn round_trip() {
            let h = sample();
            let bytes = h.encode();
            assert_eq!(RadioHeader::decode(&bytes), Some(h));
        }

        #[test]
        fn flags_packing() {
            // hop_limit=3, hop_start=3 -> 0b011_00011 = 0x63
            assert_eq!(sample().encode()[12], 0x63);
            // real-world LongFast first hop often shows hop_limit=3 hop_start=3
            let f = [
                0xFF, 0xFF, 0xFF, 0xFF, 0x01, 0x02, 0x03, 0x04, 0x0A, 0x0B, 0x0C, 0x0D, 0x63, 0x52,
                0x00, 0xEF,
            ];
            let h = RadioHeader::decode(&f).unwrap();
            assert_eq!((h.hop_limit, h.hop_start), (3, 3));
            assert_eq!(h.from, 0x0403_0201);
            assert!(h.is_broadcast());
        }

        #[test]
        fn verdicts() {
            let mut h = sample();
            assert_eq!(rebroadcast_verdict(&h, None), Verdict::Relay);
            assert_eq!(rebroadcast_verdict(&h, Some(h.from)), Verdict::Skip);
            h.hop_limit = 0;
            assert_eq!(rebroadcast_verdict(&h, None), Verdict::Skip);
            let mut u = sample();
            u.to = 0x42;
            assert_eq!(rebroadcast_verdict(&u, None), Verdict::Skip);
        }

        #[test]
        fn decode_rejects_short_frames() {
            assert_eq!(RadioHeader::decode(&[0u8; 15]), None);
        }
    }
}
