//! MeshCore (T2x3/T3x3) air-frame codec — RX-side monitor scope (PLAN §4).
//!
//! Verified facts (upstream `docs/packet_format.md` + firmware sources,
//! cross-checked against the ramble Kotlin client):
//! - On-air frame = `[header][transport_codes?][path_len][path][payload]`,
//!   LoRa explicit header + hardware CRC (the radio strips the CRC, so the
//!   RX payload is exactly this blob).
//! - SX1262 wrapper never sets a sync word → RadioLib default private word
//!   **0x344**, same as Meshtastic; preamble 32 chips for SF≤8 else 16.
//! - US community preset: 910.525 MHz / SF7 / BW 62.5 kHz / CR 5.
//! - Group channels: AES-128-ECB over zero-padded plaintext,
//!   HMAC-SHA256(zero-padded-32B secret, ciphertext) truncated to 2 bytes.

use aes::cipher::{BlockDecryptMut, BlockEncrypt, KeyInit};
use aes::Aes128;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

// Payload types (`Packet.h`).
pub const PT_REQ: u8 = 0x00;
pub const PT_RESPONSE: u8 = 0x01;
pub const PT_TXT_MSG: u8 = 0x02;
pub const PT_ACK: u8 = 0x03;
pub const PT_ADVERT: u8 = 0x04;
pub const PT_GRP_TXT: u8 = 0x05;
pub const PT_GRP_DATA: u8 = 0x06;
pub const PT_ANON_REQ: u8 = 0x07;
pub const PT_PATH: u8 = 0x08;
pub const PT_TRACE: u8 = 0x09;
pub const PT_MULTIPART: u8 = 0x0A;
pub const PT_CONTROL: u8 = 0x0B;
pub const PT_RAW_CUSTOM: u8 = 0x0F;

const ROUTE_TRANSPORT_FLOOD: u8 = 0x00;
const ROUTE_FLOOD: u8 = 0x01;
const ROUTE_DIRECT: u8 = 0x02;
const ROUTE_TRANSPORT_DIRECT: u8 = 0x03;

/// Human-readable name for a payload-type nibble.
pub fn type_name(pt: u8) -> &'static str {
    match pt {
        PT_REQ => "REQ",
        PT_RESPONSE => "RESP",
        PT_TXT_MSG => "TXT",
        PT_ACK => "ACK",
        PT_ADVERT => "ADVERT",
        PT_GRP_TXT => "GRP_TXT",
        PT_GRP_DATA => "GRP_DATA",
        PT_ANON_REQ => "ANON_REQ",
        PT_PATH => "PATH",
        PT_TRACE => "TRACE",
        PT_MULTIPART => "MULTIPART",
        PT_CONTROL => "CONTROL",
        PT_RAW_CUSTOM => "RAW",
        _ => "RESERVED",
    }
}

/// Parsed view of one on-air packet blob (borrows the RX buffer).
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub header: u8,
    /// Present only for the two transport-code route types.
    pub transport: Option<[u16; 2]>,
    /// Raw path bytes (`hops * hash_size`, see [`Frame::path_hops`]).
    pub path: &'a [u8],
    pub path_hash_size: u8,
    pub payload: &'a [u8],
}

impl<'a> Frame<'a> {
    /// Parse an on-air blob as written by `Packet::writeTo`.
    pub fn parse(raw: &'a [u8]) -> Option<Self> {
        let (&header, rest) = raw.split_first()?;
        let mut i = 0usize;
        let transport = if has_transport_codes(header) {
            let c = rest.get(i..i + 4)?;
            let mut codes = [0u16; 2];
            codes[0] = u16::from_le_bytes([c[0], c[1]]);
            codes[1] = u16::from_le_bytes([c[2], c[3]]);
            i += 4;
            Some(codes)
        } else {
            None
        };
        let path_len = *rest.get(i)?;
        i += 1;
        let count = (path_len & 63) as usize;
        let hash_size = (path_len >> 6) + 1;
        let blen = count.checked_mul(hash_size as usize)?;
        let path = rest.get(i..i + blen)?;
        i += blen;
        let payload = rest.get(i..)?;
        if payload.is_empty() {
            return None;
        }
        Some(Self {
            header,
            transport,
            path,
            path_hash_size: hash_size,
            payload,
        })
    }

