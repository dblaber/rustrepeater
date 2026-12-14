//! Meshtastic 2.x air frames: header codec, rebroadcast verdicts, channel
//! crypto, the MQTT `ServiceEnvelope`, and the signed identity. Crypto is
//! cross-validated byte-exact against firmware/Node.js vectors — extend, don't
//! re-audit (AGENTS.md §Verified facts 12).

pub use meshtastic::{
    crypto, is_originator_retransmit, rebroadcast_verdict, relay_requested_elsewhere, RadioHeader,
    Verdict, BROADCAST, HEADER_LEN,
};

pub mod envelope;
pub mod identity;
pub mod nodeinfo;
pub mod ports;
pub mod position;
pub mod presets;
pub mod role;

pub use presets::Preset;
pub use role::{
    clamp_delay_ms, cw_size_for_snr, redraw_delay_ms, slot_time_ms, snr_db, tx_delay_ms,
    worst_delay_ms, Role, CW_MAX, CW_MIN, SNR_MAX_DB, SNR_MIN_DB,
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
/// 12     flags: bits 2:0 hop_limit, bit 3 want_ack, bit 4 via_mqtt,
///        bits 7:5 hop_start (fw:src/mesh/RadioInterface.h:26-30)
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
        pub want_ack: bool,
        pub via_mqtt: bool,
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
                want_ack: f[12] & 0x08 != 0,
                via_mqtt: f[12] & 0x10 != 0,
                next_hop: f[14],
                relay_node: f[15],
            })
        }

        pub fn encode(&self) -> [u8; HEADER_LEN] {
            let mut o = [0u8; HEADER_LEN];
            o[0..4].copy_from_slice(&self.to.to_le_bytes());
            o[4..8].copy_from_slice(&self.from.to_le_bytes());
            o[8..12].copy_from_slice(&self.id.to_le_bytes());
            o[12] = (self.hop_limit & 0x07)
                | (u8::from(self.want_ack) << 3)
                | (u8::from(self.via_mqtt) << 4)
                | ((self.hop_start & 0x07) << 5);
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
        /// Originator of this packet, or addressed to us, or hop_limit
        /// exhausted, or a directed request naming another next hop: stay silent.
        Skip,
    }

    /// `NODENUM_BROADCAST_NO_LORA`: local-delivery-only. Firmware leaves
    /// `perhapsRebroadcast` before any relay rule for this destination
    /// (`fw:src/mesh/NextHopRouter.cpp:261-262`), so it never goes back on air.
    pub const BROADCAST_NO_LORA: u32 = 1;

    pub fn rebroadcast_verdict(h: &RadioHeader, self_id: Option<u32>) -> Verdict {
        // Firmware drops senderless frames at the RX edge: "altered packet
        // with from == 0 can do Remote Node Administration without permission"
        // (fw:src/mesh/RadioLibInterface.cpp:988-991), and likewise refuses
        // from == NODENUM_BROADCAST (fw:src/mesh/Router.cpp:1744-1748). Both
        // precede every other rule here.
        if h.from == 0 || h.from == BROADCAST {
            return Verdict::Skip;
        }
        // Firmware ignores id-0 packets entirely (NextHopRouter::perhapsRebroadcast).
        // `to == 1` needs naming here because it is no longer caught by the
        // broadcast test: with unicasts relayed, that local-only destination
        // would otherwise reach the air.
        if h.id == 0 || h.hop_limit == 0 || h.to == BROADCAST_NO_LORA {
            return Verdict::Skip;
        }
        // `!isToUs(p) && !isFromUs(p)` (`fw:src/mesh/NextHopRouter.cpp:266`) —
        // and note what that condition does **not** contain: a broadcast test.
        // A repeater relays a unicast, and that is the only way a traceroute
        // travels at all: `TraceRouteModule::launch` sends the request to
        // `p->to = node` and `setReplyTo` sends the answer to
        // `p->to = getFrom(&to)`, so **both legs are unicast**
        // (`fw:src/modules/TraceRouteModule.cpp:735`, `fw:src/mesh/MeshModule.cpp:268`).
        // Requiring `is_broadcast()` here — which this function did until
        // 2026-12-09 — declines every private message and every traceroute on
        // the net. The capture that found it (meshmonitor 4472551-4472553, 2026-12-09
        // 00:53:39Z) is a RR→🦊 trace whose request was re-sent by two other
        // repeaters (route `[dmbs]` then `[dmbs, csbot]`, one packet id) before
        // the target answered, so a relay that skips unicasts cannot carry a
        // trace in either direction.
        if Some(h.to) == self_id || Some(h.from) == self_id {
            Verdict::Skip
        } else {
            Verdict::Relay
        }
    }

    /// A directed relay request for a next hop that is not us: firmware
    /// relays only when `p->next_hop == NO_NEXT_HOP_PREFERENCE ||
    /// p->next_hop == lastByte(ourNodeNum)` (fw:src/mesh/NextHopRouter.cpp:273);
    /// a non-zero next_hop matching neither is somebody else's unicast
    /// relay request, and every real node suppresses it.
    ///
    /// The byte is only consulted when it means something. Firmware nulls both
    /// `next_hop` and `relay_node` at the RX edge when `hop_start == 0` — "If
    /// hop_start is not set, next_hop and relay_node are invalid (firmware
    /// <2.3)" (fw:src/mesh/RadioLibInterface.cpp:1013-1015) — so by the time
    /// `perhapsRebroadcast` reads `p->next_hop` it is `NO_NEXT_HOP_PREFERENCE`
    /// for a pre-2.3 frame, and such a frame is relayed. Reading a legacy
    /// frame's raw byte instead would have us decline a relay every real node
    /// performs, on traffic whose sender never meant the byte as anything.
    pub fn relay_requested_elsewhere(h: &RadioHeader, our_last_byte: u8) -> bool {
        h.hop_start != 0 && h.next_hop != 0 && h.next_hop != our_last_byte
    }

    /// Originator retransmit: `hop_start > 0 && hop_start == hop_limit` marks
    /// a reliable tx whose ACK was lost, which firmware re-processes and
    /// re-relays instead of treating as a dupe (fw:src/mesh/FloodingRouter.cpp:44-58).
    pub fn is_originator_retransmit(h: &RadioHeader) -> bool {
        h.hop_start > 0 && h.hop_start == h.hop_limit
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
                want_ack: false,
                via_mqtt: false,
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
            // A unicast is relayed: firmware's rule is `!isToUs(p) &&
            // !isFromUs(p)` with **no** broadcast test
            // (`fw:src/mesh/NextHopRouter.cpp:266`), and a traceroute is unicast
            // on both legs (`TraceRouteModule.cpp:735`, `MeshModule.cpp:268`).
            // `to` only stops us when it is *us*.
            let mut u = sample();
            u.to = 0x42;
            assert_eq!(rebroadcast_verdict(&u, None), Verdict::Relay);
            assert_eq!(rebroadcast_verdict(&u, Some(0x42)), Verdict::Skip);
            // Firmware ignores id-0 packets (NextHopRouter::perhapsRebroadcast).
            let mut zero = sample();
            zero.id = 0;
            assert_eq!(rebroadcast_verdict(&zero, None), Verdict::Skip);
            // `NODENUM_BROADCAST_NO_LORA` is local-delivery-only and returns
            // from `perhapsRebroadcast` early (`NextHopRouter.cpp:261-262`).
            // Harmless while a unicast was skipped outright; the one id that a
            // relayed-unicast rule would otherwise put back on the air.
            let mut nolo = sample();
            nolo.to = BROADCAST_NO_LORA;
            assert_eq!(rebroadcast_verdict(&nolo, None), Verdict::Skip);
        }

        #[test]
        fn verdicts_skip_senderless_frames() {
            // Firmware drops senderless frames before any relay rule:
            // from == 0 (fw:src/mesh/RadioLibInterface.cpp:988-991) and
            // from == NODENUM_BROADCAST (fw:src/mesh/Router.cpp:1744-1748).
            let mut zero = sample();
            zero.from = 0;
            assert_eq!(rebroadcast_verdict(&zero, None), Verdict::Skip);
            let mut bcast = sample();
            bcast.from = BROADCAST;
            assert_eq!(rebroadcast_verdict(&bcast, None), Verdict::Skip);
            // Even with self_id set to the broadcast address the broadcast
            // sender is still skipped, not relayed.
            assert_eq!(rebroadcast_verdict(&bcast, Some(BROADCAST)), Verdict::Skip);
        }

        #[test]
        fn flag_bits_round_trip() {
            // All four want_ack x via_mqtt combinations, with hop bits riding
            // in the same byte: decode -> encode must be byte-identical.
            for want_ack in [false, true] {
                for via_mqtt in [false, true] {
                    for (hop_limit, hop_start) in [(3, 3), (0, 0), (5, 7)] {
                        let flags = hop_limit
                            | (u8::from(want_ack) << 3)
                            | (u8::from(via_mqtt) << 4)
                            | (hop_start << 5);
                        let mut f = [0u8; 16];
                        f[0..4].copy_from_slice(&BROADCAST.to_le_bytes());
                        f[4..8].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
                        f[8..12].copy_from_slice(&0x1234_5678u32.to_le_bytes());
                        f[12] = flags;
                        f[13] = 0x52;
                        f[14] = 0x11;
                        f[15] = 0xAB;
                        let h = RadioHeader::decode(&f).unwrap();
                        assert_eq!(h.want_ack, want_ack);
                        assert_eq!(h.via_mqtt, via_mqtt);
                        assert_eq!((h.hop_limit, h.hop_start), (hop_limit, hop_start));
                        assert_eq!(h.encode(), f);
                    }
                }
            }
            // Firmware mask values, pinned (fw:src/mesh/RadioInterface.h:27-28).
            let mut f = [0u8; 16];
            f[12] = 0x18; // want_ack | via_mqtt, no hops
            let h = RadioHeader::decode(&f).unwrap();
            assert!(h.want_ack && h.via_mqtt);
        }

        #[test]
        fn relay_requested_elsewhere_truth_table() {
            let h = sample();
            // Unset next_hop (0): never a directed request, whatever our byte.
            assert!(!relay_requested_elsewhere(&h, 0xAB));
            assert!(!relay_requested_elsewhere(&h, 0x00));
            // Directed at us: relay it.
            let mut ours = sample();
            ours.next_hop = 0xAB;
            assert!(!relay_requested_elsewhere(&ours, 0xAB));
            // Directed at another node: decline, even when our byte is 0.
            let mut theirs = sample();
            theirs.next_hop = 0x11;
            assert!(relay_requested_elsewhere(&theirs, 0xAB));
            assert!(relay_requested_elsewhere(&theirs, 0x00));
            // A pre-2.3 frame (`hop_start == 0`) has no meaningful next_hop:
            // firmware nulls the field at the RX edge
            // (`fw:src/mesh/RadioLibInterface.cpp:1013-1015`) and relays the
            // packet. Declining on its raw byte is how a legacy originator's
            // traffic dies at our doorstep while every real node forwards it.
            let mut legacy = sample();
            legacy.hop_start = 0;
            legacy.next_hop = 0x11;
            assert!(
                !relay_requested_elsewhere(&legacy, 0xAB),
                "an invalid byte is not a request"
            );
            // hop_start set again, and the same byte is a request once more.
            legacy.hop_start = 3;
            assert!(relay_requested_elsewhere(&legacy, 0xAB));
        }

        #[test]
        fn originator_retransmit_boundaries() {
            // hop_start > 0 && hop_start == hop_limit: a reliable tx retransmit.
            let mut h = sample(); // 3 == 3, > 0
            assert!(is_originator_retransmit(&h));
            h.hop_start = 7;
            h.hop_limit = 7;
            assert!(is_originator_retransmit(&h));
            // Legacy hop_start == 0: not a retransmit, even when equal.
            h.hop_start = 0;
            h.hop_limit = 0;
            assert!(!is_originator_retransmit(&h));
            // Unequal bytes: not a retransmit.
            h.hop_start = 3;
            h.hop_limit = 5;
            assert!(!is_originator_retransmit(&h));
            h.hop_start = 5;
            h.hop_limit = 3;
            assert!(!is_originator_retransmit(&h));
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

        /// The published default PSK: the base of firmware's short-PSK family
        /// (`references/firmware/src/mesh/Channels.h:170`). A client that shows
        /// "PSK #n" — base64 `AQ==` for #1, `Ag==` for #2 — means this key with
        /// its last byte bumped by `n-1` (`Channels::getKey`, Channels.cpp:275-290).
        ///
        /// This is not a secret: it ships in every firmware binary. It is why a
        /// repeater can read the public air without being told a key.
        pub const DEFAULTPSK: [u8; 16] = [
            0xd4, 0xf1, 0xbb, 0x3a, 0x20, 0x29, 0x07, 0x59, 0xf0, 0xbc, 0xff, 0xab, 0xcf, 0x4e,
            0x69, 0x01,
        ];

        /// The index whose expansion is `DEFAULTPSK` unchanged
        /// (`Channels::initDefaultChannel`, Channels.cpp:174).
        pub const DEFAULT_PSK_INDEX: u8 = 1;

        /// The name firmware gives the *published public* channel: `LongFast`.
        /// A channel is a name plus a key, and this name with firmware's PSK #1
        /// stamps `0x08` — the hash this bench hears on the public air.
        pub const DEFAULT_PUBLIC_CHANNEL_NAME: &str = "LongFast";

        /// The name firmware gives the default channel: empty
        /// (`Channels.cpp:177`). The name is an *input to the hash*, so a node
        /// that names its channel and leaves the default key in place stamps a
        /// different hash byte — the key is known, the name is not on the wire.
        pub const DEFAULT_CHANNEL_NAME: &str = "";

        /// The AES-128 key a client means when it shows PSK index `n`.
        /// `None` for #0, which firmware reads as "no encryption" (Channels.cpp:279).
        pub fn default_psk(index: u8) -> Option<[u8; 16]> {
            if index == 0 {
                return None;
            }
            let mut key = DEFAULTPSK;
            let last = key.len() - 1;
            key[last] = key[last].wrapping_add(index - 1);
            Some(key)
        }

        /// The hash a node stamps when its channel is *unnamed* and still on
        /// the default key — `0x02`, not a guess: [`channel_hash`] over
        /// [`DEFAULT_CHANNEL_NAME`] and PSK #1.
        pub fn default_channel_hash() -> u8 {
            channel_hash(DEFAULT_CHANNEL_NAME.as_bytes(), &DEFAULTPSK)
        }

        /// The hash of firmware's *named* public channel: [`DEFAULT_PUBLIC_CHANNEL_NAME`]
        /// with PSK #1 — `0x08`. This is the air this bench hears and the row a
        /// caller means by "the public channel"; it is a different byte from
        /// [`default_channel_hash`] because the name is an input to the hash.
        pub fn default_public_channel_hash() -> u8 {
            channel_hash(DEFAULT_PUBLIC_CHANNEL_NAME.as_bytes(), &DEFAULTPSK)
        }

        /// Turn whatever a client showed the operator into the key firmware
        /// would actually use, following `Channels::getKey` (Channels.cpp:270-300):
        ///
        /// - 1 byte = a short PSK index, expanded from [`DEFAULTPSK`];
        /// - 16 or 32 bytes = the key itself;
        /// - 2..15 and 17..31 bytes = zero-padded to 16 or 32, the way firmware
        ///   does, with the sentence the caller should print. A user who typed
        ///   half a key is talking to peers who pad the same way, so padding is
        ///   what makes the link work — silently *not* padding is what would
        ///   make us deaf.
        ///
        /// Refuses #0/empty (firmware logs "User disabled encryption" and sends
        /// plaintext; we do not decode those) and anything longer than 32 bytes.
        pub fn expand_psk(raw: &[u8]) -> Result<(Vec<u8>, Option<&'static str>), String> {
            match raw.len() {
                0 => Err("psk is empty: index #0 disables encryption, and a plaintext channel \
                         is not something this daemon decodes"
                    .to_string()),
                1 => match default_psk(raw[0]) {
                    Some(k) => Ok((
                        k.to_vec(),
                        Some("short psk: expanded from firmware's published default key"),
                    )),
                    None => Err("psk #0 disables encryption; a plaintext channel is not supported"
                        .to_string()),
                },
                16 | 32 => Ok((raw.to_vec(), None)),
                n if n < 16 => Ok((
                    {
                        let mut k = vec![0u8; 16];
                        k[..n].copy_from_slice(raw);
                        k
                    },
                    Some("psk is shorter than 16 bytes: padded with zeros to AES-128, as firmware does"),
                )),
                n if n < 32 => Ok((
                    {
                        let mut k = vec![0u8; 32];
                        k[..n].copy_from_slice(raw);
                        k
                    },
                    Some("psk is shorter than 32 bytes: padded with zeros to AES-256, as firmware does"),
                )),
                n => Err(format!("psk must be 1, 16 or 32 bytes, not {n}")),
            }
        }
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

        // ---- AEAD (`use_aead`) channels --------------------------------
        //
        // An AEAD channel is the *same* channel-hash rule with one extra step
        // (`fw:src/mesh/Channels.cpp:44-62`): `h ^= 0xAE`, so a `use_aead`
        // channel and a CTR channel over one PSK are told apart in routing. The
        // body swaps AES-CTR for AES-CCM: a 12-byte tag, the nonce from the
        // packet id and sender, and 8 bytes of AAD holding **both** addresses
        // (`CryptoEngine.h:152-155`, `CryptoEngine.cpp:577-620,685-694`).

        /// Firmware's differentiation byte in an AEAD channel's hash
        /// (`Channels.cpp:57`), the one thing about AEAD that also moves the
        /// header.
        pub const AEAD_XOR: u8 = 0xAE;
        /// `AEAD_TAG_SIZE` (`CryptoEngine.h:152`).
        pub const AEAD_TAG_SIZE: usize = 12;
        /// `AEAD_AAD_SIZE`: `[fromNode u32][toNode u32]`, native order
        /// (`CryptoEngine.h:155`, `CryptoEngine.cpp:577-586`).
        pub const AEAD_AAD_SIZE: usize = 8;

        /// `Ccm<Aes128, U12, U11>`: AES-128-CCM with a 12-byte tag and the
        /// 11-byte nonce firmware's 12-byte buffer shortens to. The tag size is
        /// firmware's; the nonce size is the largest an 8-byte packet id and a
        /// 4-byte sender fit (`initNonce`).
        type Aead128 = aes::Aes128;
        type Ccm128 = ccm::Ccm<Aead128, ccm::consts::U12, ccm::consts::U11>;

        /// An AEAD channel's hash: CTR's rule plus `^ 0xAE`.
        pub fn channel_hash_aead(name: &[u8], psk: &[u8]) -> u8 {
            channel_hash(name, psk) ^ AEAD_XOR
        }

        /// `initNonce` (`CryptoEngine.cpp:685-694`): the packet id (8 bytes LE)
        /// then the sender (4 LE) — the first 12 bytes of a 16-byte buffer, which
        /// is why an 11-byte nonce is the widest this message can carry.
        fn aead_nonce(from: u32, id: u64) -> [u8; 11] {
            let mut n = [0u8; 11];
            n[0..8].copy_from_slice(&id.to_le_bytes());
            n[8..11].copy_from_slice(&from.to_le_bytes()[..3]);
            n
        }

        /// `initAad` (`CryptoEngine.cpp:577-586`): both node numbers in the
        /// clear, so a frame re-addressed in flight fails its tag rather than
        /// opening.
        fn aead_aad(from: u32, to: u32) -> [u8; AEAD_AAD_SIZE] {
            let mut a = [0u8; AEAD_AAD_SIZE];
            a[0..4].copy_from_slice(&from.to_le_bytes());
            a[4..8].copy_from_slice(&to.to_le_bytes());
            a
        }

        fn aead_cipher(key: &[u8]) -> Option<Ccm128> {
            use ccm::aead::KeyInit;
            let k: &[u8; 16] = key.try_into().ok()?;
            Some(Ccm128::new(k.into()))
        }

        /// AES-CCM encrypt the way `CryptoEngine::encryptPacketCCM` does: the
        /// result is `ciphertext ‖ tag`, tag last (`CryptoEngine.cpp:588-608`).
        ///
        /// `None` for a PSK that is not 16 or 32 bytes — a channel key is exactly
        /// one of those lengths, and an AEAD path that guessed would produce a
        /// tag no peer verifies.
        pub fn encrypt_channel_aead(
            key: &[u8],
            from: u32,
            to: u32,
            id: u64,
            data: &[u8],
        ) -> Option<Vec<u8>> {
            use ccm::aead::AeadInPlace;
            let cipher = aead_cipher(key)?;
            let nonce = aead_nonce(from, id);
            let mut buf = data.to_vec();
            let tag = cipher
                .encrypt_in_place_detached(&nonce.into(), &aead_aad(from, to), &mut buf)
                .ok()?;
            buf.extend_from_slice(&tag);
            Some(buf)
        }

        /// The inverse: `ciphertext ‖ tag` → plaintext, or `None` on a tag
        /// mismatch. A wrong tag is the whole point — it is what says the frame
        /// was not addressed to us and not encrypted with this key.
        pub fn decrypt_channel_aead(
            key: &[u8],
            from: u32,
            to: u32,
            id: u64,
            body: &[u8],
        ) -> Option<Vec<u8>> {
            use ccm::aead::AeadInPlace;
            if body.len() <= AEAD_TAG_SIZE {
                return None;
            }
            let cipher = aead_cipher(key)?;
            let nonce = aead_nonce(from, id);
            let (ct, tag) = body.split_at(body.len() - AEAD_TAG_SIZE);
            let mut buf = ct.to_vec();
            cipher
                .decrypt_in_place_detached(&nonce.into(), &aead_aad(from, to), &mut buf, tag.into())
                .ok()?;
            Some(buf)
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

        /// A `Data` message that **answers** one: `portnum`, `payload`,
        /// `request_id` (field 6, `FIXED32` — `mesh.pb.h:2627`) and an explicit
        /// `bitfield`, and nothing else.
        ///
        /// This is the envelope `allocDataProtobuf` + `setReplyTo` put on the
        /// wire: `fw:src/mesh/ProtobufModule.h:43-55` builds a *fresh* packet
        /// from `allocForSending` (packet-pool zeroed, `fw:src/mesh/Router.cpp:372-386`),
        /// and `fw:src/mesh/MeshModule.cpp:264-278` then sets `to`, `channel`,
        /// `hop_limit`, `want_ack` and `decoded.request_id`. It is deliberately
        /// **not** a copy of the request's fields, and that difference is what
        /// the 2026-12-09 capture made visible: an answer that inherits the
        /// request's `want_response` and `dest` and omits `request_id` is
        /// wire-indistinguishable from a *new* request, so the node that was
        /// asked answers the answer. The reference reply in that capture
        /// (meshmonitor 4472553, from a real node) reads
        /// `request_id: 4219615896, bitfield: 1` and sets neither
        /// `want_response` nor `dest`.
        ///
        /// `bitfield` is written explicitly, because `has_bitfield` is set for
        /// every packet firmware originates (`fw:src/mesh/Router.cpp:1236-1239`):
        /// bit 0 `ok_to_mqtt` as the caller decides, bit 1 mirroring
        /// `want_response` — which for an answer is clear, so an answer reads
        /// `bitfield: 1` where ok_to_mqtt is on and `0` where it is not.
        /// `dest`/`source` stay absent, as firmware leaves them for a
        /// self-originated packet.
        pub fn data_reply(
            portnum: u32,
            payload: &[u8],
            request_id: u32,
            ok_to_mqtt: bool,
        ) -> Vec<u8> {
            let mut out = data_packet(portnum as u16, payload);
            // Field 6, wire type 5 (fixed32): tag 0x35.
            out.push(0x35);
            out.extend_from_slice(&request_id.to_le_bytes());
            // Field 9, wire type 0 (varint), present even when zero: tag 0x48.
            out.push(0x48);
            let mut v = u64::from(u32::from(ok_to_mqtt));
            loop {
                let b = u8::try_from(v & 0x7f).unwrap();
                v >>= 7;
                out.push(b | if v != 0 { 0x80 } else { 0 });
                if v == 0 {
                    break;
                }
            }
            out
        }

        /// Minimal `mesh.proto.Data` decoder for decryption validation:
        /// reads top-level varint/bytes fields; returns `Some((portnum,
        /// payload))` when field 1 (portnum) parses to a **non-zero** value,
        /// `None` when the buffer is not a plausible Data message (wrong key
        /// check).
        ///
        /// The zero is part of the key check, not a nicety (gap 16). proto3
        /// does not serialise a default-valued scalar, so a real frame never
        /// carries `portnum = 0` on the wire — `UNKNOWN_APP` is 0 precisely so
        /// it is the *absent* case (`fw:src/mesh/generated/meshtastic/portnums.pb.h:30`,
        /// "This must be 0, because it is documented in IMeshService.aidl to be
        /// so"). A buffer that decodes to `0x08 0x00` is therefore garbage that
        /// happened to look like a tag, and calling it a successful open would
        /// report a frame this key did not open as decoded text.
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
            // Gap 16: `Some((0, _))` is not an open. See the doc above.
            portnum.filter(|p| *p != 0).map(|p| (p, payload))
        }

        /// Replace an opened `Data` message's `payload` (field 2) with
        /// `new_payload`, leaving **every other field's bytes untouched**.
        ///
        /// This exists for the traceroute relay (audit gap 27): a repeater
        /// rewrites only the `RouteDiscovery` inside `payload`, and firmware
        /// then re-encodes the whole `Data` with nanopb, whose field order is
        /// declaration order (`mesh.pb.h:2621-2631`). A relay that rebuilt the
        /// message from its own idea of the fields would drop `bitfield`,
        /// `dest`/`source`, or anything a newer firmware adds — and the frame
        /// would still decrypt fine, so nothing downstream would notice except
        /// the node that needed that field. Copying the bytes and swapping one
        /// length-delimited field is what keeps the rest of the message exactly
        /// as its origin wrote it.
        ///
        /// If `payload` is absent it is inserted before the first field whose
        /// number is greater than 2, which is where nanopb would have written
        /// it. Returns `None` for a buffer that is not a `Data` message — the
        /// same verdict [`data_decode`] gives, and for the same reason: garbage
        /// must not become a retransmit.
        pub fn data_with_payload(buf: &[u8], new_payload: &[u8]) -> Option<Vec<u8>> {
            let mut out = Vec::with_capacity(buf.len() + new_payload.len());
            let mut i = 0;
            let mut placed = false;
            let emit_payload = |out: &mut Vec<u8>| {
                out.push(0x12);
                let mut l = new_payload.len();
                loop {
                    let b = u8::try_from(l & 0x7f).unwrap();
                    l >>= 7;
                    out.push(b | if l != 0 { 0x80 } else { 0 });
                    if l == 0 {
                        break;
                    }
                }
                out.extend_from_slice(new_payload);
            };
            while i < buf.len() {
                let tag = buf[i];
                let field = tag >> 3;
                if !placed && field > 2 {
                    // nanopb's order, so an inserted payload sits where a
                    // firmware encoder would have put it.
                    emit_payload(&mut out);
                    placed = true;
                }
                let start = i;
                i += 1;
                let value_end = match tag & 7 {
                    0 => {
                        let (v, n) = varint(&buf[i..])?;
                        let _ = v;
                        i + n
                    }
                    1 => i + 8,
                    2 => {
                        let (l, n) = varint(&buf[i..])?;
                        let l = usize::try_from(l).ok()?;
                        i += n;
                        i.checked_add(l)?
                    }
                    5 => i + 4,
                    _ => return None,
                };
                let end = value_end;
                if end > buf.len() {
                    return None;
                }
                if field == 2 && tag & 7 == 2 {
                    if placed {
                        // Two payloads in one message: nanopb's decoder takes
                        // the last for a singular field, and rewriting the first
                        // would leave the second to win on the far side — so
                        // this is not a message we can safely rewrite.
                        return None;
                    }
                    emit_payload(&mut out);
                    placed = true;
                } else {
                    out.extend_from_slice(&buf[start..end]);
                }
                i = end;
            }
            if !placed {
                emit_payload(&mut out);
            }
            Some(out)
        }

        /// What a `Data` message says about **answering**: the request's own
        /// fields. [`data_decode`] returns only `(portnum, payload)` because
        /// that is all a decryption check needs, and nothing else survives that
        /// tuple — which is why audit gaps 24/26 read *"the daemon has no TX
        /// path for a frame it did not schedule"*: the request's
        /// `want_response` and `request_id` never reached a decision.
        ///
        /// Field numbers and wire types are `meshtastic_Data_FIELDLIST`
        /// (`fw:src/mesh/generated/meshtastic/mesh.pb.h:2621-2631`): `portnum`
        /// 1 varint, `payload` 2 bytes, `want_response` 3 bool, `dest` 4,
        /// `source` 5, `request_id` 6, `reply_id` 7 fixed32, `bitfield` 9
        /// varint (`OPTIONAL`, so absent unless set).
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
        pub struct DataBits {
            /// `portnum` as sent. **0 means absent**, which is the same fact
            /// gap 16 is about — proto3 omits a default scalar, so a real frame
            /// never spells `portnum = 0`.
            pub portnum: u32,
            /// Field 3. Absent is `false`: proto3 does not serialise a default.
            pub want_response: bool,
            /// Field 4, the in-message destination. A broadcast is
            /// `0xFFFFFFFF`; note this is *not* the LoRa header's `to`, which
            /// the header codec already decoded.
            pub dest: Option<u32>,
            /// Field 5, the in-message sender. `setReplyTo` builds `to` from
            /// the *header's* `from`, not this
            /// (`fw:src/mesh/MeshModule.cpp:264-283`), so a caller must not
            /// confuse the two.
            pub source: Option<u32>,
            /// Field 6. The id this message asks to be answered — and, in a
            /// reply, the id of the request being answered. `setReplyTo` sets
            /// it on every reply (`MeshModule.cpp:277`).
            pub request_id: Option<u32>,
            /// Field 7.
            pub reply_id: Option<u32>,
            /// Field 9: bit 0 `ok_to_mqtt`, bit 1 mirrors `want_response`, bit
            /// 2 `is_automation` (`mesh.pb.h:1134-1138`). Self-reported, so
            /// advisory — which is firmware's own word for it.
            pub bitfield: Option<u8>,
        }

        /// Read [`DataBits`] out of an opened `Data` message. `None` means the
        /// buffer is not a `Data` message at all — an unterminated tag, a
        /// truncated length, a field running past the buffer — the same "this
        /// key did not open it" verdict [`data_decode`] gives.
        ///
        /// Two asymmetries with [`data_decode`], both deliberate:
        ///
        /// - **`portnum` is not required here.** A `want_response` frame whose
        ///   port we cannot name is still a request somebody made, and "no
        ///   module wants to answer" is firmware's own answer to that — one NAK
        ///   code for every failure, so a remote cannot probe which PSKs are
        ///   good (`fw:src/mesh/MeshModule.cpp:224-236`). A caller needing a
        ///   *decode* uses [`data_decode`]; one needing the *request* uses this.
        /// - **The fixed32 fields are read only from wire type 5.** A varint
        ///   with one of those field numbers is a different (wrong) encoding,
        ///   and it is exactly what a wrong key's keystream produces by
        ///   accident; trusting it would invent a `request_id`.
        pub fn data_request(buf: &[u8]) -> Option<DataBits> {
            let mut out = DataBits::default();
            let mut i = 0;
            while i < buf.len() {
                let tag = buf[i];
                i += 1;
                let field = tag >> 3;
                match tag & 7 {
                    0 => {
                        let (v, n) = varint(&buf[i..])?;
                        i += n;
                        match field {
                            1 => out.portnum = u32::try_from(v).ok()?,
                            3 => out.want_response = v != 0,
                            9 => out.bitfield = Some(u8::try_from(v).ok()?),
                            // A 64-bit value in a u32 field is a garbage
                            // message, not a wide value: refuse rather than
                            // truncate into a decision. (The value itself is
                            // dropped here — these fields are read from wire
                            // type 5 below, never from a varint.)
                            4..=7 if v > u64::from(u32::MAX) => return None,
                            4..=7 => {}
                            _ => {}
                        }
                    }
                    1 => {
                        if i + 8 > buf.len() {
                            return None;
                        }
                        i += 8;
                    }
                    2 => {
                        let (l, n) = varint(&buf[i..])?;
                        let l = usize::try_from(l).ok()?;
                        i += n;
                        let end = i.checked_add(l)?;
                        if end > buf.len() {
                            return None;
                        }
                        i = end;
                    }
                    5 => {
                        if i + 4 > buf.len() {
                            return None;
                        }
                        let v = u32::from_le_bytes(buf[i..i + 4].try_into().unwrap());
                        i += 4;
                        match field {
                            4 => out.dest = Some(v),
                            5 => out.source = Some(v),
                            6 => out.request_id = Some(v),
                            7 => out.reply_id = Some(v),
                            _ => {}
                        }
                    }
                    _ => return None,
                }
            }
            Some(out)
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

            /// The published default key, pinned to the bytes in
            /// `Channels.cpp:170` (`defaultpsk[]`) rather than to our own output,
            /// and the short-index expansion pinned to `getKey`'s one line:
            /// `*last = *last + pskIndex - 1`.
            ///
            /// These are the vectors that make "channel 0x08 is PSK #1" a fact
            /// instead of a guess: they were checked against live air (five
            /// frames on hash 0x08, all five decrypt with #1 and with nothing
            /// else), and a regression here makes every default-key channel go
            /// deaf in silence.
            #[test]
            fn the_published_default_key_and_its_short_indexes() {
                assert_eq!(
                    DEFAULTPSK,
                    [
                        0xd4, 0xf1, 0xbb, 0x3a, 0x20, 0x29, 0x07, 0x59, 0xf0, 0xbc, 0xff, 0xab,
                        0xcf, 0x4e, 0x69, 0x01
                    ]
                );
                // #1 is the key unchanged; #11 bumps only the last byte by 10.
                assert_eq!(default_psk(1), Some(DEFAULTPSK));
                let eleven = default_psk(11).expect("#11 is a key");
                assert_eq!(&eleven[..15], &DEFAULTPSK[..15]);
                assert_eq!(eleven[15], DEFAULTPSK[15] + 10);
                // #0 means "no encryption" (firmware: `k.length = 0`), which is
                // not a key we can be handed.
                assert_eq!(default_psk(0), None);
                // Unnamed + #1 is firmware's own default; "LongFast" + #1 is the
                // channel the local air actually runs, and the name's xor is
                // what separates them (0x0A here).
                assert_eq!(default_channel_hash(), 0x02);
                assert_eq!(
                    channel_hash(b"LongFast", &DEFAULTPSK),
                    0x08,
                    "the public channel this bench hears is psk #1"
                );
            }

            /// The public channel is a *named* default-key channel: `LongFast`
            /// with PSK #1. Its hash is `0x08`, the byte the air carries, and
            /// it is deliberately not [`default_channel_hash`]'s `0x02` — the
            /// name is an input to the hash even though it never travels.
            #[test]
            fn the_public_channel_is_longfast_with_psk_1() {
                assert_eq!(DEFAULT_PUBLIC_CHANNEL_NAME, "LongFast");
                assert_eq!(default_public_channel_hash(), 0x08);
                assert_eq!(
                    default_public_channel_hash(),
                    channel_hash(b"LongFast", &DEFAULTPSK)
                );
                assert_ne!(default_public_channel_hash(), default_channel_hash());
            }

            /// A short psk is not a mistake to reject: firmware pads it and every
            /// peer pads it too, so refusing one would make us deaf to a working
            /// channel. Only the two forms no peer can use are refused.
            #[test]
            fn expand_psk_follows_firmware_on_length() {
                // 1 byte: the published index, expanded.
                let (key, note) = expand_psk(&[1]).unwrap();
                assert_eq!(key, DEFAULTPSK.to_vec());
                assert!(
                    note.is_some(),
                    "the key is shared, and that is worth saying"
                );
                let (eleven, _) = expand_psk(&[11]).unwrap();
                assert_eq!(eleven, default_psk(11).unwrap().to_vec());
                // 16 and 32 bytes: theirs.
                assert_eq!(expand_psk(&[7u8; 16]).unwrap().0, vec![7u8; 16]);
                assert_eq!(expand_psk(&[7u8; 32]).unwrap().0, vec![7u8; 32]);
                // 2..15 and 17..31: padded, to 16 and 32, with the note the
                // operator has to see (the hash is not the hash of what they typed).
                let (short16, note) = expand_psk(&[1, 2, 3]).unwrap();
                assert_eq!(short16.len(), 16);
                assert_eq!(&short16[..3], &[1, 2, 3]);
                assert!(note.unwrap().contains("padded"));
                let (short32, note) = expand_psk(&[1u8; 20]).unwrap();
                assert_eq!(short32.len(), 32);
                assert!(note.unwrap().contains("padded"));
                // Empty is #0: plaintext, which we do not decode. Over 32 has no
                // firmware behaviour to copy.
                assert!(expand_psk(&[]).is_err());
                assert!(expand_psk(&[0u8; 33]).is_err());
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

            /// Gap 16. `UNKNOWN_APP` is 0 so that proto3 omits it, which means a
            /// wire `Data` that spells `portnum = 0` explicitly is not a frame —
            /// it is random bytes that happened to start with a plausible tag.
            /// That is exactly what a wrong key's keystream produces 1 time in
            /// 256, and calling it a decode would put a plaintext on the snoop
            /// feed that nobody encrypted.
            #[test]
            fn an_explicit_portnum_zero_is_not_a_decode() {
                assert_eq!(data_decode(&[0x08, 0x00]), None);
                // …and the same field with a real port number still parses, so
                // this is the zero being refused, not the tag.
                assert_eq!(data_decode(&[0x08, 0x01]), Some((1, Vec::new())));
                // `portnum` absent entirely is not a decode either: there is no
                // port to name, and no shape evidence to claim a key opened it.
                assert_eq!(data_decode(&[0x12, 0x02, b'h', b'i']), None);
            }

            #[test]
            fn data_packet_wire_format() {
                assert_eq!(
                    data_packet(1, b"hi"),
                    vec![0x08, 0x01, 0x12, 0x02, b'h', b'i']
                );
            }

            /// The `want_response` family's prerequisite, graded at the byte
            /// level: a reply is built from `request_id`, so a parser that
            /// invented one would send a frame answering a request nobody made.
            #[test]
            fn a_requests_fields_come_from_the_wire_not_from_a_guess() {
                // `Data{portnum: 4, want_response: true, dest: ff…, source:
                // 40893FB6, request_id: 1234ABCD}` — nanopb's own encoding of
                // `mesh.pb.h:2621-2631`.
                let mut b = vec![0x08, 0x04, 0x18, 0x01, 0x25];
                b.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                b.push(0x2d);
                b.extend_from_slice(&0x4089_3FB6u32.to_le_bytes());
                b.push(0x35);
                b.extend_from_slice(&0x1234_ABCDu32.to_le_bytes());
                let d = data_request(&b).unwrap();
                assert_eq!(d.portnum, 4);
                assert!(d.want_response);
                assert_eq!(d.dest, Some(0xFFFF_FFFF));
                assert_eq!(d.source, Some(0x4089_3FB6));
                assert_eq!(d.request_id, Some(0x1234_ABCD));
                assert_eq!(d.reply_id, None, "absent, not zero");
                assert_eq!(d.bitfield, None, "field 9 is OPTIONAL");
            }

            /// proto3 writes neither a false bool nor a zero scalar, so the
            /// overwhelmingly common frame carries neither field. An accessor
            /// that defaulted `want_response` to true would make every text
            /// message look like a request.
            #[test]
            fn an_ordinary_packet_has_no_request_to_answer() {
                let d = data_request(&data_packet(1, b"hi")).unwrap();
                assert!(!d.want_response);
                assert_eq!(d.request_id, None);
                assert_eq!(d.portnum, 1);
            }

            /// Gap 16 is `data_decode`'s; this accessor has the looser contract
            /// on purpose (a `want_response` frame whose port we cannot name is
            /// still a request), but it must still refuse garbage — and the
            /// garbage worth refusing is the kind a wrong key's keystream
            /// produces: a varint wearing a fixed32's field number, and a
            /// length that runs past the buffer.
            #[test]
            fn a_buffer_that_is_not_a_data_message_is_refused() {
                // truncated tag
                assert!(data_request(&[0x08]).is_none());
                // payload length past the end
                assert!(data_request(&[0x12, 0x09, b'h']).is_none());
                // `request_id` spelled as a varint (wire type 0), not a fixed32:
                // the number is real but the encoding is wrong, so it is not
                // trusted into a reply id.
                assert_eq!(data_request(&[0x30, 0x05]).unwrap().request_id, None);
                // `bitfield` wider than one byte is a garbage message, not a
                // wide value.
                assert!(data_request(&[0x48, 0x80, 0x80, 0x01]).is_none());
                // a wire type this message never uses (3, deprecated group start)
                assert!(data_request(&[0x0b, 0x00]).is_none());
            }
        }

        /// Gap 10: the three things that can be got wrong about a Meshtastic
        /// AEAD channel — the **hash** (`^0xAE`), the **nonce** (`id` then
        /// `from`), and the **AAD** (`from` then `to`) — pinned one test each.
        #[test]
        fn an_aead_channel_is_told_apart_by_the_one_byte_firmware_xors() {
            let psk = [0x11u8; 16];
            let ctr = channel_hash(b"dmb", &psk);
            // `Channels.cpp:57`: AEAD differs from CTR by exactly `0xAE`.
            assert_eq!(channel_hash_aead(b"dmb", &psk), ctr ^ 0xAE);
            // And the two are never equal, so a header cannot be read both ways.
            assert_ne!(channel_hash_aead(b"dmb", &psk), ctr);
            // The same key under the same name still hashes to one value: the
            // hash is deterministic, not a per-frame value.
            assert_eq!(
                channel_hash_aead(b"dmb", &psk),
                channel_hash_aead(b"dmb", &psk)
            );
        }

        /// Round trip through one key with the frame's own nonce: this is the
        /// `decryptPacketCCM` half, so a listener either authenticates or says
        /// nothing — never a CTR fallback.
        #[test]
        fn an_aead_frame_round_trips_and_a_wrong_tag_is_refused() {
            let key = [0x42u8; 16];
            let (from, to, id) = (0x0A0B_0C0Du32, 0xFEED_BEEFu32, 0x0102_0304_0506_0708u64);
            let plain = b"a Meshtastic Data message";
            let body = encrypt_channel_aead(&key, from, to, id, plain).expect("16-byte key");
            // `ciphertext | tag`, tag last: the frame body grows by 12, and the
            // 255-byte ceiling counts both (gap 1).
            assert_eq!(body.len(), plain.len() + AEAD_TAG_SIZE);
            assert_ne!(&body[..plain.len()], &plain[..], "not the plaintext");
            assert_eq!(
                decrypt_channel_aead(&key, from, to, id, &body).as_deref(),
                Some(&plain[..]),
                "the same fields open it"
            );
            // A tampered byte (any) must fail: CCM authenticates the lot.
            for at in [0, plain.len() / 2, body.len() - 1] {
                let mut bad = body.clone();
                bad[at] ^= 0x01;
                assert!(
                    decrypt_channel_aead(&key, from, to, id, &bad).is_none(),
                    "byte {at} of the body was not authenticated"
                );
            }
            // A frame addressed elsewhere cannot be opened from here: `to` is
            // inside the AAD, so a re-addressed copy fails before CTR ever runs.
            assert!(decrypt_channel_aead(&key, from, 0x1111_1111, id, &body).is_none());
            // Same for a wrong sender: `from` builds the nonce.
            assert!(decrypt_channel_aead(&key, 0x9999_9999, to, id, &body).is_none());
            // A frame shorter than its own tag has no plaintext to speak of.
            assert!(decrypt_channel_aead(&key, from, to, id, &[0u8; AEAD_TAG_SIZE]).is_none());
            // A key no AEAD channel can hold is refused, not guessed at.
            assert!(encrypt_channel_aead(&[0x11; 7], from, to, id, plain).is_none());
        }

        /// The nonce and the AAD are the two *positions* firmware fixes
        /// (`CryptoEngine.cpp:685-694,577-586`), and swapping either end of
        /// either is invisible on air — the frame just never opens. This pins
        /// the byte order for both, so a refactor cannot transpose them.
        #[test]
        fn the_aead_nonce_and_aad_keep_firmwares_byte_order() {
            // `initNonce`: packet id first (8 LE), then from (4 LE, cut to 3).
            let n = aead_nonce(0x0A0B_0C0D, 0x1122_3344_5566_7788);
            assert_eq!(&n[..8], &0x1122_3344_5566_7788u64.to_le_bytes());
            assert_eq!(&n[8..], &[0x0D, 0x0C, 0x0B]);
            // `initAad`: from, then to — the reverse of the nonce's order.
            let a = aead_aad(0x0A0B_0C0D, 0x1122_3344);
            assert_eq!(&a[0..4], &0x0A0B_0C0Du32.to_le_bytes());
            assert_eq!(&a[4..8], &0x1122_3344u32.to_le_bytes());
        }
    }
}
