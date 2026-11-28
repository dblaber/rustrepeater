//! Meshtastic 2.x air frames: header codec, rebroadcast verdicts, channel
//! crypto. Crypto is cross-validated byte-exact against firmware/Node.js
//! vectors — extend, don't re-audit (AGENTS.md §Verified facts 12).

pub use meshtastic::{crypto, rebroadcast_verdict, RadioHeader, Verdict, BROADCAST, HEADER_LEN};

pub mod presets;
pub mod role;

pub use presets::Preset;
pub use role::{
    clamp_delay_ms, cw_size_for_snr, slot_time_ms, snr_db, tx_delay_ms, worst_delay_ms, Role,
    CW_MAX, CW_MIN, SNR_MAX_DB, SNR_MIN_DB,
};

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

    /// Re-broadcast verdict for a received frame (isolated-network repeater
    /// rules — no decryption; device-role timing happens in the engine).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Verdict {
        /// Retransmit: decrement hop_limit, stamp relay_node with `self_id`.
        Relay,
        /// Originator of this packet, or hop_limit exhausted, or unicast we
        /// are not the next hop for: stay silent.
        Skip,
    }

    pub fn rebroadcast_verdict(h: &RadioHeader, self_id: Option<u32>) -> Verdict {
        // Firmware (NextHopRouter::perhapsRebroadcast) ignores id-0 packets
        // entirely — including the broadcast case — and so do we.
        if h.id == 0 || Some(h.from) == self_id || !h.is_broadcast() || h.hop_limit == 0 {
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
            // Firmware ignores id-0 broadcasts (NextHopRouter::perhapsRebroadcast).
            let mut zero = sample();
            zero.id = 0;
            assert_eq!(rebroadcast_verdict(&zero, None), Verdict::Skip);
        }

        #[test]
        fn decode_rejects_short_frames() {
            assert_eq!(RadioHeader::decode(&[0u8; 15]), None);
        }
    }

    /// Channel crypto: XOR channel hash, AES-CTR payload encryption, and the
    /// minimal `mesh.proto.Data` encoder (facts from firmware Channels.cpp /
    /// CryptoEngine.cpp, clean-room).
    pub mod crypto {
        use aes::cipher::{KeyIvInit, StreamCipher};
        use aes::{Aes128, Aes256};
        use ctr::Ctr32BE;

        /// Channel hash: XOR of the channel name bytes ^ XOR of the PSK
        /// bytes (non-AEAD channels).
        pub fn channel_hash(name: &[u8], psk: &[u8]) -> u8 {
            name.iter().chain(psk.iter()).fold(0u8, |a, &b| a ^ b)
        }

        /// 128-bit CTR IV: packet id (u32 LE) + 4 zero bytes + sender node
        /// (u32 LE) + 4 zero bytes.
        pub fn nonce(from: u32, id: u32) -> [u8; 16] {
            let mut n = [0u8; 16];
            n[0..4].copy_from_slice(&id.to_le_bytes());
            n[8..12].copy_from_slice(&from.to_le_bytes());
            n
        }

        /// AES-CTR in place; key must be 16 or 32 bytes (AES-128/256).
        pub fn aes_ctr(key: &[u8], nonce: &[u8; 16], data: &mut [u8]) {
            match key.len() {
                16 => {
                    let mut c = Ctr32BE::<Aes128>::new(key.into(), nonce.into());
                    c.apply_keystream(data);
                }
                32 => {
                    let mut c = Ctr32BE::<Aes256>::new(key.into(), nonce.into());
                    c.apply_keystream(data);
                }
                _ => panic!("psk must be 16 or 32 bytes"),
            }
        }

        /// Encrypt a channel payload for `from`/`id` (CTR is symmetric).
        pub fn encrypt_channel(key: &[u8], from: u32, id: u32, data: &[u8]) -> Vec<u8> {
            let mut out = data.to_vec();
            aes_ctr(key, &nonce(from, id), &mut out);
            out
        }

        /// Encode `mesh.proto.Data` with just `portnum` (field 1, varint)
        /// and `payload` (field 2, bytes).
        pub fn data_packet(portnum: u16, payload: &[u8]) -> Vec<u8> {
            let mut out = vec![0x08];
            let mut v = u64::from(portnum);
            loop {
                let b = u8::try_from(v & 0x7f).unwrap();
                v >>= 7;
                out.push(b | if v != 0 { 0x80 } else { 0 });
                if v == 0 {
                    break;
                }
            }
            out.push(0x12);
            let mut l = payload.len();
            loop {
                let b = u8::try_from(l & 0x7f).unwrap();
                l >>= 7;
                out.push(b | if l != 0 { 0x80 } else { 0 });
                if l == 0 {
                    break;
                }
            }
            out.extend_from_slice(payload);
            out
        }

        /// Minimal `mesh.proto.Data` decoder for decryption validation:
        /// reads top-level varint/bytes fields; returns `Some((portnum,
        /// payload))` when field 1 (portnum) parses, `None` when the buffer
        /// is not a plausible Data message (wrong key check).
        pub fn data_decode(buf: &[u8]) -> Option<(u32, Vec<u8>)> {
            let mut portnum = None;
            let mut payload = Vec::new();
            let mut i = 0;
            while i < buf.len() {
                let tag = buf[i];
                i += 1;
                let field = tag >> 3;
                match tag & 7 {
                    0 => {
                        let (v, n) = varint(&buf[i..])?;
                        i += n;
                        if field == 1 {
                            portnum = Some(v as u32);
                        }
                    }
                    2 => {
                        let (l, n) = varint(&buf[i..])?;
                        let l = l as usize;
                        i += n;
                        let end = i.checked_add(l)?;
                        if end > buf.len() {
                            return None;
                        }
                        if field == 2 {
                            payload = buf[i..end].to_vec();
                        }
                        i = end;
                    }
                    5 => i += 4,
                    1 => i += 8,
                    _ => return None,
                }
            }
            portnum.map(|p| (p, payload))
        }

        fn varint(mut b: &[u8]) -> Option<(u64, usize)> {
            let mut v: u64 = 0;
            for (k, &byte) in b.iter().enumerate().take(10) {
                b = &b[1..];
                v |= u64::from(byte & 0x7f) << (7 * k);
                if byte & 0x80 == 0 {
                    return Some((v, k + 1));
                }
                let _ = b;
            }
            None
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test]
            fn hash_is_xor_of_name_and_psk() {
                assert_eq!(
                    channel_hash(b"dmb", &[0x01, 0x02, 0x03]),
                    b'd' ^ b'm' ^ b'b' ^ 1 ^ 2 ^ 3
                );
            }

            #[test]
            fn ctr_roundtrip_both_key_sizes() {
                for k in [vec![0x2Au8; 16], vec![0x2Au8; 32]] {
                    let plain = b"rustrepeater bench tx".to_vec();
                    let ct = encrypt_channel(&k, 0xDEAD, 0xBEEF, &plain);
                    assert_ne!(ct, plain);
                    let back = encrypt_channel(&k, 0xDEAD, 0xBEEF, &ct);
                    assert_eq!(back, plain);
                }
            }

            /// Byte-exact vectors produced by Node.js `createCipheriv` with
            /// the same IV layout (gateway-side cross-validation).
            #[test]
            fn matches_node_aes_ctr_vectors() {
                let key = b"0123456789abcdef0123456789abcdef";
                let plain = data_packet(1, b"cross vector test 12345678901234567890");
                let ct = encrypt_channel(key, 0x1122_3344, 0xAABB_CCDD, &plain);
                assert_eq!(
                    hex(&ct),
                    "fc14019a6d52b2da1f16d2de51e4794f5f85a5450681133f0402e157dd361fab638a6c013accd6a18699"
                );
                let ct128 = encrypt_channel(b"0123456789abcdef", 0x1122_3344, 0xAABB_CCDD, &plain);
                assert_eq!(
                    hex(&ct128),
                    "bca394e688e978af117acc18bcb222dd51ba4f98c598d4b2659d284c0b6e6ae98e7cf035071aba4862a0"
                );
            }

            fn hex(b: &[u8]) -> String {
                b.iter().map(|x| format!("{x:02x}")).collect()
            }

            #[test]
            fn data_decode_roundtrip_and_rejects_garbage() {
                let enc = data_packet(1, b"hello");
                assert_eq!(data_decode(&enc), Some((1, b"hello".to_vec())));
                assert_eq!(data_decode(&[0xFF, 0xFF, 0xFF]), None);
            }

            #[test]
            fn data_packet_wire_format() {
                assert_eq!(
                    data_packet(1, b"hi"),
                    vec![0x08, 0x01, 0x12, 0x02, b'h', b'i']
                );
            }
        }
    }
}