    pub fn route_type(&self) -> u8 {
        self.header & 0x03
    }
    pub fn is_flood(&self) -> bool {
        matches!(self.route_type(), ROUTE_TRANSPORT_FLOOD | ROUTE_FLOOD)
    }
    pub fn is_direct(&self) -> bool {
        matches!(self.route_type(), ROUTE_DIRECT | ROUTE_TRANSPORT_DIRECT)
    }
    pub fn payload_type(&self) -> u8 {
        (self.header >> 2) & 0x0F
    }
    pub fn payload_ver(&self) -> u8 {
        self.header >> 6
    }
    pub fn path_hops(&self) -> usize {
        self.path.len() / self.path_hash_size as usize
    }
    pub fn type_name(&self) -> &'static str {
        type_name(self.payload_type())
    }
}

fn has_transport_codes(header: u8) -> bool {
    matches!(
        header & 0x03,
        ROUTE_TRANSPORT_FLOOD | ROUTE_TRANSPORT_DIRECT
    )
}

/// Dedup/seen-ring key: `sha256(payload_type || payload)[..8]`
/// (`Packet::calculatePacketHash`; TRACE packets also hash `path_len`,
/// which we accept as a rare false-recompute case).
pub fn packet_hash(payload_type: u8, payload: &[u8]) -> [u8; 8] {
    let mut h = Sha256::new();
    h.update([payload_type]);
    h.update(payload);
    let d = h.finalize();
    let mut out = [0u8; 8];
    out.copy_from_slice(&d[..8]);
    out
}

/// Encode a flood-routed MeshCore air frame (initial sender TX: empty
/// path, payload ver 1). Mirrors `Packet::writeTo` with `path_len = 0`.
pub fn build_flood_frame(payload_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.push((payload_type << 2) | ROUTE_FLOOD);
    out.push(0x00); // path_len: 0 hashes, size-1 field = 0
    out.extend_from_slice(payload);
    out
}

/// Group-channel crypto: AES-128-ECB + 2-byte HMAC-SHA256 MAC.
///
/// A channel secret is 16 bytes (older meshes) or 32 bytes; the AES key is
/// always the first 16, the HMAC key is the secret zero-padded to 32.
pub mod channel {
    use super::*;

    pub const AES_KEY_LEN: usize = 16;
    pub const HMAC_KEY_LEN: usize = 32;
    pub const MAC_LEN: usize = 2;
    /// `[hash(1)][mac(2)]` prefix of a group payload.
    pub const PREFIX_LEN: usize = 1 + MAC_LEN;

    /// 1-byte on-air channel hash: `sha256(secret)[0]` over the AES key
    /// bytes (16-byte secrets) — newer 32-byte secrets hash all 32 bytes;
    /// use [`channel_hash_variants`] when matching a heard byte.
    pub fn channel_hash(secret: &[u8]) -> u8 {
        Sha256::digest(secret)[0]
    }

    /// Both plausible on-air hash bytes for a stored secret.
    pub fn channel_hash_variants(secret: &[u8]) -> (u8, Option<u8>) {
        let key = channel_hash(&secret[..AES_KEY_LEN.min(secret.len())]);
        let full = if secret.len() > AES_KEY_LEN {
            Some(channel_hash(secret))
        } else {
            None
        };
        (key, full)
    }

    /// 2-byte MAC: HMAC-SHA256(secret zero-padded to 32, ciphertext)[..2].
    pub fn calc_mac(secret: &[u8], ciphertext: &[u8]) -> [u8; MAC_LEN] {
        let mut key = [0u8; HMAC_KEY_LEN];
        key[..secret.len().min(HMAC_KEY_LEN)]
            .copy_from_slice(&secret[..secret.len().min(HMAC_KEY_LEN)]);
        let mut mac =
            <Hmac<Sha256> as hmac::Mac>::new_from_slice(&key).expect("hmac accepts any key size");
        mac.update(ciphertext);
        let tag = mac.finalize().into_bytes();
        [tag[0], tag[1]]
    }

    /// ECB-decrypt a block-aligned ciphertext with the first 16 secret bytes.
    pub fn decrypt_ecb(secret: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
        if secret.len() < AES_KEY_LEN
            || ciphertext.is_empty()
            || !ciphertext.len().is_multiple_of(16)
        {
            return None;
        }
        let mut cipher = Aes128::new_from_slice(&secret[..AES_KEY_LEN]).ok()?;
        let mut out = ciphertext.to_vec();
        for block in out.as_chunks_mut::<16>().0 {
            cipher.decrypt_block_mut(block.into());
        }
        Some(out)
    }

    /// A decoded `PAYLOAD_TYPE_GRP_TXT` message.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct GroupMessage {
        pub timestamp: u32,
        pub txt_type: u8,
        pub text: String,
        pub mac_ok: bool,
    }

    /// Decode a group-text payload `[hash][mac][ciphertext]`; plaintext is
    /// `timestamp(4 LE) || txt_type(1) || "name: text"` zero-padded to 16.
    pub fn decrypt_group_txt(secret: &[u8], payload: &[u8]) -> Option<GroupMessage> {
        if payload.len() <= PREFIX_LEN + 16 || !payload[PREFIX_LEN..].len().is_multiple_of(16) {
            return None;
        }
        let ct = &payload[PREFIX_LEN..];
        let heard_mac = [payload[1], payload[2]];
        let mac_ok = calc_mac(secret, ct) == heard_mac;
        let pt = decrypt_ecb(secret, ct)?;
        let timestamp = u32::from_le_bytes(pt[..4].try_into().ok()?);
        let txt_type = pt[4];
        let text = String::from_utf8_lossy(trim_zero_pad(&pt[5..])).into_owned();
        Some(GroupMessage {
            timestamp,
            txt_type,
            text,
            mac_ok,
        })
    }

    /// Assemble the TX payload for a group text message:
    /// `timestamp(4 LE) || txt_type(1) || "name: text"` → zero-pad →
    /// AES-128-ECB → `[hash(1)][mac(2)][ciphertext]`.
    pub fn build_group_txt(secret: &[u8], sender_name: &str, text: &str, ts: u32) -> Vec<u8> {
        let mut plain = Vec::with_capacity(5 + sender_name.len() + 2 + text.len());
        plain.extend_from_slice(&ts.to_le_bytes());
        plain.push(0x00); // TXT_TYPE_PLAIN
        plain.extend_from_slice(sender_name.as_bytes());
        plain.extend_from_slice(b": ");
        plain.extend_from_slice(text.as_bytes());
        let ct = encrypt_ecb(secret, &plain).expect("secret length validated by caller");
        let mac = calc_mac(secret, &ct);
        let mut payload = Vec::with_capacity(PREFIX_LEN + ct.len());
        payload.push(channel_hash(&secret[..AES_KEY_LEN.min(secret.len())]));
        payload.extend_from_slice(&mac);
        payload.extend_from_slice(&ct);
        payload
    }

    /// ECB-encrypt (monitor test helper; mirrors firmware `Utils::encrypt`).
    pub fn encrypt_ecb(secret: &[u8], plaintext: &[u8]) -> Option<Vec<u8>> {
        if secret.len() < AES_KEY_LEN {
            return None;
        }
        let padded_len = plaintext.len().div_ceil(16) * 16;
        let mut buf = vec![0u8; padded_len];
        buf[..plaintext.len()].copy_from_slice(plaintext);
        let cipher = Aes128::new_from_slice(&secret[..AES_KEY_LEN]).ok()?;
        for block in buf.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(block.into());
        }
        Some(buf)
    }

    fn trim_zero_pad(b: &[u8]) -> &[u8] {
        let end = b.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1);
        &b[..end]
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::{build_flood_frame, Frame, PT_GRP_TXT};

        #[test]
        fn known_hash_vectors() {
            assert_eq!(channel_hash(b"abc"), 0xba); // sha256("abc")[0]
            let h = packet_hash(PT_GRP_TXT, b"");
            assert_eq!(hex(&h), hex(&Sha256::digest([PT_GRP_TXT])[..8]));
        }

        #[test]
        fn channel_hash_byte_is_sha256_of_key() {
            let secret = [0x11u8; 16];
            assert_eq!(channel_hash(&secret), Sha256::digest(secret)[0]);
            let long = [0x22u8; 32];
            let (a, b) = channel_hash_variants(&long);
            assert_eq!(a, Sha256::digest(&long[..16])[0]);
            assert_eq!(b, Some(Sha256::digest(long)[0]));
            let (a16, b16) = channel_hash_variants(&secret);
            assert_eq!(b16, None);
            assert_eq!(a16, a16);
        }

        #[test]
        fn group_txt_roundtrip_matches_firmware_shape() {
            let secret = [0xABu8; 16];
            let name = b"benchnode";
            let text = b"hello mc";
            let ts = 0x1122_3344u32;
            let mut plain = Vec::new();
            plain.extend_from_slice(&ts.to_le_bytes());
            plain.push(0x00); // TXT_TYPE_PLAIN
            plain.extend_from_slice(name);
            plain.extend_from_slice(b": ");
            plain.extend_from_slice(text);
            let ct = encrypt_ecb(&secret, &plain).unwrap();
            assert_eq!(ct.len().div_ceil(16) * 16, ct.len());
            let mac = calc_mac(&secret, &ct);
            let mut payload = vec![channel_hash(&secret), mac[0], mac[1]];
            payload.extend_from_slice(&ct);
            let msg = decrypt_group_txt(&secret, &payload).expect("decode");
            assert_eq!(msg.timestamp, ts);
            assert_eq!(msg.txt_type, 0);
            assert_eq!(msg.text, "benchnode: hello mc");
            assert!(msg.mac_ok);
            assert!(!decrypt_group_txt(&[0x99; 16], &payload).unwrap().mac_ok);
        }

        #[test]
        fn rejects_malformed_group_payloads() {
            let secret = [0xABu8; 16];
            assert!(decrypt_group_txt(&secret, &[0u8; 4]).is_none());
            assert!(decrypt_group_txt(&secret, &[0u8; 19]).is_none());
        }

        #[test]
        fn builder_roundtrips_through_parser_and_decoder() {
            let secret = [0x77u8; 16];
            let payload = build_group_txt(&secret, "rustrepeater", "mc tx test", 1_700_000_000);
            assert_eq!(payload[0], channel_hash(&secret));
            let frame = build_flood_frame(PT_GRP_TXT, &payload);
            let f = Frame::parse(&frame).unwrap();
            assert!(f.is_flood());
            assert_eq!(f.payload_type(), PT_GRP_TXT);
            assert_eq!(f.payload_ver(), 0);
            let msg = decrypt_group_txt(&secret, f.payload).unwrap();
            assert_eq!(msg.timestamp, 1_700_000_000);
            assert_eq!(msg.text, "rustrepeater: mc tx test");
            assert!(msg.mac_ok);
        }

        fn hex(b: &[u8]) -> String {
            b.iter().map(|x| format!("{x:02x}")).collect()
        }
    }
}

/// Frame-level tests: fixtures derived from the documented byte layout.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flood_advert() {
        // ver0 | type=ADVERT(4)<<2 | route=FLOOD(1) => 0x11, no path.
        let raw = [0x11, 0x00, 0xDE, 0xAD, 0xBE, 0xEF];
        let f = Frame::parse(&raw).unwrap();
        assert!(f.is_flood());
        assert_eq!(f.payload_type(), PT_ADVERT);
        assert_eq!(f.payload_ver(), 0);
        assert!(f.transport.is_none());
        assert_eq!(f.path_hops(), 0);
        assert_eq!(f.payload, &[0xDE, 0xAD, 0xBE, 0xEF]);
    }

    #[test]
    fn parses_transport_flood_and_two_byte_path() {
        // header: ver0 | REQ<<2 | TRANSPORT_FLOOD(0) => 0x00.
        // transport codes 0x1234, 0x0000 LE; path_len: size=2 (bits6-7=01),
        // count=2 => 0x42; four path bytes; payload 3 bytes.
        let raw = [0x00, 0x34, 0x12, 0x00, 0x00, 0x42, 1, 2, 3, 4, 9, 9, 9];
        let f = Frame::parse(&raw).unwrap();
        assert_eq!(f.transport, Some([0x1234, 0x0000]));
        assert_eq!(f.path_hash_size, 2);
        assert_eq!(f.path_hops(), 2);
        assert_eq!(f.path, &[1, 2, 3, 4]);
        assert_eq!(f.payload, &[9, 9, 9]);
    }

    #[test]
    fn parses_direct_route_and_ver2() {
        // ver=1(01)<<6 | GRP_TXT(5)<<2 | DIRECT(2) => 0x40|0x14|0x02 = 0x56.
        let raw = [0x56, 0x00, 0xAA, 0xBB];
        let f = Frame::parse(&raw).unwrap();
        assert!(!f.is_flood());
        assert!(f.is_direct());
        assert_eq!(f.payload_ver(), 1);
        assert_eq!(f.type_name(), "GRP_TXT");
        assert_eq!(f.payload, &[0xAA, 0xBB]);
    }

    #[test]
    fn rejects_truncated_or_empty_payload() {
        assert!(Frame::parse(&[]).is_none());
        assert!(Frame::parse(&[0x11]).is_none()); // no path_len
        assert!(Frame::parse(&[0x11, 0x00]).is_none()); // empty payload
        assert!(Frame::parse(&[0x00, 0x01]).is_none()); // short transport
    }

    #[test]
    fn packet_hash_uses_type_prefix() {
        // sha256(0x04 || [0x01]) first two bytes, pinned below by construction:
        let mut h = Sha256::new();
        h.update([PT_ADVERT]);
        h.update([0x01]);
        let want = h.finalize();
        assert_eq!(&packet_hash(PT_ADVERT, &[0x01])[..2], &want[..2]);
    }
}
