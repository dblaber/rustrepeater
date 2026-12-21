//! MeshCore (T2x3/T3x3) air-frame codec — RX-side monitor scope (PLAN §4).
//!
//! Verified facts (upstream `docs/packet_format.md` + firmware sources,
//! cross-checked against the ramble Kotlin client):
//! - On-air frame = `[header][transport_codes?][path_len][path][payload]`,
//!   LoRa explicit header + hardware CRC (the radio strips the CRC, so the
//!   RX payload is exactly this blob).
//! - MeshCore/RadioLib private sync is **0x1424** (sync byte 0x12) — not
//!   Meshtastic's 0x24B4 (0x2B). Preamble is 32 symbols for SF≤8, else 16.
//! - Local net: 910.525 MHz / SF11 / BW 62.5 kHz / CR 5, LDRO ON
//!   (RadioLib auto-LDRO; 32.8 ms symbols).
//! - Group channels: AES-128-ECB over zero-padded plaintext,
//!   HMAC-SHA256(zero-padded-32B secret, ciphertext) truncated to 2 bytes.

use aes::cipher::{BlockDecryptMut, BlockEncrypt, KeyInit};
use aes::Aes128;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub mod presets;

pub use presets::{preamble_for_sf, Preset};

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

/// `CTL_TYPE_NODE_DISCOVER_REQ` (`mc:examples/simple_repeater/MyMesh.cpp:786`):
/// a zero-hop CONTROL sub-type, so `payload[0] & 0xF0` is the request and the
/// low bit is "prefix only".
pub const CTL_DISCOVER_REQ: u8 = 0x80;
/// `CTL_TYPE_NODE_DISCOVER_RESP` (`:787`): our answer, whose low nibble is the
/// node type that answered.
pub const CTL_DISCOVER_RESP: u8 = 0x90;
/// `PUB_KEY_SIZE`: what a full `DISCOVER_RESP` carries, and what "prefix only"
/// truncates to its leading 8 bytes (`MyMesh.cpp:797-799`).
pub const PUB_KEY_SIZE: usize = 32;
/// `PREFIX_ONLY_KEY_SIZE` (`MyMesh.cpp:798`): the answer to a requester that
/// asked for a prefix.
pub const PREFIX_ONLY_KEY_SIZE: usize = 8;

/// Routing nibble of the header byte. Public because anything that builds a
/// frame has to set it: `[(payload_type << 2) | route]`, and a caller that only
/// has the payload (an advert signature, say) needs this to finish the packet.
pub const ROUTE_TRANSPORT_FLOOD: u8 = 0x00;
pub const ROUTE_FLOOD: u8 = 0x01;
pub const ROUTE_DIRECT: u8 = 0x02;
pub const ROUTE_TRANSPORT_DIRECT: u8 = 0x03;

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

/// `MAX_PACKET_PAYLOAD` (`mc:src/MeshCore.h:20`): the payload ceiling a frame
/// may carry; `Frame::parse` refuses anything larger.
pub const MAX_PACKET_PAYLOAD: usize = 184;

/// `MAX_PATH_SIZE` (`mc:src/MeshCore.h:22`): the path-byte ceiling
/// `Packet::writePath` and `Dispatcher::tryParsePacket` enforce.
pub const MAX_PATH_BYTES: usize = 64;

/// Does a repeater flood-forward this payload type?
///
/// Read off `Mesh::onRecvPacket` (`mc:src/Mesh.cpp:116-330`): the switch arms
/// that reach `routeRecvPacket` are the forwarded set; everything else is
/// released locally and never goes back on air.
///
/// Forwarded: `ACK` (0x03), `PATH` (0x08), `REQ` (0x00), `RESPONSE` (0x01),
/// `TXT_MSG` (0x02), `ANON_REQ` (0x07), `GRP_TXT` (0x05), `GRP_DATA` (0x06),
/// `ADVERT` (0x04) — and `ADVERT` only past its Ed25519 signature check
/// (`mc:src/Mesh.cpp:263-288`; see [`crate::relay::advert_signature_ok`]).
///
/// Refused:
/// - `CONTROL` (0x0B): zero-hop direct CONTROL is handled and released, never
///   forwarded (`mc:src/Mesh.cpp:70-76`); a flood-routed CONTROL falls into
///   the `default:` arm (`:326-330`).
/// - `TRACE` (0x09): `Mesh::sendFlood` refuses it outright
///   (`mc:src/Mesh.cpp:638-641,665-668`); relaying a direct TRACE is a
///   separate SNR-appending path (`:42-67`), not a flood.
/// - `RAW_CUSTOM` (0x0F): the direct-route arm's `routeRecvPacket` is
///   commented out — "don't flood route these (yet)" (`mc:src/Mesh.cpp:292-299`).
/// - `MULTIPART` (0x0A): the flood arm never sets `action`
///   (`mc:src/Mesh.cpp:300-325`); only the direct arm forwards a multipart ACK.
/// - `0x0C..0x0E` and `0x10..0xFF`: undefined/reserved — the `default:` arm,
///   "Don't flood route unknown packet types!" (`mc:src/Mesh.cpp:326-330`).
pub fn flood_is_forwardable(payload_type: u8) -> bool {
    matches!(
        payload_type,
        PT_REQ
            | PT_RESPONSE
            | PT_TXT_MSG
            | PT_ACK
            | PT_ADVERT
            | PT_GRP_TXT
            | PT_GRP_DATA
            | PT_ANON_REQ
            | PT_PATH
    )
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

/// The cleartext header of one MeshCore payload type, as [`Frame::framing`]
/// reads it. Every variant holds only fields `Mesh::onRecvPacket` reads
/// **before** a secret is touched, which is why a passive listener produces one
/// with no key at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McFraming {
    /// `ACK`: the CRC it confirms (`mc:src/Mesh.cpp:117-120`).
    Ack { crc: u32 },
    /// `MULTIPART`: the packed byte's two nibbles, and — for a multipart ACK —
    /// the CRC it repeats (`:301-313`).
    Multipart {
        remaining: u8,
        inner: u8,
        ack_crc: Option<u32>,
    },
    /// `CONTROL`: the sub-type and whether the high bit asks for release
    /// (`:70-76`). The sub-type stays a number: this module names payload
    /// types, not control frames.
    Control { sub: u8, wants_release: bool },
    /// `TRACE`: the three header fields, one hop entry's width in bytes, how
    /// many hops the originator listed in the **payload**, how many level bytes
    /// the **header path** holds (`:44-58`), and whether the hop list runs out
    /// at us — which is MeshCore's test for "this trace was aimed at me".
    Trace {
        trace_tag: u32,
        auth_code: u32,
        path_sz: usize,
        entry_bytes: usize,
        targets: usize,
        levels: usize,
        terminates: bool,
    },
    /// `GRP_DATA`: the channel byte it is sealed against, and the length after
    /// it that this daemon cannot open.
    GroupData { channel_hash: u8, sealed_len: usize },
    /// The payload is shorter than the type's own header demands: no field is
    /// invented, because upstream logs "incomplete" and drops the frame at the
    /// same point.
    TooShort { needs: usize },
    /// A type whose cleartext this module does not frame.
    NotFramed,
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
        // `Dispatcher::tryParsePacket` rejects `getPayloadVer() > PAYLOAD_VER_1`
        // (`mc:src/Dispatcher.cpp:153-156`): PAYLOAD_VER_1 is 0, so only ver 0
        // is a packet any node accepts (Packet.h:34-37 marks 2..4 FUTURE).
        if header >> 6 != 0 {
            return None;
        }
        let path_len = *rest.get(i)?;
        i += 1;
        let count = (path_len & 63) as usize;
        let hash_size = (path_len >> 6) + 1;
        if hash_size == 4 {
            return None; // path mode 3: "Reserved for future" (Packet::isValidPathLen)
        }
        let blen = count.checked_mul(hash_size as usize)?;
        if blen > MAX_PATH_BYTES {
            return None;
        }
        let path = rest.get(i..i + blen)?;
        i += blen;
        let payload = rest.get(i..)?;
        if payload.is_empty() || payload.len() > MAX_PACKET_PAYLOAD {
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

    /// The on-air `path_len` byte, re-encoded from the parsed fields:
    /// `(hash_size - 1) << 6 | count`. It is what `Packet::calculatePacketHash`
    /// folds into a `TRACE` hash (`mc:src/Packet.cpp:45-47`), so a caller
    /// holding a parsed frame can reach the upstream digest without keeping the
    /// raw header around.
    pub fn path_len_byte(&self) -> u8 {
        // `parse` guarantees a whole number of entries and a hash size of 1..=4.
        let count = self.path.len() / self.path_hash_size as usize;
        (((self.path_hash_size - 1) as usize) << 6 | count) as u8
    }

    /// The two addressing bytes a unicast-style payload carries in the clear,
    /// for the four types that start with them: `REQ`, `RESPONSE`, `TXT_MSG`,
    /// `PATH` (`Mesh::onRecvPacket` reads `payload[0]` as `dest_hash` and
    /// `payload[1]` as `src_hash` before the MAC+encrypted data,
    /// `mc:src/Mesh.cpp:133-136,197-200`). `None` for every other type, and for
    /// one too short to carry both.
    ///
    /// These are **`copyHashTo` hashes, not node ids**: `Identity::isHashMatch`
    /// compares a destination byte against a contact's public-key prefix, so a
    /// peer is only nameable by matching it against the contacts the listener
    /// happens to hold. `ANON_REQ` is deliberately absent — its second field is
    /// the sender's full 32-byte public key (`mc:src/Mesh.cpp:199-201`), an
    /// identity rather than a hash — and answers [`Self::anon_hashes`].
    pub fn unicast_hashes(&self) -> Option<(u8, u8)> {
        if !matches!(
            self.payload_type(),
            PT_REQ | PT_RESPONSE | PT_TXT_MSG | PT_PATH
        ) {
            return None;
        }
        let mut p = self.payload.iter().copied();
        Some((p.next()?, p.next()?))
    }

    /// The two cleartext addressing bytes of a **`PT_ANON_REQ`**: the
    /// destination hash byte, then the sender's public-key prefix. `Mesh.cpp`
    /// lays an anonymous datagram out as `dest_hash(1) || sender_pubkey(32) ||
    /// ciphertext` — the one MeshCore payload that names its sender in full
    /// (`mc:src/Mesh.cpp:199-201`, `createAnonDatagram` at `:513-527`) — so
    /// `payload[1]` begins the key, but on a 1-byte-hash mesh `copyHashTo`
    /// writes exactly `pub_key[0]`, which is the sender's node-id byte as well
    /// (fact 29). A ping is logged and viewed through this pair; `None` for
    /// every other type, and for a payload too short to carry both.
    pub fn anon_hashes(&self) -> Option<(u8, u8)> {
        if self.payload_type() != PT_ANON_REQ {
            return None;
        }
        let mut p = self.payload.iter().copied();
        Some((p.next()?, p.next()?))
    }

    /// This frame's dedup key exactly as upstream computes it:
    /// [`packet_hash_with_path_len`], which is `packet_hash` for every type but
    /// `TRACE`. Four places in the daemon need it — the RX seen-ring, the snoop
    /// row, the bridge's ingress ledger, and the pre-record of our own transmit
    /// — and they must agree, because a key that differs between them makes a
    /// node repeat a frame it has already forwarded.
    pub fn dedup_hash(&self) -> [u8; 8] {
        packet_hash_with_path_len(self.payload_type(), self.path_len_byte(), self.payload)
    }

    /// The flood path as the entries MeshCore actually appended, each
    /// `path_hash_size` bytes: `Mesh::routeRecvPacket` writes
    /// `self_id.copyHashTo(&path[n * hash_size], hash_size)`, and a peer
    /// resolves one with `Identity::isHashMatch(entry, hash_size)` — so this is
    /// the shape a hash comparison needs, not the raw byte string.
    pub fn path_entries(&self) -> impl Iterator<Item = &'a [u8]> + 'a {
        // `path_hash_size` is `(path_len >> 6) + 1`, so never zero.
        self.path.chunks(self.path_hash_size as usize)
    }
    pub fn type_name(&self) -> &'static str {
        type_name(self.payload_type())
    }

    /// The cleartext header every MeshCore payload type carries, framed the way
    /// `Mesh::onRecvPacket`'s switch reads it (`mc:src/Mesh.cpp:116-330`),
    /// for the five types gap 13 lists as `type_name`-only.
    ///
    /// This is **framing, not decoding**: every field returned is bytes the
    /// switch reads before any secret is used, so a passive listener can read
    /// them with no key — the same standing as `unicast_hashes`' two bytes.
    /// Anything past that point (a MAC-verified plaintext, an Ed25519-verified
    /// advert) is *not* part of this, because reading it needs a secret or a
    /// contact this daemon does not hold.
    pub fn framing(&self) -> McFraming {
        let p = self.payload;
        match self.payload_type() {
            // `uint32_t ack_crc` then nothing (`:117-120`): the CRC the ACK is
            // confirming. Upstream refuses one shorter than four bytes as
            // "incomplete ACK packet" rather than reading a partial value.
            PT_ACK => match p.get(..4).and_then(|b| b.try_into().ok()) {
                Some(crc) => McFraming::Ack {
                    crc: u32::from_le_bytes(crc),
                },
                None => McFraming::TooShort { needs: 4 },
            },
            // `payload[0]` packs two nibbles: the count of packets still to come
            // and the type they carry (`:301-303`). A multipart ACK (`type`
            // 0x03) carries the CRC of the ACK it repeats (`:305-313`); every
            // other sub-type is `FUTURE` upstream and stays unknown here.
            PT_MULTIPART => match p.first() {
                None => McFraming::TooShort { needs: 1 },
                Some(&b) => {
                    let remaining = b >> 4;
                    let inner = b & 0x0F;
                    McFraming::Multipart {
                        remaining,
                        inner,
                        // `:305` reads 4 bytes after the packed byte, and only
                        // for a sub-typed ACK of at least 5 bytes total.
                        ack_crc: (inner == PT_ACK)
                            .then(|| p.get(1..5))
                            .flatten()
                            .and_then(|b| b.try_into().ok())
                            .map(u32::from_le_bytes),
                    }
                }
            },
            // CONTROL's sub-type byte with the high bit set is the one shape
            // upstream releases to `onControlDataRecv` (`:70-76`); without the
            // bit it is not a control frame this daemon can name.
            PT_CONTROL => match p.first() {
                None => McFraming::TooShort { needs: 1 },
                Some(&b) => McFraming::Control {
                    sub: b & 0x7F,
                    // `(payload[0] & 0x80) != 0`: zero-hop control only.
                    wants_release: b & 0x80 != 0,
                },
            },
            // `trace_tag | auth_code | flags`, then the originator's hop list
            // (`:44-58`). Same fields gap 28's relay reads, named once: the
            // **payload** after those 9 bytes is the list of nodes to cross,
            // the **header path** is one level byte per relay that already did.
            PT_TRACE => match (
                p.get(..4).and_then(|b| b.try_into().ok()),
                p.get(4..8).and_then(|b| b.try_into().ok()),
                p.get(8),
            ) {
                (Some(tag), Some(auth), Some(&flags)) => {
                    let code = (flags & 0x03) as usize;
                    let entry = 1usize << code;
                    let hops = self.trace_hops().unwrap_or(&[]);
                    McFraming::Trace {
                        trace_tag: u32::from_le_bytes(tag),
                        auth_code: u32::from_le_bytes(auth),
                        path_sz: code,
                        entry_bytes: entry,
                        // Firmware divides before it compares (`len =
                        // (payload_len - 9) / path_sz`), so this is entries,
                        // not bytes: a 2-byte mesh lists half as many hops in
                        // the same space.
                        targets: hops.len() / entry,
                        levels: self.path_hops(),
                        terminates: self.trace_terminates(),
                    }
                }
                _ => McFraming::TooShort { needs: 9 },
            },
            // GRP_DATA shares GRP_TXT's `channel_hash` lead byte (`:213-216`),
            // which is the whole difference gap 13 asks for: GRP_DATA is framed
            // but never decrypted, because its payload is a different type whose
            // plaintext this build has no decoder for.
            PT_GRP_DATA => match p.first() {
                None => McFraming::TooShort { needs: 1 },
                Some(&ch) => McFraming::GroupData {
                    channel_hash: ch,
                    // The MAC and ciphertext this frame cannot open without the
                    // secret, stated as a length so a viewer need not imply it.
                    sealed_len: p.len() - 1,
                },
            },
            _ => McFraming::NotFramed,
        }
    }
}

fn has_transport_codes(header: u8) -> bool {
    matches!(
        header & 0x03,
        ROUTE_TRANSPORT_FLOOD | ROUTE_TRANSPORT_DIRECT
    )
}

/// Dedup/seen-ring key: `sha256(payload_type || payload)[..8]`
/// (`Packet::calculatePacketHash`, `mc:src/Packet.cpp:41-50`). Path, header,
/// transport codes and timestamps are *not* hashed — with one exception:
/// `TRACE` also hashes `path_len` (`Packet.cpp:45-47`), because the outbound
/// and return legs of one trace carry different collected paths and must hash
/// differently (audit gap 7; the old comment here called that a rare
/// false-recompute case — it is a false-*negative*, we suppress the return leg
/// as a dupe of the outbound one). Use [`packet_hash_with_path_len`] for that;
/// this function keeps the plain type||payload form every other type needs.
pub fn packet_hash(payload_type: u8, payload: &[u8]) -> [u8; 8] {
    hash_with_trace_path_len(payload_type, None, payload)
}

/// [`packet_hash`] for a heard TRACE, folding in the on-air `path_len` byte
/// the way `Packet::calculatePacketHash` does: `sha256(type || path_len(u16 LE)
/// || payload)[..8]` for TRACE, and exactly [`packet_hash`]'s digest for every
/// other type. `path_len` is the frame's path byte (`(size-1)<<6 | count`);
/// upstream hashes the whole `uint16_t` field (`sha.update(&path_len,
/// sizeof(path_len))`, `Packet.cpp:46`), whose high byte is always zero for a
/// heard frame (`Packet::readFrom` fills it from one byte).
pub fn packet_hash_with_path_len(payload_type: u8, path_len: u8, payload: &[u8]) -> [u8; 8] {
    hash_with_trace_path_len(payload_type, Some(path_len), payload)
}

fn hash_with_trace_path_len(
    payload_type: u8,
    trace_path_len: Option<u8>,
    payload: &[u8],
) -> [u8; 8] {
    let mut h = Sha256::new();
    h.update([payload_type]);
    if payload_type == PT_TRACE {
        if let Some(pl) = trace_path_len {
            h.update([pl, 0]); // sizeof(uint16_t), little-endian; high byte zero on air
        }
    }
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

/// A **transport-scoped** flood: the same payload, with `[high][low][high][low]`
/// after the header and route nibble `ROUTE_TRANSPORT_FLOOD`
/// (`Mesh::sendFlood(packet, transport_codes, …)`, `mc:src/Mesh.cpp:664-677`).
///
/// Its purpose here is to be *refused* by a repeater that does not know the
/// region: firmware drops an unresolvable scope at the source
/// (`allowPacketForward`, `simple_repeater/MyMesh.cpp:440-442`), and a frame
/// this builder produces must reach exactly that gate.
pub fn build_transport_flood_frame(payload_type: u8, codes: [u16; 2], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + payload.len());
    out.push((payload_type << 2) | ROUTE_TRANSPORT_FLOOD);
    out.extend_from_slice(&codes[0].to_le_bytes());
    out.extend_from_slice(&codes[1].to_le_bytes());
    out.push(0x00); // path_len: no entries
    out.extend_from_slice(payload);
    out
}

/// A **zero-hop DIRECT** frame: what `Mesh::sendZeroHop` builds
/// (`mc:src/Mesh.cpp:717-726` — "path_len of zero means Zero Hop"). The only
/// frame type this daemon originates whose route is not a flood, because its
/// route nibble is `ROUTE_TYPE_DIRECT` and `path_len = 0`.
pub fn build_zero_hop_frame(payload_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.push((payload_type << 2) | ROUTE_DIRECT);
    out.push(0x00); // zero hops: no path entries, hash size 1
    out.extend_from_slice(payload);
    out
}

/// What a `DISCOVER_REQ` tells us, read the way
/// `MyMesh::onControlDataRecv` reads it
/// (`mc:examples/simple_repeater/MyMesh.cpp:789-794`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoverRequest {
    /// `payload[0] & 1`: the requester wants only a key **prefix** back
    /// (`prefix_only` in `:797`), not the whole 32-byte public key.
    pub prefix_only: bool,
    /// The 4-byte tag a repeater echoes, so the requester can match the reply
    /// to the request it sent (several nodes answer one request).
    pub tag: u32,
    /// The requester's `since` timestamp, or 0 when absent (`:795-800`). A
    /// repeater answers only when its own change time is at or after this.
    pub since: u32,
    /// `payload[1]`: a bitfield of the node types requested.
    pub filter: u8,
}

/// Read a `DISCOVER_REQ` out of a CONTROL payload, or a
/// [`DiscoverRefusal`] naming why it is not one. Port of the same
/// function's test block (`:791-800`), which is where the 6-byte floor and the
/// optional `since` come from.
pub fn parse_discover_req(payload: &[u8]) -> Result<DiscoverRequest, DiscoverRefusal> {
    let Some(&first) = payload.first() else {
        return Err(DiscoverRefusal::TooShort);
    };
    // `(payload[0] & 0xF0) == CTL_TYPE_NODE_DISCOVER_REQ`: the low bits are
    // "prefix only" and nothing else, so the sub-type test is on the high nibble.
    if first & 0xF0 != CTL_DISCOVER_REQ {
        return Err(DiscoverRefusal::NotADiscoverReq);
    }
    // `payload_len >= 6`: the sub-type byte, a filter byte, then a 4-byte tag.
    if payload.len() < 6 {
        return Err(DiscoverRefusal::TooShort);
    }
    let tag = u32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]);
    // `:795-800`: a `since` follows only if four more bytes are there.
    let since = payload
        .get(6..10)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0);
    Ok(DiscoverRequest {
        prefix_only: first & 1 != 0,
        filter: payload[1],
        tag,
        since,
    })
}

/// Why a `DISCOVER_REQ` produces no reply. Each is firmware's own reason, and
/// only the first two are about the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoverRefusal {
    /// Not a CONTROL discover request: a different sub-type asks for something
    /// this daemon does not answer.
    NotADiscoverReq,
    /// A request shorter than its own framing (`:791` requires 6 bytes).
    TooShort,
    /// The request did not ask for repeaters (`:796` tests the filter bit).
    NotForRepeaters,
    /// `since` is newer than our last identity change, so we stay quiet
    /// (`:796`) — a stale responder is worse than none.
    Staler(u32),
}

/// A `DISCOVER_RESP` payload: `[sub_type | node_type] [snr×4] [tag] [key…]`
/// (`MyMesh.cpp:795-800`). Returned whole so a test can pin every byte.
///
/// `snr4` is the inbound level ×4, cast to an `int8` exactly as firmware does
/// (`data[1] = packet->_snr`), and `pub_key` is truncated to a prefix only when
/// the request asked for one — firmware answers a prefix-only request with 8
/// bytes and a full one with all 32 (`:798`).
pub fn discover_resp_payload(
    req: &DiscoverRequest,
    snr4: i8,
    node_pub_key: &[u8; PUB_KEY_SIZE],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + PUB_KEY_SIZE);
    // `CTL_TYPE_NODE_DISCOVER_RESP | ADV_TYPE_REPEATER`: the low nibble is the
    // node type that answered, which is what tells the requester what we are.
    out.push(CTL_DISCOVER_RESP | relay::ADV_TYPE_REPEATER);
    out.push(snr4 as u8);
    out.extend_from_slice(&req.tag.to_le_bytes());
    let key: &[u8] = if req.prefix_only {
        &node_pub_key[..PREFIX_ONLY_KEY_SIZE]
    } else {
        &node_pub_key[..]
    };
    out.extend_from_slice(key);
    out
}

/// Whether to answer at all: firmware's guard is `(filter & (1 <<
/// ADV_TYPE_REPEATER)) != 0 && discovery_mod_timestamp >= since`
/// (`MyMesh.cpp:796`), plus the caller's own relaying/hidden checks.
///
/// `since` is when the requester last heard *anyone*, so an identity that has
/// not changed since then is the one it already knows; answering anyway costs
/// air on a channel several nodes share, which is why this returns the reason.
pub fn should_answer_discover(
    req: &DiscoverRequest,
    our_node_type: u8,
    last_change: u32,
) -> Result<(), DiscoverRefusal> {
    // The filter is a bitfield of node types the requester wants back.
    if our_node_type >= 8 || req.filter & (1u8 << our_node_type) == 0 {
        return Err(DiscoverRefusal::NotForRepeaters);
    }
    if last_change < req.since {
        return Err(DiscoverRefusal::Staler(last_change));
    }
    Ok(())
}

/// The whole zero-hop frame for a discover reply: `createControlData`'s payload
/// in `sendZeroHop`'s route (``Mesh.cpp:621-631`, `:717-726`).
pub fn build_discover_resp(
    req: &DiscoverRequest,
    snr4: i8,
    node_pub_key: &[u8; PUB_KEY_SIZE],
) -> Vec<u8> {
    build_zero_hop_frame(PT_CONTROL, &discover_resp_payload(req, snr4, node_pub_key))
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

    /// Name of the group channel the firmware pre-populates at index 0
    /// (`docs/companion_protocol.md`: "Index 0: pre-populated by the firmware
    /// with the built-in \"Public\" channel").
    pub const PUBLIC_CHANNEL_NAME: &str = "Public";

    /// The **published** secret of that built-in `Public` group channel:
    /// `8b3387e9c5cdea6ac9e5edbaa115cd72`, printed verbatim by MeshCore's own
    /// docs — `docs/faq.md` §4.6 and §5.6 ("What is the public key for the
    /// default public channel?", hex there and `izOH6cXN6mrJ5e26oRXNcg==` in
    /// base64 for the T-Deck's keyboard) and `docs/companion_protocol.md`
    /// ("Public Channel — uses a publicly known 16-byte key").
    ///
    /// This is not a secret this project recovered: it is in the firmware
    /// binary and in the documentation, which is what makes arming it by
    /// default a receiver-only decision rather than a break-in.
    pub const PUBLIC_SECRET: [u8; AES_KEY_LEN] = [
        0x8b, 0x33, 0x87, 0xe9, 0xc5, 0xcd, 0xea, 0x6a, 0xc9, 0xe5, 0xed, 0xba, 0xa1, 0x15, 0xcd,
        0x72,
    ];

    /// The key of a `#hashtag` channel: **the first 16 bytes of
    /// `sha256("#name")`** — `docs/companion_protocol.md` "Channel Types",
    /// which states the derivation and the vector (`#test` →
    /// `9cd8fcf22a47333b591d96a2b848b73f`), and warns that "anyone who knows or
    /// guesses the channel name can derive the key", so a hashtag channel is
    /// encrypted on air and public in fact.
    ///
    /// The `#` is part of the hashed string. A name passed without it gets one,
    /// because clients store the topic either way and the two must not be
    /// different channels.
    pub fn hashtag_secret(name: &str) -> [u8; AES_KEY_LEN] {
        let mut hashed = String::with_capacity(name.len() + 1);
        if !name.starts_with('#') {
            hashed.push('#');
        }
        hashed.push_str(name);
        let mut out = [0u8; AES_KEY_LEN];
        out.copy_from_slice(&Sha256::digest(hashed.as_bytes())[..AES_KEY_LEN]);
        out
    }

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
    /// One block is legal (a short "name: hi" fits), so the floor is a
    /// single AES block, not two.
    pub fn decrypt_group_txt(secret: &[u8], payload: &[u8]) -> Option<GroupMessage> {
        let ct = payload.get(PREFIX_LEN..)?;
        if ct.len() < AES_KEY_LEN || !ct.len().is_multiple_of(AES_KEY_LEN) {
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

        /// The literal bytes above must stay the bytes the docs print, because
        /// that document is the citation and the only thing that makes arming
        /// this key a receiver-only decision rather than a break-in.
        #[test]
        fn the_public_channel_key_is_the_documented_bytes() {
            use base64::Engine as _;
            assert_eq!(
                hex(&PUBLIC_SECRET),
                "8b3387e9c5cdea6ac9e5edbaa115cd72" // docs/faq.md §5.6
            );
            assert_eq!(
                base64::engine::general_purpose::STANDARD.encode(PUBLIC_SECRET),
                "izOH6cXN6mrJ5e26oRXNcg==" // the same key, T-Deck form
            );
            assert_eq!(PUBLIC_CHANNEL_NAME, "Public");
        }

        /// A published key is only worth arming if we can name the hash it
        /// answers with: the MeshCore hash is `sha256(secret)[0]`, so unlike
        /// Meshtastic's it is one byte and not "any hash".
        #[test]
        fn the_public_channel_answers_one_hash_byte() {
            let (a, full) = channel_hash_variants(&PUBLIC_SECRET);
            assert_eq!(a, 0x11);
            assert_eq!(full, None);
            assert_eq!(channel_hash(&PUBLIC_SECRET), a);
        }

        /// `docs/companion_protocol.md` gives the derivation *and* the vector.
        #[test]
        fn a_hashtag_key_is_sha256_of_the_name() {
            assert_eq!(
                hex(&hashtag_secret("#test")),
                "9cd8fcf22a47333b591d96a2b848b73f"
            );
            // Clients store the topic with or without the `#`; one channel.
            assert_eq!(hashtag_secret("test"), hashtag_secret("#test"));
            // The on-air hash byte is sha256(**key**)[0], not the key's own
            // first byte (0x9c): a reader who mixes those up arms the wrong row.
            assert_eq!(channel_hash(&hashtag_secret("#test")), 0xd9);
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
            assert!(decrypt_group_txt(&secret, &[0u8; PREFIX_LEN]).is_none());
            // prefix + 24 B: not block-aligned
            assert!(decrypt_group_txt(&secret, &[0u8; PREFIX_LEN + 24]).is_none());
        }

        #[test]
        fn short_group_text_roundtrips() {
            // A one-block payload is legal MeshCore ("a: hi" fits in 16 B);
            // rejecting it made the bench deaf to short messages.
            let secret = [0x77u8; 16];
            let payload = build_group_txt(&secret, "a", "hi", 1_700_000_000);
            assert_eq!(payload.len(), PREFIX_LEN + AES_KEY_LEN);
            let msg = decrypt_group_txt(&secret, &payload).unwrap();
            assert_eq!(msg.text, "a: hi");
            assert!(msg.mac_ok);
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
    fn parses_direct_route() {
        // GRP_TXT(5)<<2 | DIRECT(2) => 0x14|0x02 = 0x16, payload ver 0.
        // (This test used to carry a ver-1 header, 0x56: `Dispatcher::
        // tryParsePacket` rejects every version above PAYLOAD_VER_1, so a ver-1
        // frame is not one any node accepts — see `rejects_unsupported_*`.)
        let raw = [0x16, 0x00, 0xAA, 0xBB];
        let f = Frame::parse(&raw).unwrap();
        assert!(!f.is_flood());
        assert!(f.is_direct());
        assert_eq!(f.payload_ver(), 0);
        assert_eq!(f.type_name(), "GRP_TXT");
        assert_eq!(f.payload, &[0xAA, 0xBB]);
    }

    /// Gap 8, fixture per refused shape (`Dispatcher::tryParsePacket`,
    /// `mc:src/Dispatcher.cpp:153-184`): an unsupported payload version, a
    /// reserved path mode, and an over-long payload each parse to `None`.
    #[test]
    fn rejects_unsupported_payload_version() {
        // ver 1..3: PAYLOAD_VER_2..4 are FUTURE (Packet.h:35-37); only ver 0
        // passes `getPayloadVer() > PAYLOAD_VER_1`.
        for ver in 1u8..=3 {
            let raw = [(ver << 6) | (PT_GRP_TXT << 2) | ROUTE_DIRECT, 0x00, 0xAA];
            assert!(
                Frame::parse(&raw).is_none(),
                "payload ver {ver} must not parse"
            );
        }
    }

    #[test]
    fn rejects_reserved_path_mode() {
        // path_len upper bits 11 => hash_size 4, "Reserved for future"
        // (Dispatcher.cpp:166-170; Packet.cpp:13-19). Count is irrelevant.
        for count in [0u8, 1, 63] {
            let raw = [
                (PT_ADVERT << 2) | ROUTE_FLOOD,
                (3 << 6) | count,
                0xAA,
                0xBB,
                0xCC,
                0xDD,
            ];
            assert!(
                Frame::parse(&raw).is_none(),
                "path mode 3 (count {count}) must not parse"
            );
        }
    }

    #[test]
    fn rejects_payload_over_max_packet_payload() {
        // MAX_PACKET_PAYLOAD 184 (MeshCore.h:20); 185 is "packet payload too
        // big" (Dispatcher.cpp:180-184). The ceiling itself still parses.
        let mut raw = vec![(PT_GRP_TXT << 2) | ROUTE_FLOOD, 0x00];
        raw.extend(std::iter::repeat_n(0x5Au8, MAX_PACKET_PAYLOAD));
        assert!(
            Frame::parse(&raw).is_some(),
            "184 bytes is the ceiling, inclusive"
        );
        raw.push(0x5A);
        assert!(Frame::parse(&raw).is_none(), "185 bytes must not parse");
    }

    /// Gap 6: the forwarded set is exactly what `Mesh::onRecvPacket`'s switch
    /// arms reach `routeRecvPacket` with; every refused type is named, and so
    /// is the reserved space around them.
    #[test]
    fn flood_gate_forwards_exactly_the_upstream_set() {
        let forwarded = [
            (PT_REQ, "REQ"),
            (PT_RESPONSE, "RESPONSE"),
            (PT_TXT_MSG, "TXT_MSG"),
            (PT_ACK, "ACK"),
            (PT_ADVERT, "ADVERT"),
            (PT_GRP_TXT, "GRP_TXT"),
            (PT_GRP_DATA, "GRP_DATA"),
            (PT_ANON_REQ, "ANON_REQ"),
            (PT_PATH, "PATH"),
        ];
        for (pt, name) in forwarded {
            assert!(flood_is_forwardable(pt), "{name} must be forwarded");
        }
        let refused = [
            (PT_TRACE, "TRACE"),
            (PT_MULTIPART, "MULTIPART"),
            (PT_CONTROL, "CONTROL"),
            (PT_RAW_CUSTOM, "RAW_CUSTOM"),
        ];
        for (pt, name) in refused {
            assert!(!flood_is_forwardable(pt), "{name} must be refused");
        }
        // Everything else in the 4-bit type nibble is reserved: the `default:`
        // arm ("Don't flood route unknown packet types!", Mesh.cpp:326-330).
        for pt in [0x0Cu8, 0x0D, 0x0E, 0x10, 0x42, 0xFF] {
            assert!(
                !flood_is_forwardable(pt),
                "reserved {pt:#04x} must be refused"
            );
        }
    }

    /// Gap 7: one trace's outbound and return legs carry different collected
    /// paths, so their `path_len` differs — and with it the hash. The plain
    /// [`packet_hash`] ignores `path_len` for every non-TRACE type.
    #[test]
    fn trace_hash_distinguishes_outbound_from_return() {
        // A trace payload: tag(4) || auth(4) || flags(1), as createTrace writes.
        let payload = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09];
        let outbound = packet_hash_with_path_len(PT_TRACE, 0x01, &payload); // one hop in
        let return_leg = packet_hash_with_path_len(PT_TRACE, 0x02, &payload); // two hops back
        assert_ne!(
            outbound, return_leg,
            "the legs of one trace must hash apart"
        );
        // Byte order pinned: sha256(type || path_len u16 LE || payload)[..8].
        let mut h = Sha256::new();
        h.update([PT_TRACE]);
        h.update([0x01u8, 0x00]);
        h.update(payload);
        assert_eq!(outbound, <[u8; 8]>::try_from(&h.finalize()[..8]).unwrap());
        // Non-TRACE types ignore path_len entirely (Packet.cpp:45-47).
        for pt in [PT_GRP_TXT, PT_ADVERT, PT_ACK] {
            assert_eq!(
                packet_hash_with_path_len(pt, 0x01, &payload),
                packet_hash(pt, &payload),
                "{} hash is path_len-blind",
                type_name(pt)
            );
        }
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

    /// Gap 12: a unicast's two addressing bytes sit at a fixed offset in the
    /// payload, ahead of the MAC and encrypted data, and a passive listener can
    /// read them. `Mesh::onRecvPacket` takes `payload[0]` as `dest_hash` and
    /// `payload[1]` as `src_hash` (`mc:src/Mesh.cpp:133-136`), so an accessor
    /// that guessed the offset would name the wrong pair of nodes on every
    /// frame — and a frame that carries neither must not yield an invented one.
    #[test]
    fn a_unicast_names_its_destination_and_sender_and_nothing_else_does() {
        // dest 0x4d, src 0x7d, then 2 bytes of MAC and a short ciphertext.
        let body = [0x4d, 0x7d, 0xaa, 0xbb, 0xcc, 0xdd];
        for pt in [PT_REQ, PT_RESPONSE, PT_TXT_MSG, PT_PATH] {
            let raw = build_flood_frame(pt, &body);
            let f = Frame::parse(&raw).expect("a parseable unicast");
            assert_eq!(
                f.unicast_hashes(),
                Some((0x4d, 0x7d)),
                "{} carries the pair at payload[0..2]",
                type_name(pt)
            );
        }
        // The types whose payload does not begin with a hash pair answer `None`,
        // rather than reading a group's channel byte or an advert's pubkey prefix
        // as an address.
        for (pt, body) in [
            (PT_GRP_TXT, [0x11u8, 0x00, 0x00, 0x7d, 0x4d].as_slice()),
            (PT_ADVERT, [0x7du8, 0x99, 0x4d, 0x00].as_slice()),
            (PT_ACK, [0x4du8, 0x7d].as_slice()),
            (PT_TRACE, [0x4du8, 0x7d, 0x00].as_slice()),
        ] {
            let raw = build_flood_frame(pt, body);
            let f = Frame::parse(&raw).expect("a parseable frame");
            assert_eq!(
                f.unicast_hashes(),
                None,
                "{} has no hash pair",
                type_name(pt)
            );
        }
        // A unicast too short to carry both is no answer at all: half a pair is
        // not a destination and a sender.
        let bare = build_flood_frame(PT_TXT_MSG, &[0x4d]);
        let short = Frame::parse(&bare).unwrap();
        assert_eq!(short.unicast_hashes(), None);
    }

    /// ANON_REQ is the odd payload: `dest_hash(1) || sender_pubkey(32) || ct`
    /// (`mc:src/Mesh.cpp:199-201,513-527`). The pair a log can name is the
    /// destination hash and the sender's **key prefix** — `pub_key[0]`, which
    /// on a 1-byte-hash mesh is the sender's node id too (fact 29), the same
    /// byte `copyHashTo` would write as a src hash. It is a different accessor
    /// from `unicast_hashes`, because that one claims two `copyHashTo` hashes
    /// and ANON's second byte starts a 32-byte identity.
    #[test]
    fn an_anon_request_names_its_destination_and_key_prefix() {
        let body = [0x78u8, 0x4b, 0xde, 0xad, 0xbe, 0xef];
        let raw = build_flood_frame(PT_ANON_REQ, &body);
        let f = Frame::parse(&raw).expect("an anon request");
        assert_eq!(f.anon_hashes(), Some((0x78, 0x4b)));
        // The other four unicast types are not ANON and answer `None` here,
        // because their pair is `unicast_hashes`' and the accessors stay apart.
        for pt in [PT_REQ, PT_RESPONSE, PT_TXT_MSG, PT_PATH] {
            let raw = build_flood_frame(pt, &body);
            let f = Frame::parse(&raw).expect("a datagram");
            assert_eq!(f.anon_hashes(), None, "{} is not ANON", type_name(pt));
        }
        let short = build_flood_frame(PT_ANON_REQ, &[0x78]);
        let short = Frame::parse(&short).expect("parses");
        assert_eq!(short.anon_hashes(), None, "one byte is not a pair");
    }

    /// A direct TRACE exactly as the **originator** lays one out: the hop list
    /// travels at the end of the **payload** (`sendDirect` appends it there for
    /// TRACE, `mc:src/Mesh.cpp:698-702`), the header `path` holds only the SNRs
    /// relays append (`:61`), and `flags` carries the hop-entry size code.
    fn trace_frame(hops: &[u8], snrs: &[u8], entry_code: u8) -> Vec<u8> {
        let mut out = vec![(PT_TRACE << 2) | ROUTE_DIRECT];
        out.push(snrs.len() as u8); // size bits 0: an SNR entry is one byte
        out.extend_from_slice(snrs);
        out.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        out.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        out.push(entry_code);
        out.extend_from_slice(hops);
        out
    }

    /// Gap 28: a direct TRACE whose **next hop** is us comes back with our
    /// level appended — everything else byte-identical. The match is
    /// positional: on a copy with `n` SNRs collected, the expected hop is
    /// `payload[9 + n << path_sz]` (`mc:src/Mesh.cpp:53-58`), never a scan of
    /// the header path.
    #[test]
    fn a_direct_trace_is_reforwarded_with_our_snr_on_the_path() {
        let own = [0x7d];
        let raw = trace_frame(&[0x7d, 0x42], &[], 0);
        let f = Frame::parse(&raw).expect("a direct TRACE parses");
        assert!(f.is_direct() && !f.is_flood());
        assert_eq!(f.path_hops(), 0, "the originator collects no SNRs");

        let relay::TraceRelay::Reforward(copy) = relay::relay_trace(&raw, &own, Some(-37)) else {
            panic!("the first hop is us, so the trace is ours to relay");
        };
        // Header untouched, one SNR byte appended, payload verbatim.
        assert_eq!(copy[0], raw[0], "the header is not rewritten");
        let g = Frame::parse(&copy).expect("the copy parses");
        assert_eq!(g.path_hops(), 1);
        assert_eq!(g.path, &[0xDB][..], "-37 quarter-dB is 0xDB as an int8");
        assert_eq!(g.payload, f.payload, "the payload is not ours to change");
        assert_eq!(g.path_hash_size, f.path_hash_size, "the size bits are kept");

        // The next hop (0x42) is matched at SNR count 1 — the header path now
        // holds the SNR, not a hop hash.
        let relay::TraceRelay::Reforward(copy2) = relay::relay_trace(&copy, &[0x42], Some(8))
        else {
            panic!("the second hop is us");
        };
        let h = Frame::parse(&copy2).expect("the second copy parses");
        assert_eq!(h.path_hops(), 2);
        assert_eq!(h.path, &[0xDB, 0x08][..]);
        assert_eq!(h.payload, f.payload);
    }

    /// Gap 28: the refusals that make this a *relay* rule rather than a
    /// "forward anything direct" rule.
    #[test]
    fn a_direct_trace_not_on_our_path_is_not_ours() {
        // Position matters: our byte appears in the hop list, but not as the
        // next expected hop — relaying would add a hop to a trace that has
        // not reached us yet.
        let later = trace_frame(&[0x42, 0x7d], &[], 0);
        assert_eq!(
            relay::relay_trace(&later, &[0x7d], Some(4)),
            relay::TraceRelay::NotOurs
        );
        // The next hop is another node.
        let theirs = trace_frame(&[0x35], &[], 0);
        assert_eq!(
            relay::relay_trace(&theirs, &[0x7d], Some(4)),
            relay::TraceRelay::NotOurs
        );
        // Our hop, but no level to append: there is no byte to write, and a
        // fabricated one would be a reading nobody measured.
        let ours = trace_frame(&[0x7d], &[], 0);
        assert_eq!(
            relay::relay_trace(&ours, &[0x7d], None),
            relay::TraceRelay::NotOurs
        );
        // The destination arm (`Mesh.cpp:56`): every given hop has been
        // crossed. A stock repeater's `onTraceRecv` is a no-op, so there is
        // nothing to append and nothing to answer — but the frame is *ours* in
        // the one sense an operator cares about, so it is named `Terminates`
        // rather than being filed under "not ours" and dropped without a trace.
        let ended = trace_frame(&[0x7d], &[0x20], 0);
        assert_eq!(
            relay::relay_trace(&ended, &[0x7d], Some(4)),
            relay::TraceRelay::Terminates
        );
        assert!(
            Frame::parse(&ended).expect("parses").trace_terminates(),
            "the same condition, one arithmetic: relay_trace and the predicate agree"
        );
        // One hop short of that, it is still on its way and not ours to end.
        let running = trace_frame(&[0x7d, 0x42], &[0x20], 0);
        assert!(
            !Frame::parse(&running).expect("parses").trace_terminates(),
            "1 level for 2 listed hops"
        );
        // A flood TRACE is refused by `sendFlood` outright (`Mesh.cpp:638-641`).
        let flood = build_flood_frame(PT_TRACE, &[0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            relay::relay_trace(&flood, &[0x7d], Some(4)),
            relay::TraceRelay::NotOurs
        );
        // Too short for `trace_tag | auth_code | flags`.
        let short = vec![(PT_TRACE << 2) | ROUTE_DIRECT, 0x00, 1, 2, 3];
        assert_eq!(
            relay::relay_trace(&short, &[0x7d], Some(4)),
            relay::TraceRelay::TooShort
        );
    }

    /// The two low bits of `flags` size a hop entry (`1 << code`, `Mesh.cpp:50`),
    /// so a 2-byte trace matches two bytes — and a one-byte `own` cannot stand
    /// in for it.
    #[test]
    fn a_two_byte_trace_entry_matches_two_bytes() {
        let raw = trace_frame(&[0x7d, 0x11, 0x42, 0x22], &[], 1);
        let relay::TraceRelay::Reforward(copy) = relay::relay_trace(&raw, &[0x7d, 0x11], Some(-10))
        else {
            panic!("the two-byte first hop is us");
        };
        assert_eq!(Frame::parse(&copy).expect("parses").path_hops(), 1);
        assert_eq!(
            relay::relay_trace(&copy, &[0x7d, 0x99], Some(1)),
            relay::TraceRelay::NotOurs,
            "the next entry is 0x42 0x22, not us"
        );
    }

    /// Gap 28: a full path array is a trace we cannot join, not one we
    /// truncate. Upstream's guard is `path_len < MAX_PATH_SIZE` on a 64-byte
    /// array (`Packet.h:49`, `Mesh.cpp:43`), so this is the boundary the code
    /// must respect: 62 SNRs appends a 63rd, 63 cannot.
    #[test]
    fn a_trace_is_not_appended_past_the_path_array() {
        let hops = vec![0x7du8; 64];
        // 63 SNRs is the widest count a 6-bit field spells; appending a 64th
        // would wrap `path_len` and a peer would read the wrong size/count.
        let full = trace_frame(&hops, &[0x20u8; 63], 0);
        assert_eq!(
            relay::relay_trace(&full, &[0x7d], Some(1)),
            relay::TraceRelay::PathFull
        );
        // 62 SNRs: room for ours, so the copy goes out with count 63.
        let room = trace_frame(&hops, &[0x20u8; 62], 0);
        let relay::TraceRelay::Reforward(copy) = relay::relay_trace(&room, &[0x7d], Some(1)) else {
            panic!("62 SNRs leaves room for ours");
        };
        assert_eq!(
            Frame::parse(&copy).expect("the copy parses").path_hops(),
            63
        );
    }

    /// Gap 13: the five payload types this module named but never framed. Each
    /// fixture is `Packet::writeTo` order — header, `path_len`, payload — and
    /// each answer is checked against the switch arm `Mesh::onRecvPacket` uses
    /// (`mc:src/Mesh.cpp:116-330`), never against our own reader.
    fn framed(pt: u8, payload: &[u8]) -> McFraming {
        let mut raw = vec![(pt << 2) | ROUTE_FLOOD, 0x00];
        raw.extend_from_slice(payload);
        Frame::parse(&raw).expect("a well-formed frame").framing()
    }

    #[test]
    fn an_ack_frames_the_crc_it_confirms() {
        assert_eq!(
            framed(PT_ACK, &0xDEAD_BEEFu32.to_le_bytes()),
            McFraming::Ack { crc: 0xDEAD_BEEF },
            "`memcpy(&ack_crc, ...)`, LE on the wire"
        );
        // Upstream refuses a shorter one as "incomplete ACK packet"
        // (`Mesh.cpp:117-120`) instead of reading a partial value.
        assert_eq!(
            framed(PT_ACK, &[0x01, 0x02, 0x03]),
            McFraming::TooShort { needs: 4 }
        );
    }

    #[test]
    fn a_multipart_frames_both_nibbles_and_its_inner_ack() {
        // 0x23: two remaining, type ACK — then the CRC it repeats.
        let mut p = vec![0x23u8];
        p.extend_from_slice(&7u32.to_le_bytes());
        assert_eq!(
            framed(PT_MULTIPART, &p),
            McFraming::Multipart {
                remaining: 2,
                inner: PT_ACK,
                ack_crc: Some(7),
            }
        );
        // A sub-type other than ACK carries no CRC to read: `:305` guards the
        // read on `type == PAYLOAD_TYPE_ACK`, and `PT_REQ` is 0x00 — a nibble
        // the packed byte can spell while carrying no CRC.
        assert_eq!(
            framed(PT_MULTIPART, &[0x20 | PT_REQ]),
            McFraming::Multipart {
                remaining: 2,
                inner: PT_REQ,
                ack_crc: None,
            }
        );
    }

    #[test]
    fn a_control_frames_its_sub_type_and_release_bit() {
        assert_eq!(
            framed(PT_CONTROL, &[0x89]),
            McFraming::Control {
                sub: 9,
                wants_release: true
            },
            "high bit set: a zero-hop control released to onControlDataRecv"
        );
        assert_eq!(
            framed(PT_CONTROL, &[0x09]),
            McFraming::Control {
                sub: 9,
                wants_release: false
            },
            "the bit without the sub-type: not a frame that asks for release"
        );
    }

    /// A TRACE's framing with a header path of `levels` bytes, which is the
    /// whole point of the view: those bytes are levels, not hops, and the hop
    /// list the originator wrote is in the payload (`mc:src/Mesh.cpp:48-56`).
    fn framed_trace(payload: &[u8], path_len_byte: u8, levels: &[u8]) -> McFraming {
        let mut raw = vec![(PT_TRACE << 2) | ROUTE_DIRECT, path_len_byte];
        raw.extend_from_slice(levels);
        raw.extend_from_slice(payload);
        Frame::parse(&raw).expect("a well-formed trace").framing()
    }

    /// `trace_tag | auth_code | flags | hop list` — the payload a `sendDirect`
    /// TRACE carries (`mc:src/Mesh.cpp:698-702`), unencrypted.
    fn trace_payload(flags: u8, hops: &[u8]) -> Vec<u8> {
        let mut p = 0xAABB_CCDD_u32.to_le_bytes().to_vec();
        p.extend_from_slice(&0x1122_3344_u32.to_le_bytes());
        p.push(flags);
        p.extend_from_slice(hops);
        p
    }

    #[test]
    fn a_trace_frames_its_header_and_level_count() {
        // Two hops listed, one relay already crossed: the hop list is not
        // exhausted, so this is neither our destination nor a complete trace.
        let p = trace_payload(0x00, &[0xB4, 0x35]);
        assert_eq!(
            framed_trace(&p, 0x01, &[-37i8 as u8]),
            McFraming::Trace {
                trace_tag: 0xAABB_CCDD,
                auth_code: 0x1122_3344,
                path_sz: 0,
                entry_bytes: 1,
                targets: 2,
                levels: 1,
                terminates: false,
            }
        );
        // Every listed hop has left a level behind: this is the arm firmware
        // reads as "TRACE has reached end of given path" (`:56`).
        assert_eq!(
            framed_trace(&p, 0x02, &[0x00, 0x00]),
            McFraming::Trace {
                trace_tag: 0xAABB_CCDD,
                auth_code: 0x1122_3344,
                path_sz: 0,
                entry_bytes: 1,
                targets: 2,
                levels: 2,
                terminates: true,
            }
        );
        // A wider mesh: the v1.11+ code 2 means four bytes an entry, and the
        // counts are entries, not bytes (`len / (1 << path_sz)`).
        let wide = trace_payload(0x02, &[1; 8]);
        assert_eq!(
            framed_trace(&wide, 0x41, &[0; 2]),
            McFraming::Trace {
                trace_tag: 0xAABB_CCDD,
                auth_code: 0x1122_3344,
                path_sz: 2,
                entry_bytes: 4,
                targets: 2,
                levels: 1,
                terminates: false,
            }
        );
        // Short by one byte of the nine a trace header needs.
        assert_eq!(framed(PT_TRACE, &p[..8]), McFraming::TooShort { needs: 9 });
    }

    #[test]
    fn group_data_frames_its_channel_and_stays_sealed() {
        assert_eq!(
            framed(PT_GRP_DATA, &[0x0B, 1, 2, 3, 4]),
            McFraming::GroupData {
                channel_hash: 0x0B,
                sealed_len: 4,
            },
            "framed, never opened: a type this build has no decoder for"
        );
        // A type nothing frames says so rather than guessing a shape.
        assert_eq!(framed(PT_ADVERT, &[0u8; 100]), McFraming::NotFramed);
    }

    /// Gap 29: a `DISCOVER_REQ` reads exactly as `MyMesh::onControlDataRecv`
    /// reads it (`MyMesh.cpp:789-800`) — sub-type on the high nibble, "prefix
    /// only" on bit 0, filter, tag, then an *optional* `since`.
    #[test]
    fn a_discover_request_frames_the_way_the_reference_repeater_reads_it() {
        // 0x80 | 1: DISCOVER_REQ asking for a prefix only.
        let mut p = vec![CTL_DISCOVER_REQ | 1, 1 << relay::ADV_TYPE_REPEATER];
        p.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        let req = parse_discover_req(&p).expect("a well-formed request");
        assert!(req.prefix_only, "bit 0 is the prefix-only ask");
        assert_eq!(req.filter, 1 << relay::ADV_TYPE_REPEATER);
        assert_eq!(req.tag, 0xDEAD_BEEF);
        assert_eq!(req.since, 0, "absent `since` is 0, not a guess");

        // The same request with a `since`: four more bytes make it required.
        p.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        assert_eq!(parse_discover_req(&p).unwrap().since, 0x1122_3344);

        // A full-key ask (no prefix bit) still frames the same way.
        let mut q = vec![CTL_DISCOVER_REQ, 0];
        q.extend_from_slice(&7u32.to_le_bytes());
        assert!(!parse_discover_req(&q).unwrap().prefix_only);

        // `payload_len >= 6` is firmware's own floor (`:791`).
        assert_eq!(
            parse_discover_req(&[CTL_DISCOVER_REQ, 0, 0, 0, 0]),
            Err(DiscoverRefusal::TooShort)
        );
        // Another CONTROL sub-type is not this frame.
        assert_eq!(
            parse_discover_req(&[CTL_DISCOVER_REQ | 0x40, 0, 0, 0, 0, 0]),
            Err(DiscoverRefusal::NotADiscoverReq)
        );
        assert_eq!(parse_discover_req(&[]), Err(DiscoverRefusal::TooShort));
    }

    /// Gap 29's reply: firmware's exact bytes, both sizes. `data[0]` is the
    /// sub-type OR'd with our node type, `data[1]` the level ×4, then the
    /// requester's tag (so several answers can be told apart), then the key.
    #[test]
    fn a_discover_reply_is_the_reference_repeaters_bytes() {
        let mut key = [0x11u8; PUB_KEY_SIZE];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8;
        }
        let mut req = DiscoverRequest {
            prefix_only: false,
            tag: 0x0BAD_F00D,
            since: 0,
            filter: 1 << relay::ADV_TYPE_REPEATER,
        };
        let full = discover_resp_payload(&req, -37, &key);
        assert_eq!(full[0], CTL_DISCOVER_RESP | relay::ADV_TYPE_REPEATER);
        assert_eq!(full[1], 0xDB, "the inbound level, quarter-dB, as an int8");
        assert_eq!(&full[2..6], &req.tag.to_le_bytes());
        assert_eq!(full.len(), 6 + PUB_KEY_SIZE);
        assert_eq!(&full[6..], &key[..], "the whole public key");

        // Prefix-only: the same frame cut to `6 + PREFIX_ONLY_KEY_SIZE`.
        req.prefix_only = true;
        let short = discover_resp_payload(&req, 12, &key);
        assert_eq!(short.len(), 6 + PREFIX_ONLY_KEY_SIZE);
        assert_eq!(&short[6..], &key[..PREFIX_ONLY_KEY_SIZE]);

        // A zero-hop frame: direct route, no path entries — never a flood.
        let frame = build_discover_resp(&req, 12, &key);
        let f = Frame::parse(&frame).expect("a parseable zero-hop frame");
        assert_eq!(f.payload_type(), PT_CONTROL);
        assert!(f.is_direct(), "zero-hop, not flooded: sendZeroHop's route");
        assert_eq!(f.path_hops(), 0, "`path_len` of zero means zero hop");
        assert_eq!(f.payload, &short[..]);
    }

    /// Gap 29's guard, ported from `:796`: the request must ask for our node
    /// type, and our identity must not be older than the requester's `since`.
    /// Both refusals matter — answering either way puts a redundant frame on a
    /// channel several nodes share.
    #[test]
    fn a_discover_request_is_answered_only_for_our_type_and_a_newer_identity() {
        let req = DiscoverRequest {
            prefix_only: false,
            tag: 1,
            since: 100,
            filter: 1 << relay::ADV_TYPE_REPEATER,
        };
        // Asked for repeaters and we changed after their `since`: answer.
        assert_eq!(
            should_answer_discover(&req, relay::ADV_TYPE_REPEATER, 100),
            Ok(())
        );
        // The filter names the wrong type: silence, not a wrong answer.
        assert_eq!(
            should_answer_discover(&req, relay::ADV_TYPE_CHAT, 200),
            Err(DiscoverRefusal::NotForRepeaters)
        );
        // No bit at all is not "every type" — it is nobody.
        let none = DiscoverRequest { filter: 0, ..req };
        assert_eq!(
            should_answer_discover(&none, relay::ADV_TYPE_REPEATER, 998),
            Err(DiscoverRefusal::NotForRepeaters)
        );
        // Our identity predates what they last heard: they already know us.
        assert_eq!(
            should_answer_discover(&req, relay::ADV_TYPE_REPEATER, 99),
            Err(DiscoverRefusal::Staler(99))
        );
    }
}

/// RX-side relay machinery: pure decision/analysis helpers for the daemon.
/// The actual MC retransmission layer stays deliberately disabled (see
/// AGENTS: flood-forward risk on live nets).
pub mod relay {
    use std::collections::VecDeque;

    use crate::Frame;

    /// Packet-hash dedup ring with a TTL: `check_and_record` returns true
    /// for a first (or TTL-expired) sighting. Keyed on
    /// [`crate::packet_hash`] (sha256(type||payload)[..8]).
    ///
    /// `ttl_s == 0` means **no expiry**: upstream's `wasSeen`/`markSeen`
    /// (`mc:src/Mesh.cpp:58-59,94-95,102-103,123-124`; the ring is
    /// `helpers/SimpleMeshTables.h`, 160 entries, no timestamp field at all)
    /// only forgets a hash when the ring wraps and evicts it. Zero is
    /// therefore the faithful default — do not re-add an unconditional
    /// expiry. A non-zero `ttl_s` is an operator choice and is honoured
    /// exactly; capacity eviction always applies either way.
    pub struct SeenRing {
        ring: VecDeque<([u8; 8], u64)>,
        cap: usize,
        ttl_s: u64,
    }

    impl SeenRing {
        pub fn new(cap: usize, ttl_s: u64) -> Self {
            Self {
                ring: VecDeque::with_capacity(cap),
                cap,
                ttl_s,
            }
        }

        pub fn check_and_record(&mut self, hash: [u8; 8], unix_now: u64) -> bool {
            let seen = self.ring.iter().any(|(h, at)| {
                *h == hash && (self.ttl_s == 0 || unix_now.saturating_sub(*at) <= self.ttl_s)
            });
            if seen {
                return false;
            }
            self.ring.push_back((hash, unix_now));
            while self.ring.len() > self.cap {
                self.ring.pop_front();
            }
            true
        }

        pub fn len(&self) -> usize {
            self.ring.len()
        }

        pub fn is_empty(&self) -> bool {
            self.ring.is_empty()
        }
    }

    /// Flood-loop guard: is our node-hash prefix already among the path
    /// entries? `path` holds `count * path_hash_size` bytes and `own` is
    /// the same-length prefix of our node hash — mirrors upstream
    /// `Identity::isHashMatch` over each entry (live flood relays are
    /// primarily suppressed by the packet-hash seen-table, [`SeenRing`]).
    pub fn flood_would_loop(path: &[u8], path_hash_size: usize, own: &[u8]) -> bool {
        if path_hash_size == 0 || own.len() < path_hash_size {
            return false;
        }
        let own = &own[..path_hash_size];
        path.chunks_exact(path_hash_size).any(|h| h == own)
    }

    /// `MAX_PATH_SIZE` (`mc:src/MeshCore.h:22`): MeshCore refuses to forward
    /// once the path bytes would exceed this (`Mesh::routeRecvPacket`). The
    /// constant lives at the crate root because `Frame::parse` enforces it too.
    pub use crate::MAX_PATH_BYTES;

    /// A relay's copy of a flood frame: `raw` with **our hash appended to the
    /// flood path and the hop count bumped**, exactly as
    /// `Mesh::routeRecvPacket` does ("append this node's hash to 'path'").
    ///
    /// Forwarding verbatim is wrong, not merely unfaithful: our hash is the
    /// only thing that tells the next repeater we already repeated this, so a
    /// verbatim copy re-floods around us behind [`flood_would_loop`]'s back.
    /// It also means every node upstream keeps seeing zero-hop copies of what
    /// we repeated.
    ///
    /// Our hash is truncated or, if MeshCore is built with a wider
    /// `PATH_HASH_SIZE` than ours, takes the leading bytes of it — like
    /// `Identity::copyHashTo`, which writes a prefix. Returns `None` when the
    /// frame is not a flood, the count field is full (63), or the path would
    /// pass [`MAX_PATH_BYTES`].
    pub fn append_path(raw: &[u8], hash_size: usize, own: &[u8]) -> Option<Vec<u8>> {
        let f = Frame::parse(raw)?;
        if !f.is_flood()
            || hash_size == 0
            || own.len() < hash_size
            || f.path_hash_size as usize != hash_size
        {
            return None;
        }
        let n = f.path_hops();
        if n >= 63 || (n + 1) * hash_size > MAX_PATH_BYTES {
            return None;
        }
        let mut out = Vec::with_capacity(raw.len() + hash_size);
        out.push(f.header);
        if let Some(t) = f.transport {
            out.extend_from_slice(&t[0].to_le_bytes());
            out.extend_from_slice(&t[1].to_le_bytes());
        }
        // path_len byte: ((size-1) << 6) | count — Packet.h `setPathHashCount`
        // keeps the size bits and rewrites only the low six.
        out.push((((hash_size - 1) as u8) << 6) | (n as u8 + 1));
        out.extend_from_slice(f.path);
        out.extend_from_slice(&own[..hash_size]);
        out.extend_from_slice(f.payload);
        Some(out)
    }

    /// [`append_path`] sized for a real repeater's output: our path hash, then
    /// a copy of `raw` carrying it. The frame's own `path_hash_size` decides
    /// how many bytes we append, so this works on MeshCore's 1-byte default
    /// (`PATH_HASH_SIZE 1`) as well as a 3-byte mesh — which is exactly why a
    /// configured hash must be longer than any mesh it may be armed on.
    pub fn forward_for_relay(raw: &[u8], own: &[u8]) -> Option<Vec<u8>> {
        let f = Frame::parse(raw)?;
        append_path(raw, f.path_hash_size as usize, own)
    }

    /// Rebuild `f`'s frame bytes with `new_path` substituted for its path —
    /// the rewrite an overhear stand-in needs (route around a silent next
    /// hop, `[retry] overhear`). Header, transport codes and payload travel
    /// verbatim; only the `path_len` byte's count and the path bytes change,
    /// at the frame's own hash size.
    ///
    /// Returns `None` when the new path does not fit: a count field is six
    /// bits (63 entries), and the bytes must stay within [`MAX_PATH_BYTES`],
    /// the same ceiling [`append_path`] enforces. A stand-in is never longer
    /// than the path it replaces, so this only refuses a caller that asked
    /// for more than MeshCore itself would carry.
    pub fn rewrite_path(f: &Frame<'_>, new_path: &[u8]) -> Option<Vec<u8>> {
        let hs = f.path_hash_size as usize;
        if hs == 0 || !new_path.len().is_multiple_of(hs) {
            return None;
        }
        let count = new_path.len() / hs;
        if count > 63 || count * hs > MAX_PATH_BYTES {
            return None;
        }
        let mut out = Vec::with_capacity(1 + 4 + 1 + new_path.len() + f.payload.len());
        out.push(f.header);
        if let Some(t) = f.transport {
            out.extend_from_slice(&t[0].to_le_bytes());
            out.extend_from_slice(&t[1].to_le_bytes());
        }
        // path_len byte: ((size-1) << 6) | count — the same encoding
        // `Frame::path_len_byte` reads back.
        out.push((((hs - 1) as u8) << 6) | count as u8);
        out.extend_from_slice(new_path);
        out.extend_from_slice(f.payload);
        Some(out)
    }

    /// What a repeater's copy of a **direct-routed TRACE** carries
    /// (`mc:src/Mesh.cpp:42-68`, audit gap 28).
    ///
    /// This is not the flood stamp. A TRACE appends an **SNR, not a hash**
    /// (`:61` — "append SNR (Not hash!)"), because a trace's `path` is the level
    /// list its destination reads back, not an identity list. It is also not
    /// `sendDirect`'s layout (`:698-706` appends to the *payload* and zeroes
    /// `path_len`): that is the originator's job. A relay appends to `path[]` in
    /// place, keeping the `path_len` slot and moving only its count.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TraceRelay {
        /// Our copy, ready to transmit.
        Reforward(Vec<u8>),
        /// Our hash is not in the collected path: the trace does not run through
        /// us, and a repeater that answers anyway invents a hop.
        NotOurs,
        /// `offset >= len`: the trace's hop list is exhausted, so it has reached
        /// the node it was aimed at (`Mesh.cpp:56`, which calls `onTraceRecv`).
        /// A repeater has nothing to append and the protocol has **no trace
        /// reply**, so this is not a frame to transmit — only one to record.
        Terminates,
        /// Parsed, but too short for `trace_tag | auth_code | flags`.
        TooShort,
        /// The collected path is already at `MAX_PATH_SIZE` (64, `Packet.h:49`).
        /// Upstream's guard is `path_len < MAX_PATH_SIZE` (`:43`) — a full array
        /// is a trace we cannot join, never one we truncate.
        PathFull,
    }

    impl<'a> Frame<'a> {
        /// The trace's own hop list — the bytes the originator appended to the
        /// **payload** (`sendDirect` for TRACE, `mc:src/Mesh.cpp:698-702`),
        /// starting after `trace_tag(4) | auth_code(4) | flags(1)`. The header
        /// `path` does **not** hold these hashes: a relay appends its
        /// quarter-dB SNR there (`:61`), one byte per hop already crossed.
        ///
        /// Each entry is `1 << (flags & 3)` bytes wide, so a caller that names a
        /// hop has to read the width from `flags` before slicing.
        pub fn trace_hops(&self) -> Option<&'a [u8]> {
            self.payload.get(9..)
        }

        /// Byte width of one [`Self::trace_hops`] entry: `1 << path_sz`, the
        /// v1.11+ 2-bit code in the flags byte (`Mesh.cpp:52`).
        pub fn trace_entry_size(&self) -> usize {
            1 << (self.payload.get(8).copied().unwrap_or(0) & 0x03) as usize
        }

        /// Whether this TRACE has collected every hop its originator listed,
        /// which is how MeshCore recognises **its own destination**: the arm at
        /// `mc:src/Mesh.cpp:56` tests `offset >= len` and calls `onTraceRecv()`.
        /// A repeater's override of that hook is empty, so stock firmware does
        /// nothing here — which is why this daemon records the frame and puts
        /// **nothing** on air (there is no reply frame in the protocol to send).
        pub fn trace_terminates(&self) -> bool {
            if self.payload_type() != crate::PT_TRACE || !self.is_direct() {
                return false;
            }
            match self.trace_hops() {
                // A payload shorter than the nine bytes a trace header needs:
                // upstream logs "incomplete" and drops the frame at the same
                // point, so this is not a destination. A nine-byte payload —
                // an empty hop list — *is*: `offset >= len` with len 0.
                None => false,
                Some(h) => self.path_hops() * self.trace_entry_size() >= h.len(),
            }
        }
    }

    /// Relay a direct-routed TRACE the way a MeshCore repeater does
    /// (`mc:src/Mesh.cpp:42-68`) — and the rule is **positional**, not a scan.
    ///
    /// The originator stores the hop list at the end of the **payload** and
    /// starts with `path_len = 0`. Each relay that is the next hop appends its
    /// SNR to the **header path** and retransmits, so on a copy with `n` SNRs
    /// collected, the next expected hop is `payload[9 + n << path_sz]`
    /// (`:53-58`). A trace whose next entry is a different node is not ours to
    /// relay, and once `offset >= len` the trace has reached the end of its
    /// list — the destination arm; stock repeater firmware's `onTraceRecv` is a
    /// no-op (`MyMesh.cpp`'s override is empty), so we do not resurrect it.
    ///
    /// `own` is our path hash — the same public-key prefix `[mc_relay]
    /// path_hash` derives — and `snr4` is the measured level in quarter-dB,
    /// the encoding `pkt->getSNR()*4` produces (`Packet.h:92`). An
    /// **unmeasurable** level returns [`TraceRelay::NotOurs`]: there is no byte
    /// to append, and writing a fabricated one would put a level on the
    /// destination's trace that nobody measured.
    ///
    /// The transmit delay is the caller's. Upstream asks
    /// `getDirectRetransmitDelay`, whose base returns **0** but whose shipped
    /// builds override as `airtime × direct_tx_delay_factor` rolled over
    /// `nextInt(0, 5t+1)` (`mc:examples/simple_repeater/MyMesh.cpp:551-554`).
    pub fn relay_trace(raw: &[u8], own: &[u8], snr4: Option<i8>) -> TraceRelay {
        let Some(f) = Frame::parse(raw) else {
            return TraceRelay::NotOurs;
        };
        // Upstream only reaches the TRACE arm for `isRouteDirect()`, and
        // `sendFlood` refuses TRACE outright (`mc:src/Mesh.cpp:638-641`), so a
        // flood TRACE is not ours to relay.
        if f.payload_type() != crate::PT_TRACE || !f.is_direct() {
            return TraceRelay::NotOurs;
        }
        // trace_tag(4) | auth_code(4) | flags(1), then the hop list.
        let Some(hops) = f.trace_hops() else {
            return TraceRelay::TooShort;
        };
        let path_sz = (f.payload[8] & 0x03) as usize; // v1.11+: 2 bits, entry = 1 << code
        let entry = 1usize << path_sz;
        let passed = f.path_hops();
        let offset = passed * entry;
        // `offset >= len`: the trace has reached the end of its given hop list
        // (`Mesh.cpp:56` — the destination's arm). A repeater has no
        // `onTraceRecv` to run and nothing to append, so it is named, not
        // relayed. Same condition as [`Frame::trace_terminates`], one arithmetic.
        if offset >= hops.len() {
            return TraceRelay::Terminates;
        }
        if own.len() < entry || hops.len() - offset < entry {
            return TraceRelay::NotOurs;
        }
        if hops[offset..offset + entry] != own[..entry] {
            return TraceRelay::NotOurs; // the next hop is another node
        }
        let Some(q4) = snr4 else {
            return TraceRelay::NotOurs;
        };
        // 63 entries is the last count a 6-bit field can spell (`path_len & 63`),
        // and the array is 64 bytes — so the limit to hold is
        // `path_hops() + 1 > 63`, not the array's length. Wrapping the count
        // instead writes `path_len` 0x40, which a peer reads as size 2 / count 0:
        // a trace that silently loses every hop.
        if passed + 1 > 63 || f.path.len() + 1 > MAX_PATH_BYTES {
            return TraceRelay::PathFull;
        }
        let mut out = Vec::with_capacity(raw.len() + 1);
        out.push(f.header);
        if let Some(t) = f.transport {
            out.extend_from_slice(&t[0].to_le_bytes());
            out.extend_from_slice(&t[1].to_le_bytes());
        }
        // `path[path_len++] = (int8_t)(getSNR()*4)`: appended after the SNRs
        // already there, with the size bits kept and only the count moved. The
        // payload (tag | auth | flags | hop list) travels verbatim.
        out.push(((f.path_hash_size - 1) << 6) | (passed as u8 + 1));
        out.extend_from_slice(f.path);
        out.push(q4 as u8);
        out.extend_from_slice(f.payload);
        TraceRelay::Reforward(out)
    }

    /// MeshCore node ids are a prefix of the advertiser's public key
    /// (`Identity::copyHashTo`: "hash is just prefix of pub_key"); clients
    /// show six hex digits, so that is what we display.
    pub const NODE_ID_LEN: usize = 3;

    /// `PAYLOAD_TYPE_ADVERT` layout, from MeshCore's own TX and RX code
    /// (`Mesh::createAdvert` / `Mesh::onRecvPacket`): the sender's identity
    /// comes first, the human-readable advert data comes last. Parsing the
    /// payload from byte 0 reads the public key as the flags byte, which
    /// yields a bogus type and no name.
    ///
    /// ```text
    /// [0..32)   sender pub_key   (PUB_KEY_SIZE)
    /// [32..36)  emit timestamp   (u32 LE)
    /// [36..100) Ed25519 signature (SIGNATURE_SIZE)
    /// [100..)   app_data         (AdvertDataBuilder, max 32 bytes)
    /// ```
    pub const ADVERT_TS_OFF: usize = 32;
    pub const ADVERT_SIG_OFF: usize = 36;
    pub const ADVERT_DATA_OFF: usize = ADVERT_SIG_OFF + 64;
    /// `MAX_ADVERT_DATA_SIZE`: MeshCore clamps app_data to this before use.
    pub const MAX_ADVERT_DATA_SIZE: usize = 32;

    /// A parsed advert. [`Advert::node_id`] is the advertiser's identity.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Advert {
        pub pubkey: [u8; 32],
        pub timestamp: u32,
        pub adv_type: u8,
        pub name: Option<String>,
        pub lat: Option<i32>,
        pub lon: Option<i32>,
    }

    impl Advert {
        /// The six hex digits a MeshCore client shows for this node.
        pub fn node_id(&self) -> String {
            self.pubkey[..NODE_ID_LEN]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        }
    }

    /// The flags-prefixed `app_data` body of an advert: type, optional
    /// lat/lon (deg*1e6 i32 LE), optional feature u16s, name in the remainder
    /// (mirrors `AdvertDataParser`).
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct AdvertData {
        pub adv_type: u8,
        pub name: Option<String>,
        pub lat: Option<i32>,
        pub lon: Option<i32>,
    }

    /// Parse a whole `PAYLOAD_TYPE_ADVERT` payload. Parsing is parsing: the
    /// signature is **not** checked here, so name and position are claims, not
    /// proof. The forward/no-forward question — does this payload carry a
    /// signature its own public key accepts — is [`advert_signature_ok`],
    /// which is what MeshCore itself answers before it stores or repeats an
    /// advert (`Mesh::onRecvPacket` verifies, then calls `onAdvertRecv` *and*
    /// `routeRecvPacket`).
    pub fn parse_advert(payload: &[u8]) -> Option<Advert> {
        if payload.len() < ADVERT_DATA_OFF {
            return None; // MeshCore: "incomplete advertisement packet"
        }
        let mut pubkey = [0u8; 32];
        pubkey.copy_from_slice(&payload[..32]);
        let timestamp =
            u32::from_le_bytes(payload[ADVERT_TS_OFF..ADVERT_TS_OFF + 4].try_into().ok()?);
        let end = (ADVERT_DATA_OFF + MAX_ADVERT_DATA_SIZE).min(payload.len());
        let d = parse_advert_data(&payload[ADVERT_DATA_OFF..end])?;
        Some(Advert {
            pubkey,
            timestamp,
            adv_type: d.adv_type,
            name: d.name,
            lat: d.lat,
            lon: d.lon,
        })
    }

    /// Does this ADVERT payload carry a signature its own public key accepts?
    ///
    /// The question MeshCore answers before it repeats an advert:
    /// `Mesh::onRecvPacket` builds `message = pub_key || ts || app_data`
    /// (`mc:src/Mesh.cpp:274-280`), verifies it with the sender's own key, and
    /// only on success calls `onAdvertRecv` *and* `routeRecvPacket`
    /// (`:282-285`); a forged signature is logged and dropped (`:286-288`).
    /// A `false` here means "do not put this on air".
    ///
    /// Total: a short payload, an unparseable app_data, or a bad signature all
    /// answer `false`. The signed buffer is `pub_key || ts || app_data` with
    /// app_data clamped to `MAX_ADVERT_DATA_SIZE` — exactly the bytes
    /// [`parse_advert`] reads, and exactly what `Mesh::createAdvert` signed
    /// (`mc:src/Mesh.cpp:427-435`), so a genuine advert verifies; the live
    /// Corruptedstack capture is the fixture that pins it. (Upstream verifies
    /// over the raw app_data bytes even if they do not parse as AdvertData;
    /// this gate is at least as strict, and a real advert always parses — a
    /// name is mandatory upstream — so the extra refusal cannot drop one.)
    pub fn advert_signature_ok(payload: &[u8]) -> bool {
        let Some(a) = parse_advert(payload) else {
            return false;
        };
        // SIGNATURE_SIZE: the fixed 64-byte field between ts and app_data.
        let Some(sig) = payload.get(ADVERT_SIG_OFF..ADVERT_SIG_OFF + 64) else {
            return false;
        };
        let end = (ADVERT_DATA_OFF + MAX_ADVERT_DATA_SIZE).min(payload.len());
        crate::identity::verify(&a.pubkey, a.timestamp, &payload[ADVERT_DATA_OFF..end], sig)
    }

    pub const ADV_TYPE_CHAT: u8 = 1;
    pub const ADV_TYPE_REPEATER: u8 = 2;
    pub const ADV_TYPE_ROOM: u8 = 3;
    pub const ADV_TYPE_SENSOR: u8 = 4;

    /// Human name for the low 4 bits of the advert flags byte.
    pub fn adv_type_name(t: u8) -> &'static str {
        match t {
            ADV_TYPE_CHAT => "chat",
            ADV_TYPE_REPEATER => "repeater",
            ADV_TYPE_ROOM => "room",
            ADV_TYPE_SENSOR => "sensor",
            _ => "none",
        }
    }

    // `pub(crate)` because [`crate::identity`] has to *set* these when it
    // builds an advert, not just read them back.
    pub(crate) const ADV_LATLON_MASK: u8 = 0x10;
    pub(crate) const ADV_FEAT1_MASK: u8 = 0x20;
    pub(crate) const ADV_FEAT2_MASK: u8 = 0x40;
    pub(crate) const ADV_NAME_MASK: u8 = 0x80;

    pub fn parse_advert_data(blob: &[u8]) -> Option<AdvertData> {
        let (&flags, rest) = blob.split_first()?;
        let mut i = 0usize;
        let (lat, lon) = if flags & ADV_LATLON_MASK != 0 {
            let lat = i32::from_le_bytes(rest.get(i..i + 4)?.try_into().ok()?);
            let lon = i32::from_le_bytes(rest.get(i + 4..i + 8)?.try_into().ok()?);
            i += 8;
            (Some(lat), Some(lon))
        } else {
            (None, None)
        };
        for (mask, size) in [(ADV_FEAT1_MASK, 2usize), (ADV_FEAT2_MASK, 2usize)] {
            if flags & mask != 0 {
                i += size; // extras unused for RX logging
            }
        }
        if blob.len() < 1 + i {
            return None;
        }
        let name = if flags & ADV_NAME_MASK != 0 {
            let raw = rest.get(i..)?;
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            let s = String::from_utf8_lossy(&raw[..end]).trim().to_string();
            (!s.is_empty()).then_some(s)
        } else {
            None
        };
        Some(AdvertData {
            adv_type: flags & 0x0F,
            name,
            lat,
            lon,
        })
    }

    /// Build a `PAYLOAD_TYPE_ADVERT` payload the way MeshCore's
    /// `Mesh::createAdvert` does — **with the signature field left zero**, so
    /// this is a fixture/parse helper only. A real node Ed25519-verifies that
    /// field *before* it acts on the advert and before it forwards it
    /// (`Mesh::onRecvPacket`), so an unsigned advert is not a quieter
    /// announcement, it is a packet every node silently drops. To go on air,
    /// use [`crate::identity::Keys::advert`].
    pub fn build_advert(pubkey: [u8; 32], timestamp: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(ADVERT_DATA_OFF + data.len());
        out.extend_from_slice(&pubkey);
        out.extend_from_slice(&timestamp.to_le_bytes());
        out.resize(ADVERT_DATA_OFF, 0);
        out.extend_from_slice(data);
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::{
            build_flood_frame, packet_hash, PT_GRP_TXT, PT_TXT_MSG, ROUTE_DIRECT, ROUTE_FLOOD,
        };

        fn unhex(s: &str) -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        }

        #[test]
        fn advert_layout_is_pubkey_ts_sig_then_data() {
            // MeshCore's own layout: identity first, advert data last.
            let mut pubkey = [0u8; 32];
            pubkey[0] = 0xDD;
            pubkey[1] = 0x51;
            pubkey[2] = 0xED;
            pubkey[3] = 0x7F;
            let mut data = vec![0x91u8]; // type chat + latlon (0x10) + name (0x80)
            data.extend_from_slice(&37_123_456i32.to_le_bytes());
            data.extend_from_slice(&(-122_123_456i32).to_le_bytes());
            data.extend_from_slice(b"corruptedstack");
            let blob = build_advert(pubkey, 1_795_572_832, &data);
            assert_eq!(blob.len(), ADVERT_DATA_OFF + data.len());

            let a = parse_advert(&blob).expect("advert");
            assert_eq!(a.node_id(), "dd51ed", "id = prefix of the pub key");
            assert_eq!(a.timestamp, 1_795_572_832);
            assert_eq!(a.adv_type, ADV_TYPE_CHAT);
            assert_eq!(a.name.as_deref(), Some("corruptedstack"));
            assert_eq!(a.lat, Some(37_123_456));
            assert_eq!(a.lon, Some(-122_123_456));

            // Regression: reading this payload from byte 0 saw pubkey[0] as
            // the flags byte, which is what the bench hit live — a bogus type
            // ("repeater" there, 13 here) and no name or position.
            let wrong = parse_advert_data(&blob).unwrap();
            assert_eq!(wrong.adv_type, 0xDD & 0x0F);
            assert_ne!(wrong.name.as_deref(), Some("corruptedstack"));
            assert_ne!(wrong.lat, Some(37_123_456));
        }

        /// The captured pair that grades our forwarding against shipped
        /// firmware: one group text heard three times on the live net
        /// (`examples/airframes-live.hexl`) — the sender's zero-hop frame, then
        /// Corruptedstack Rep's copy, then Deadc0de's. Rebuilding either copy
        /// from the original must be byte-for-byte identical, or the net is
        /// counting *their* repeats and not ours.
        fn live_group_text_triplet() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            (
                unhex(
                    "15004dbb5b2b3d87b6c3e0a20e3b55135c26537f558cfba3446769b0\
                       5c4151bcda7f467e3f3baac1792317ab7376e3d927c6b6614d",
                ),
                unhex(
                    "1501b44dbb5b2b3d87b6c3e0a20e3b55135c26537f558cfba3446769b\
                       05c4151bcda7f467e3f3baac1792317ab7376e3d927c6b6614d",
                ),
                unhex(
                    "1501354dbb5b2b3d87b6c3e0a20e3b55135c26537f558cfba3446769b\
                       05c4151bcda7f467e3f3baac1792317ab7376e3d927c6b6614d",
                ),
            )
        }

        #[test]
        fn our_forward_is_byte_identical_to_a_captured_repeater_copy() {
            let (orig, by_b4, by_35) = live_group_text_triplet();
            assert_eq!(by_b4.len(), orig.len() + 1);
            assert_eq!(by_35.len(), orig.len() + 1);

            // 0xb4 and 0x35 are those repeaters' *own* hashes — and they are
            // each one's public-key prefix, because `Identity::copyHashTo`
            // copies a prefix of `pub_key` (node `b40142` stamps `0xb4`, which
            // is why its copy is recognisable as `b40142`).
            for (hash, real) in [([0xB4u8; 3], &by_b4), ([0x35u8; 3], &by_35)] {
                let ours = forward_for_relay(&orig, &hash).expect("a flood we can forward");
                assert_eq!(
                    ours, *real,
                    "our copy of the captured frame must match the one that went on air"
                );
            }

            // And the pair is self-consistent the other way: stamping the
            // original with a hash neither repeater used changes *only* that
            // byte, so a peer's dedup (type+payload hash, path excluded) sees
            // all three as the same packet — which is what makes a repeat a
            // *count* and not a second message.
            let ours = forward_for_relay(&orig, &[0x7D, 0, 0]).unwrap();
            assert_eq!(ours.len(), orig.len() + 1);
            assert_eq!(
                &ours[3..],
                &by_35[3..],
                "same path byte, everything else identical"
            );
            let hash_of = |raw: &[u8]| {
                let f = Frame::parse(raw).unwrap();
                packet_hash(f.payload_type(), f.payload)
            };
            assert_eq!(hash_of(&orig), hash_of(&ours), "same packet hash");
            assert_eq!(hash_of(&by_b4), hash_of(&ours));
        }

        #[test]
        fn a_repeater_stamps_its_own_public_key_prefix() {
            // `Mesh::routeRecvPacket` appends `self_id.copyHashTo(...)` and
            // `Identity::copyHashTo` is `memcpy(dest, pub_key, len)`, so a
            // repeater's flood-path byte IS its node id's first byte. Anything
            // else is anonymous: `Identity::isHashMatch` compares a path entry
            // against `pub_key`, so a hash that is not our prefix matches no
            // identity, and a peer listing "repeated by" cannot name us.
            //
            // The live corroboration is the triplet above: `b40142`'s advert
            // pubkey starts `b4 01 42` and its copy of that group text carries
            // path byte `0xb4`.
            let (orig, by_b4, _) = live_group_text_triplet();
            let advert = parse_advert(&unhex(
                "b40142eeddfc48b5cc5f55407c10fa0602245ac8d49a2dc1098826f9e5a5\
                 e3503ab0066baf6d73607d0f2cefb08133a6701ae921f5beb84199bb4094\
                 e4c4501d4c807d6b40740084b73439f83f9ed90273cc717b7f14f9dc65a0\
                 baa2859ff0b1ec62450a926a3e6e023e238ffbf09fa68a20436f72727570\
                 746564737461636b20526570",
            ))
            .expect("the captured advert");
            assert_eq!(advert.node_id(), "b40142");
            let stamped = forward_for_relay(&orig, &[0u8; 3]).unwrap();
            assert_ne!(stamped, by_b4, "a zero hash is not what b40142 sends");
            assert_eq!(
                by_b4[2], advert.pubkey[0],
                "the path byte is the repeater's public-key prefix, i.e. its node id"
            );
        }

        #[test]
        fn advert_bounds() {
            // pubkey + timestamp + signature, no advert data at all.
            assert!(parse_advert(&[0u8; 99]).is_none());
            assert!(parse_advert(&[]).is_none());
            assert!(parse_advert(&build_advert([0x11; 32], 7, &[])).is_none());

            // app_data past MAX_ADVERT_DATA_SIZE is clamped, as upstream does.
            let long = build_advert([0x22; 32], 7, &[0x01; 64]);
            let a = parse_advert(&long).expect("clamped advert");
            assert_eq!(a.adv_type, ADV_TYPE_CHAT);
            assert_eq!(a.node_id(), "222222");
        }

        #[test]
        fn seen_ring_dedups_within_ttl() {
            let mut r = SeenRing::new(4, 600);
            let h1 = [1u8, 2, 3, 4, 5, 6, 7, 8];
            assert!(r.check_and_record(h1, 1000));
            assert!(!r.check_and_record(h1, 1300));
            assert!(r.check_and_record(h1, 999_999_000)); // TTL expired
            assert_eq!(r.len(), 2);
        }

        #[test]
        fn seen_ring_caps() {
            let mut r = SeenRing::new(2, 600);
            for i in 0..6u64 {
                r.check_and_record([i as u8; 8], 1000 + i);
            }
            assert_eq!(r.len(), 2);
        }

        #[test]
        fn relay_copy_appends_our_path_hash() {
            // A real repeater stamps its own hash into the flood path
            // (Mesh::routeRecvPacket). MeshCore's default mesh uses 1-byte
            // hashes, so a 3-byte configured hash contributes its first byte.
            let raw = build_flood_frame(PT_GRP_TXT, b"hello");
            let own = [0xA1u8, 0xB2, 0xC3];
            let out = forward_for_relay(&raw, &own).unwrap();
            let f = Frame::parse(&out).unwrap();
            assert_eq!(f.path_hops(), 1);
            assert_eq!(f.path, &[0xA1]);
            assert_eq!(f.payload, b"hello", "the payload is not touched");
            assert_eq!(f.header, raw[0], "same route type and payload type");
            // Repeating our own copy is now detectable as a loop.
            assert!(flood_would_loop(f.path, f.path_hash_size as usize, &own));
            // A wider mesh uses more of the hash.
            let mut two = vec![(PT_GRP_TXT << 2) | ROUTE_FLOOD, (1 << 6) | 1, 0x34, 0xAA];
            two.extend_from_slice(b"hi");
            let out = forward_for_relay(&two, &own).unwrap();
            let f = Frame::parse(&out).unwrap();
            assert_eq!(f.path, &[0x34, 0xAA, 0xA1, 0xB2]);
            assert_eq!(f.path_hash_size, 2);
            assert_eq!(f.path_hops(), 2);
        }

        #[test]
        fn relay_copy_refuses_frames_it_cannot_stamp() {
            let own = [0xA1u8, 0xB2, 0xC3];
            // Not a flood: direct/transport-direct frames are not ours to repeat.
            let direct = [(PT_GRP_TXT << 2) | ROUTE_DIRECT, 0x00, b'x'];
            assert!(append_path(&direct, 1, &own).is_none());
            assert!(forward_for_relay(&direct, &own).is_none());
            // No hash to stamp with.
            assert!(forward_for_relay(&build_flood_frame(PT_GRP_TXT, b"x"), &[]).is_none());
            // Path field full at 63 entries.
            let mut full = vec![(PT_GRP_TXT << 2) | ROUTE_FLOOD, 63];
            full.extend_from_slice(&[0x99u8; 63]);
            full.extend_from_slice(b"x");
            assert!(forward_for_relay(&full, &own).is_none());
            // MAX_PATH_SIZE: 3-byte hashes (mode 2) at 22 entries = 66 bytes.
            // (It used to be a 4-byte-hash fixture, (3<<6)|16 — mode 3, which
            // `Frame::parse` now refuses outright, so the cap below was no
            // longer the thing under test.)
            let mut wide = vec![(PT_GRP_TXT << 2) | ROUTE_FLOOD, (2 << 6) | 22];
            wide.extend_from_slice(&[0x99u8; 66]);
            wide.extend_from_slice(b"x");
            assert!(forward_for_relay(&wide, &own).is_none());
        }

        #[test]
        fn rewrite_path_swaps_the_path_and_keeps_everything_else() {
            // A 2-byte-hash direct frame: N1, N2, then the payload.
            let mut raw = vec![(PT_TXT_MSG << 2) | ROUTE_DIRECT, (1 << 6) | 2];
            raw.extend_from_slice(&[0xA0, 0xA1, 0xB0, 0xB1]);
            raw.extend_from_slice(b"direct text");
            let f = Frame::parse(&raw).unwrap();
            // Stand in with only N2 left: the frame re-parses with the new
            // path, the same header, and the payload byte for byte.
            let out = rewrite_path(&f, &[0xB0, 0xB1]).unwrap();
            let g = Frame::parse(&out).unwrap();
            assert_eq!(g.path, &[0xB0, 0xB1]);
            assert_eq!(g.path_hops(), 1);
            assert_eq!(g.path_hash_size, 2);
            assert_eq!(g.header, f.header);
            assert_eq!(g.payload, f.payload);
            // A shorter path is fine; the dedup hash excludes the path for
            // every type but TRACE, so the stand-in and the original share it.
            assert_eq!(g.dedup_hash(), f.dedup_hash());
            // Empty path (the next hop is the destination) is legal.
            let out = rewrite_path(&f, &[]).unwrap();
            assert_eq!(Frame::parse(&out).unwrap().path_hops(), 0);
            // Refusals: a partial entry, too many bytes for MAX_PATH_BYTES,
            // and a count field past six bits.
            assert!(rewrite_path(&f, &[0xB0]).is_none(), "a partial entry");
            let wide = vec![0x99u8; 66]; // 22 entries of 3 bytes = 66 B > 64
            let wide_raw = {
                let mut v = vec![(PT_TXT_MSG << 2) | ROUTE_DIRECT, (2 << 6) | 1];
                v.extend_from_slice(&[0xA0, 0xA1, 0xA2]);
                v.extend_from_slice(b"p");
                v
            };
            let wide_f = Frame::parse(&wide_raw).unwrap();
            assert!(rewrite_path(&wide_f, &wide).is_none(), "66 path bytes");
            let many = vec![0x99u8; 64]; // 64 entries of 1 byte: over the count field
            let fo_raw = {
                let mut v = vec![(PT_TXT_MSG << 2) | ROUTE_DIRECT, 0x05];
                v.extend_from_slice(&[0u8; 5]);
                v.extend_from_slice(b"p");
                v
            };
            let fo = Frame::parse(&fo_raw).unwrap();
            assert!(rewrite_path(&fo, &many).is_none());
        }

        #[test]
        fn flood_loop_detects_own_hash() {
            assert!(flood_would_loop(&[0xAA, 0xBB], 1, &[0xAA]));
            assert!(!flood_would_loop(&[0xAA, 0xBB], 1, &[0xCC]));
            // 2-byte path hashes: whole-entry prefix compare
            assert!(flood_would_loop(
                &[0x34, 0xAA, 0x12, 0xBB],
                2,
                &[0x12, 0xBB]
            ));
            assert!(!flood_would_loop(
                &[0x34, 0xAA, 0x12, 0xBB],
                2,
                &[0xAA, 0xBB]
            ));
            assert!(!flood_would_loop(&[], 1, &[0xAA]));
            assert!(!flood_would_loop(&[0xAA], 0, &[0xAA])); // size byte: no match
            assert!(!flood_would_loop(&[0xAA, 0xBB], 2, &[0xAA])); // own len mismatch
        }

        #[test]
        fn parses_advert_blob() {
            // These are the flags-prefixed `app_data` bodies; the whole
            // advert payload (pubkey/timestamp/signature in front of them) is
            // covered by `advert_layout_is_pubkey_ts_sig_then_data`.
            // chat advert with name only: flags = 0x81, name "n1"
            let a = parse_advert_data(&[0x81, b'n', b'1']).unwrap();
            assert_eq!(a.adv_type, ADV_TYPE_CHAT);
            assert_eq!(a.name.as_deref(), Some("n1"));
            // repeater advert with lat/lon + zero-terminated name
            let mut blob = vec![ADV_TYPE_REPEATER | ADV_LATLON_MASK | ADV_NAME_MASK];
            blob.extend_from_slice(&123_456_789i32.to_le_bytes());
            blob.extend_from_slice(&(-98_765_432i32).to_le_bytes());
            blob.extend_from_slice(b"relay\0");
            let a = parse_advert_data(&blob).unwrap();
            assert_eq!(a.adv_type, ADV_TYPE_REPEATER);
            assert_eq!(a.name.as_deref(), Some("relay"));
            assert_eq!(a.lat, Some(123_456_789));
            assert_eq!(a.lon, Some(-98_765_432));
            assert!(parse_advert_data(&[0x11, 1, 2, 3]).is_none()); // latlon truncated
        }

        /// The live Corruptedstack Rep advert *payload* (frame header stripped)
        /// — the same capture `a_repeater_stamps_its_own_public_key_prefix`
        /// above and `crate::identity`'s `verifies_a_real_meshcore_advert_signature`
        /// use. Real firmware output, not ours.
        const LIVE_ADVERT_PAYLOAD: &str = "b40142eeddfc48b5cc5f55407c10fa060224\
             5ac8d49a2dc1098826f9e5a5e3503ab0066baf6d73607d0f2cefb08133a6701ae\
             921f5beb84199bb4094e4c4501d4c807d6b40740084b73439f83f9ed90273cc717\
             b7f14f9dc65a0baa2859ff0b1ec62450a926a3e6e023e238ffbf09fa68a20436f7\
             2727570746564737461636b20526570";

        /// Gap 3: the gate the daemon must run before it repeats an advert.
        /// A genuine captured advert passes; any tampering, truncation or
        /// zero signature fails — `false` means "do not put this on air".
        #[test]
        fn advert_signature_gate_accepts_genuine_and_refuses_forged() {
            let payload = unhex(LIVE_ADVERT_PAYLOAD);
            assert!(advert_signature_ok(&payload), "the live advert must verify");

            let mut bad_sig = payload.clone();
            bad_sig[ADVERT_SIG_OFF] ^= 0x01;
            assert!(
                !advert_signature_ok(&bad_sig),
                "one signature bit must fail"
            );

            let mut bad_data = payload.clone();
            let last = bad_data.len() - 1; // the name's final byte, "p"
            bad_data[last] ^= 0x01;
            assert!(
                !advert_signature_ok(&bad_data),
                "one app_data bit must fail"
            );

            assert!(
                !advert_signature_ok(&payload[..ADVERT_DATA_OFF - 1]),
                "truncated"
            );
            assert!(!advert_signature_ok(&[]), "empty");
            // The zero-signature fixture `build_advert` makes is not an advert.
            let unsigned = build_advert([0x42; 32], 1_795_600_000, &[0x82, b'r']);
            assert!(!advert_signature_ok(&unsigned), "zero signature must fail");
        }

        #[test]
        fn advert_signature_gate_accepts_our_own_signed_advert() {
            let keys = crate::identity::Keys::from_seed([7u8; 32]);
            let data = crate::identity::advert_data("rustrepeater", true).unwrap();
            let blob = keys.advert(1_795_600_000, &data);
            assert!(advert_signature_ok(&blob), "our signed advert must verify");
        }

        /// Gap 18: `ttl_s = 0` is upstream's timestamp-less ring — a hash stays
        /// a dupe until eviction, however far the clock runs. A non-zero TTL is
        /// still honoured, and the capacity cap still applies at zero.
        #[test]
        fn seen_ring_zero_ttl_never_expires_but_still_evicts() {
            let mut never = SeenRing::new(4, 0);
            let h = [9u8; 8];
            assert!(never.check_and_record(h, 1_000));
            assert!(
                !never.check_and_record(h, 1_000 + 10_000),
                "ttl 0: a dupe an hour later is still a dupe"
            );
            assert!(!never.check_and_record(h, u64::MAX), "and at any stamp");

            let mut windowed = SeenRing::new(4, 600);
            assert!(windowed.check_and_record(h, 1_000));
            assert!(!windowed.check_and_record(h, 1_300), "inside the window");
            assert!(
                windowed.check_and_record(h, 1_000 + 10_000),
                "a 600 s TTL still expires"
            );

            let mut small = SeenRing::new(2, 0);
            assert!(small.check_and_record([1u8; 8], 0));
            assert!(small.check_and_record([2u8; 8], 1));
            assert!(
                small.check_and_record([3u8; 8], 2),
                "cap 2: first row evicted"
            );
            assert!(
                small.check_and_record([1u8; 8], 3),
                "zero TTL is not an infinite table"
            );
        }
    }
}

/// Our own MeshCore identity: the keypair an advert is signed with.
///
/// An advert is the only MeshCore packet whose sender is *proved*. The payload
/// opens with the sender's public key and everything after it is covered by an
/// Ed25519 signature (`Mesh::createAdvert`: `id.sign(signature, message,
/// msg_len)`), and a receiver checks that signature **before it stores the
/// contact and before it forwards the packet** — `Mesh::onRecvPacket` runs
/// `id.verify(...)` and only on success calls `onAdvertRecv` *and*
/// `routeRecvPacket`. So an unsigned advert is not a quieter announcement, it
/// is a packet every node drops in silence and no repeater repeats.
///
/// That gating is also why an advert is the one MeshCore frame a bench can use
/// to become visible: unlike a forwarded flood, its packet hash has never been
/// seen anywhere, so no node's `wasSeen` table can swallow it (fact 20).
pub mod identity {
    use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

    use super::relay::{
        ADV_LATLON_MASK, ADV_NAME_MASK, ADV_TYPE_CHAT, ADV_TYPE_REPEATER, MAX_ADVERT_DATA_SIZE,
        NODE_ID_LEN,
    };
    use super::{build_flood_frame, PT_ADVERT};

    pub const SEED_LEN: usize = 32;
    /// `SIGNATURE_SIZE`
    pub const SIG_LEN: usize = 64;
    /// A name has to share [`MAX_ADVERT_DATA_SIZE`] with its own flags byte.
    pub const MAX_NAME_LEN: usize = MAX_ADVERT_DATA_SIZE - 1;

    /// An MeshCore identity we can sign with. The seed is the private key, so
    /// it belongs in the gitignored local config like any other secret.
    #[derive(Clone)]
    pub struct Keys(SigningKey);

    impl Keys {
        /// Fresh random identity. Callers should persist the seed — a new
        /// keypair every run means a new node id every run, which is worse
        /// than not advertising at all.
        pub fn generate() -> Self {
            Self(SigningKey::generate(&mut rand_core::OsRng))
        }

        pub fn from_seed(seed: [u8; SEED_LEN]) -> Self {
            Self(SigningKey::from_bytes(&seed))
        }

        pub fn seed(&self) -> [u8; SEED_LEN] {
            self.0.to_bytes()
        }

        pub fn pubkey(&self) -> [u8; 32] {
            self.0.verifying_key().to_bytes()
        }

        /// Six hex digits, the prefix MeshCore calls a node id
        /// (`Identity::copyHashTo`). Changes if the seed changes.
        pub fn node_id(&self) -> String {
            self.pubkey()
                .iter()
                .take(NODE_ID_LEN)
                .map(|b| format!("{b:02x}"))
                .collect()
        }

        /// Our MeshCore flood-path hash: the leading bytes of the public key,
        /// which is exactly what a repeater appends — `Mesh::routeRecvPacket`
        /// calls `Identity::copyHashTo`, "hash is just prefix of pub_key".
        /// Three bytes, so it also works on a mesh built with a wider
        /// `PATH_HASH_SIZE`; MeshCore's shipped 1-byte mesh uses only `[0]`.
        ///
        /// This is **not** a free choice of identifier. `Identity::isHashMatch`
        /// resolves a path entry by comparing it against `pub_key`, so a stamp
        /// that is not our own prefix is anonymous: peers still forward and
        /// count the copy (their dedup is the type+payload hash, which ignores
        /// the path), but nothing can say *which node* repeated it, and a
        /// "repeated by" list can never name us. Same bytes as
        /// [`Self::node_id`], by construction.
        pub fn path_hash(&self) -> [u8; NODE_ID_LEN] {
            let pk = self.pubkey();
            let mut h = [0u8; NODE_ID_LEN];
            h.copy_from_slice(&pk[..NODE_ID_LEN]);
            h
        }

        pub fn sign(&self, msg: &[u8]) -> [u8; SIG_LEN] {
            self.0.sign(msg).to_bytes()
        }

        /// The unicast shared secret with another node — MeshCore's
        /// `Identity::calcSharedSecret` (`mc:src/Identity.cpp:155`), which is
        /// `ed25519_key_exchange` (`mc:lib/ed25519/key_exchange.c`): an X25519
        /// exchange in which
        ///
        /// - the scalar is the first 32 bytes of firmware's 64-byte expanded
        ///   private key, which `ed25519_create_keypair` fills with
        ///   `SHA-512(seed)` clamped (`keypair.c`) — so from a seed it is
        ///   `clamp(SHA-512(seed)[..32])`, exactly what
        ///   `curve25519_dalek`'s `clamp_integer` applies; and
        /// - the peer's Ed25519 public key becomes a Montgomery u-coordinate
        ///   `(1+y)/(1-y)` — firmware reads the bytes with `fe_frombytes`,
        ///   which masks bit 255, so the sign bit does not enter the math.
        ///
        /// `None` only when the peer bytes are not a valid Ed25519 point; a
        /// real node never sends one, and refusing keeps a garbage "secret"
        /// from becoming a garbage reply.
        ///
        /// The result feeds [`crate::unicast::encrypt_then_mac`] /
        /// [`crate::unicast::mac_then_decrypt`] the way firmware's
        /// `Utils::encryptThenMAC` / `MACThenDecrypt` use it: the first 16
        /// bytes key AES-128-ECB, all 32 key the HMAC-SHA256 whose first two
        /// bytes are the on-air MAC. Graded against firmware's own C
        /// arithmetic by `tools/mc-ecdh-oracle`.
        pub fn shared_secret(&self, peer_pub: &[u8; 32]) -> Option<[u8; 32]> {
            use curve25519_dalek::edwards::CompressedEdwardsY;
            use sha2::{Digest as _, Sha512};
            // The scalar is SHA-512(seed)'s first 32 bytes — firmware's
            // `ed25519_create_keypair` stores exactly that (clamped) as the
            // first half of its 64-byte expanded key, and the exchange
            // ladder consumes it from there.
            let mut scalar = [0u8; 32];
            scalar.copy_from_slice(&Sha512::digest(self.seed())[..32]);
            // `mul_clamped` applies the clamp itself, byte-identical to the
            // ladder's `e[0] &= 248; e[31] &= 63; e[31] |= 64`.
            let peer = CompressedEdwardsY::from_slice(peer_pub)
                .ok()?
                .decompress()?;
            Some(peer.to_montgomery().mul_clamped(scalar).to_bytes())
        }

        /// A signed `PAYLOAD_TYPE_ADVERT` payload: `pubkey | ts | sig | data`.
        ///
        /// `timestamp` must be **strictly newer** than the last advert this key
        /// sent: a node that already has us as a contact compares it against
        /// `last_advert_timestamp` and drops anything equal or older as a
        /// "Possible replay attack" (`BaseChatMesh::onAdvertRecv`), so
        /// re-advertising on a timer needs the clock to have moved.
        pub fn advert(&self, timestamp: u32, app_data: &[u8]) -> Vec<u8> {
            let pubkey = self.pubkey();
            let msg = advert_message(&pubkey, timestamp, app_data);
            let sig = self.sign(&msg);
            let mut out = Vec::with_capacity(super::relay::ADVERT_DATA_OFF + app_data.len());
            out.extend_from_slice(&pubkey);
            out.extend_from_slice(&timestamp.to_le_bytes());
            out.extend_from_slice(&sig);
            out.extend_from_slice(app_data);
            out
        }
    }

    impl std::fmt::Debug for Keys {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Keys")
                .field("node_id", &self.node_id())
                .finish_non_exhaustive()
        }
    }

    /// The exact bytes MeshCore signs: public key, then the LE timestamp, then
    /// app_data, nothing else — no length prefixes, no padding. `writeTo`/
    /// `readFrom` add no padding either, so these are also the bytes on air.
    pub fn advert_message(pubkey: &[u8; 32], timestamp: u32, app_data: &[u8]) -> Vec<u8> {
        let mut msg = Vec::with_capacity(SEED_LEN + 4 + app_data.len());
        msg.extend_from_slice(pubkey);
        msg.extend_from_slice(&timestamp.to_le_bytes());
        msg.extend_from_slice(app_data);
        msg
    }

    /// Verify an advert signature, the way `Mesh::onRecvPacket` does before it
    /// stores or forwards one. `sig` must be the 64-byte field from the
    /// payload; `app_data` is everything after it.
    pub fn verify(pubkey: &[u8; 32], timestamp: u32, app_data: &[u8], sig: &[u8]) -> bool {
        let Ok(bytes): Result<[u8; SIG_LEN], _> = sig.try_into() else {
            return false;
        };
        VerifyingKey::from_bytes(pubkey)
            .map(|vk| {
                vk.verify_strict(
                    &advert_message(pubkey, timestamp, app_data),
                    &Signature::from_bytes(&bytes),
                )
                .is_ok()
            })
            .unwrap_or(false)
    }

    /// Parse the text form of a seed file: base64, or 64 hex digits.
    ///
    /// Comment lines (`#`) and blank lines are skipped so the file can carry its
    /// own warning about being a private key.
    ///
    /// Hex is tried FIRST on purpose: the 64 hex characters of a 32-byte seed are
    /// also a legal base64 alphabet, so base64-first would decode it to 48 bytes
    /// and reject the file as the wrong length. A file that is 64 hex digits is
    /// read as hex; anything else is base64, which is what we write.
    pub fn parse_seed_text(text: &str) -> Option<[u8; SEED_LEN]> {
        use base64::Engine as _;
        let line = text
            .lines()
            .map(str::trim)
            .rev()
            .find(|l| !l.is_empty() && !l.starts_with('#'))?;
        let bytes = if line.len() == SEED_LEN * 2 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
            (0..line.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&line[i..i + 2], 16).ok())
                .collect::<Option<Vec<u8>>>()?
        } else {
            base64::engine::general_purpose::STANDARD
                .decode(line)
                .ok()?
        };
        bytes.try_into().ok()
    }

    /// The seed file we create. The wording is deliberate: losing this file is
    /// not a cosmetic problem, it is a new node id, because peers hold the
    /// advert that was signed with the old key.
    pub fn format_seed_file(seed: &[u8; SEED_LEN], node_id: &str) -> String {
        use base64::Engine as _;
        format!(
            "# rustrepeater MeshCore identity — this file IS a private key.\n\
             # node_id={node_id}\n\
             # Losing it means a new node id: peers hold the old advert and treat a\n\
             # new key as an unknown node. Do not commit it.\n\
             {}\n",
            base64::engine::general_purpose::STANDARD.encode(seed)
        )
    }

    /// Where an identity belongs when nobody names a path: the per-user config
    /// directory, never the current working directory.
    ///
    /// This file is a private key, and a bare-relative default drops it into
    /// whatever tree the tool happened to be started from — which is how a
    /// bench run in a git checkout ends up with `./mc-identity.key` sitting
    /// next to the source (ignored here, but one `.gitignore` edit from being
    /// published). `None` only when the environment names no home at all; the
    /// caller then falls back to the file name it was given.
    pub fn default_key_path() -> Option<std::path::PathBuf> {
        let base = match std::env::var_os("XDG_CONFIG_HOME") {
            Some(dir) if !dir.is_empty() => std::path::PathBuf::from(dir),
            _ => std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".config"))?,
        };
        Some(base.join("rustrepeater").join("mc-identity.key"))
    }

    /// MeshCore's name rule as a **refusal**, so a name the air would change is
    /// never written: `AdvertDataHelpers::isValidName` rejects `[ ] \ : , ? *`
    /// (they are client syntax), [`advert_data`] **strips** whatever it is given,
    /// and a name longer than [`MAX_NAME_LEN`] is truncated to what the advert's
    /// 32-byte budget leaves. Applying either silently would mean the file says
    /// one name and the peer displays another.
    ///
    /// `None` when the name goes out whole; else the sentence saying why not.
    pub fn name_problem(name: &str) -> Option<String> {
        let banned: Vec<String> = name
            .chars()
            .filter(|c| matches!(c, '[' | ']' | '\\' | ':' | ',' | '?' | '*'))
            .map(|c| c.to_string())
            .collect();
        if !banned.is_empty() {
            return Some(format!(
                "MeshCore's `isValidName` forbids {} in a node name, and the advert \
                 would go out with them stripped",
                banned.join(" ")
            ));
        }
        if name.len() > MAX_NAME_LEN {
            return Some(format!(
                "a MeshCore advert name is at most {MAX_NAME_LEN} bytes ({} here): the \
                 rest would not go out",
                name.len()
            ));
        }
        None
    }

    /// Encode advert `app_data`: one flags byte, then the name — the
    /// no-position form. [`advert_data_at`] adds MeshCore's lat/lon extension.
    ///
    /// `None` when nothing usable is left of the name, because
    /// `BaseChatMesh::onAdvertRecv` rejects an advert whose data is invalid or
    /// whose name is missing — a nameless advert never becomes a contact, and
    /// the char filter is `AdvertDataHelpers::isValidName`, which the client
    /// apps enforce too (`[] \ : , ? *` are reserved by their own syntax).
    pub fn advert_data(name: &str, repeater: bool) -> Option<Vec<u8>> {
        advert_data_at(name, repeater, None)
    }

    /// app_data with MeshCore's own lat/lon extension: `flags|lat|lon|name`.
    ///
    /// `latlon` is a deg*1e6 int32 pair, exactly AdvertDataBuilder's
    /// `_lat = lat * 1E6` / `_lon = lon * 1E6` (`AdvertDataHelpers.h:29-30`);
    /// it is written as two little-endian int32s, which is what `memcpy` of an
    /// `int32_t` produces on this host and what
    /// [`crate::relay::parse_advert_data`] reads back with `i32::from_le_bytes`.
    /// Name bytes are truncated on a UTF-8 boundary to whatever the 32-byte
    /// budget leaves (31 minus 8 when a position is present), because upstream
    /// clamps app_data to MAX_ADVERT_DATA_SIZE (`AdvertDataHelpers.cpp:20-26`
    /// and `MeshCore.h:12`). Returns `None` when it cannot produce at least the
    /// flags byte or an empty name, as [`advert_data`] does.
    ///
    /// Order and flag bits are `AdvertDataBuilder::encodeTo` verbatim:
    /// `app_data[0] = _type`, then `ADV_LATLON_MASK` 0x10 with lat before lon,
    /// then `ADV_NAME_MASK` 0x80 with the name in the remainder
    /// (`AdvertDataHelpers.cpp:4-29`; masks at `AdvertDataHelpers.h:14-17`).
    /// The two feature bits (0x20/0x40) are FUTURE upstream and stay unset, as
    /// the builder leaves `_extra1`/`_extra2` zero (`AdvertDataHelpers.h:24-25`,
    /// `AdvertDataHelpers.cpp:12-19`).
    ///
    /// There is **no altitude in a MeshCore advert**: the firmware's own
    /// position advert is `createSelfAdvert(name, lat, lon)`
    /// (`BaseChatMesh.cpp:32-41`) and `CommonCLI::buildAdvertData` builds from
    /// node name + lat + lon only (`CommonCLI.cpp:170-181`). `SensorManager`
    /// does track `node_altitude`, but no advert encoder carries it, so there
    /// is no field here to fill.
    pub fn advert_data_at(
        name: &str,
        repeater: bool,
        latlon: Option<(i32, i32)>,
    ) -> Option<Vec<u8>> {
        let clean: String = name
            .chars()
            .filter(|c| !matches!(c, '[' | ']' | '\\' | ':' | ',' | '?' | '*'))
            .collect();
        let clean = clean.trim();
        if clean.is_empty() {
            return None;
        }
        // The name shares MAX_ADVERT_DATA_SIZE with the flags byte and, when a
        // position is present, with the two int32s that precede it — upstream
        // hands `validUtf8PrefixLength` the same shrinking budget
        // (`AdvertDataHelpers.cpp:21`, `UTF8Helpers.h:12-54`).
        let budget = MAX_ADVERT_DATA_SIZE - 1 - if latlon.is_some() { 8 } else { 0 };
        // Truncate on a character boundary: MeshCore uses
        // `validUtf8PrefixLength` for exactly this, and a split codepoint would
        // reach the peer as U+FFFD in the middle of a node name.
        let mut bytes = clean.as_bytes();
        while bytes.len() > budget {
            let mut end = budget;
            while end > 0 && bytes[end] & 0xC0 == 0x80 {
                end -= 1;
            }
            bytes = &bytes[..end];
        }
        let typ = if repeater {
            ADV_TYPE_REPEATER
        } else {
            ADV_TYPE_CHAT
        };
        let mut out = Vec::with_capacity(1 + bytes.len() + if latlon.is_some() { 8 } else { 0 });
        // flags: type | latlon? | name (`AdvertDataHelpers.cpp:5-23`).
        let mut flags = typ | ADV_NAME_MASK;
        if latlon.is_some() {
            flags |= ADV_LATLON_MASK;
        }
        out.push(flags);
        if let Some((lat, lon)) = latlon {
            out.extend_from_slice(&lat.to_le_bytes());
            out.extend_from_slice(&lon.to_le_bytes());
        }
        out.extend_from_slice(bytes);
        Some(out)
    }

    /// The whole air frame: a zero-hop flood carrying our signed repeater
    /// advert. Header byte `0x11` — `PAYLOAD_TYPE_ADVERT << 2 | ROUTE_FLOOD` —
    /// which is what the repeaters on this net put on air.
    pub fn advert_frame(keys: &Keys, timestamp: u32, name: &str) -> Option<Vec<u8>> {
        advert_frame_at(keys, timestamp, name, None)
    }

    /// [`advert_frame`] with MeshCore's lat/lon extension in the signed
    /// app_data — `latlon` is the deg*1e6 int32 pair described on
    /// [`advert_data_at`]. The position is inside the signature, so a peer that
    /// accepts the advert has proved the coordinates too, not just the name
    /// (`Mesh::onRecvPacket` verifies before `onAdvertRecv`).
    pub fn advert_frame_at(
        keys: &Keys,
        timestamp: u32,
        name: &str,
        latlon: Option<(i32, i32)>,
    ) -> Option<Vec<u8>> {
        let data = advert_data_at(name, true, latlon)?;
        Some(build_flood_frame(PT_ADVERT, &keys.advert(timestamp, &data)))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::relay::{parse_advert, ADVERT_DATA_OFF};

        fn unhex(s: &str) -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        }

        /// Heard on air 2026-11-25 09:54Z from node `b40142` ("Corruptedstack
        /// Rep"), captured by `monitor` into `examples/airframes-live.hexl`.
        /// Real firmware output, not ours.
        const LIVE_ADVERT: &str = "1100b40142eeddfc48b5cc5f55407c10fa060224\
             5ac8d49a2dc1098826f9e5a5e3503ab0066baf6d73607d0f2cefb08133a6701ae\
             921f5beb84199bb4094e4c4501d4c807d6b40740084b73439f83f9ed90273cc717\
             b7f14f9dc65a0baa2859ff0b1ec62450a926a3e6e023e238ffbf09fa68a20436f7\
             2727570746564737461636b20526570";

        /// Our verifier accepts a signature produced by real MeshCore firmware
        /// over `pubkey | ts | app_data`. That is the cross-check: if the
        /// message layout, the encoding or the curve were wrong, this fails —
        /// and it would fail *silently* on air, as "forged signature".
        #[test]
        fn verifies_a_real_meshcore_advert_signature() {
            let frame = unhex(LIVE_ADVERT);
            assert_eq!(frame[0] >> 2, PT_ADVERT);
            let p = &frame[2..];
            let mut pubkey = [0u8; 32];
            pubkey.copy_from_slice(&p[..32]);
            let ts = u32::from_le_bytes(p[32..36].try_into().unwrap());
            let (sig, data) = p[36..].split_at(SIG_LEN);

            assert!(
                verify(&pubkey, ts, data, sig),
                "a live repeater's own signature must verify under our code"
            );
            // Tampering the signed region must fail, or the test above proves
            // nothing: the peer checks this before it forwards.
            let mut bad = data.to_vec();
            bad[0] ^= 0x01;
            assert!(!verify(&pubkey, ts, &bad, sig));
            assert!(!verify(&pubkey, ts + 1, data, sig));

            let a = parse_advert(p).expect("parses");
            assert_eq!(a.node_id(), "b40142");
            assert_eq!(a.name.as_deref(), Some("🦊 Corruptedstack Rep"));
        }

        #[test]
        fn an_unsigned_advert_is_rejected_and_never_forwarded() {
            let data = advert_data("rustrepeater", true).unwrap();
            let blob = crate::relay::build_advert([0x42; 32], 1_795_600_000, &data);
            assert!(blob[36..ADVERT_DATA_OFF].iter().all(|&b| b == 0));
            assert!(
                !verify(
                    &[0x42; 32],
                    1_795_600_000,
                    &blob[ADVERT_DATA_OFF..],
                    &blob[36..ADVERT_DATA_OFF]
                ),
                "zeros must not pass the check the peer runs before routeRecvPacket"
            );
        }

        /// The rule both identity writers ask about: a name MeshCore forbids is
        /// **stripped** by `advert_data` and a long one is truncated, so writing
        /// either would make the file and the peer's display disagree about who we
        /// are. `None` means the name goes out exactly as written.
        #[test]
        fn name_problem_names_the_names_the_air_would_change() {
            assert_eq!(name_problem("rustrepeater bench"), None);
            assert_eq!(name_problem("🦊"), None);
            for bad in ["a[b]c", "a:b", "a,b", "a\\b", "a?b", "a*b"] {
                let err = name_problem(bad).unwrap_or_else(|| panic!("{bad:?} passes"));
                assert!(err.contains("isValidName"), "{bad:?} → {err}");
            }
            let long = "r".repeat(MAX_NAME_LEN + 1);
            let err = name_problem(&long).unwrap();
            assert!(err.contains("bytes"), "names the limit: {err}");
            assert_eq!(
                name_problem(&"r".repeat(MAX_NAME_LEN)),
                None,
                "the limit fits"
            );
        }

        #[test]
        fn advert_data_is_flags_then_name_and_parses_back() {
            let rep = advert_data("rustrepeater", true).unwrap();
            assert_eq!(rep[0], 0x82, "repeater(2) | name(0x80)");
            let chat = advert_data("rustrepeater", false).unwrap();
            assert_eq!(chat[0], 0x81, "chat(1) | name(0x80)");
            for (blob, typ) in [(&rep, 2u8), (&chat, 1u8)] {
                let d = crate::relay::parse_advert_data(blob).unwrap();
                assert_eq!(d.adv_type, typ);
                assert_eq!(d.name.as_deref(), Some("rustrepeater"));
                assert_eq!(d.lat, None);
            }
        }

        #[test]
        fn names_a_peer_would_reject_are_refused_or_cleaned() {
            // AdvertDataHelpers::isValidName: these chars are app syntax.
            let cleaned = advert_data("rust [rep] \\ : , ? *", true).unwrap();
            assert_eq!(
                String::from_utf8_lossy(&cleaned[1..]).trim(),
                "rust rep",
                "reserved chars go, the rest of the name stays"
            );
            // Nothing left after cleaning => the peer's "name is missing" path.
            assert!(advert_data("[]:*?,", true).is_none());
            assert!(advert_data("   ", true).is_none());
        }

        #[test]
        fn long_names_are_cut_on_a_character_boundary() {
            let long = format!("{}🦊🦊", "r".repeat(MAX_NAME_LEN));
            let blob = advert_data(&long, true).unwrap();
            assert!(blob.len() <= MAX_ADVERT_DATA_SIZE);
            let d = crate::relay::parse_advert_data(&blob).unwrap();
            let name = d.name.unwrap();
            assert!(name.len() <= MAX_NAME_LEN);
            assert!(
                !name.ends_with('\u{FFFD}'),
                "truncation split a codepoint: {name:?}"
            );
            assert!(name.chars().all(|c| c == 'r' || c == '🦊'));
        }

        #[test]
        fn the_default_identity_is_not_in_the_current_directory() {
            // A seed file is a private key. The regression this guards is the
            // default being the bare name "mc-identity.key", which wrote one
            // into a git checkout during a bench run.
            let p = default_key_path().expect("the test host has a home directory");
            assert!(
                p.is_absolute(),
                "{p:?} is relative to whatever cwd we run in"
            );
            assert_eq!(
                p.file_name().and_then(|s| s.to_str()),
                Some("mc-identity.key")
            );
            assert_eq!(
                p.parent()
                    .and_then(|d| d.file_name())
                    .and_then(|s| s.to_str()),
                Some("rustrepeater"),
                "under our own config directory, not someone else's"
            );
        }

        #[test]
        fn the_path_hash_is_the_public_key_prefix() {
            // `Identity::copyHashTo` is `memcpy(dest, pub_key, len)`, so a
            // repeater's flood-path hash is its node id — not a free choice.
            let a = Keys::from_seed([7u8; SEED_LEN]);
            assert_eq!(&a.pubkey()[..3], &a.path_hash()[..]);
            assert_eq!(
                a.path_hash()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                a.node_id(),
                "one identity, one spelling of it"
            );
            // Deterministic from the seed, so a relay and an advert run from the
            // same key file stamp the same byte without being told.
            assert_eq!(a.path_hash(), Keys::from_seed([7u8; SEED_LEN]).path_hash());
            assert_ne!(a.path_hash(), Keys::from_seed([8u8; SEED_LEN]).path_hash());
        }

        #[test]
        fn a_seed_fully_determines_the_identity() {
            let seed = [7u8; SEED_LEN];
            let a = Keys::from_seed(seed);
            let b = Keys::from_seed(seed);
            assert_eq!(a.pubkey(), b.pubkey());
            assert_eq!(a.node_id(), b.node_id());
            assert_eq!(
                a.node_id(),
                a.pubkey()[..3]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            assert_eq!(a.node_id().len(), 6, "clients show six hex digits");
            assert_eq!(a.seed(), seed);
            let ts = 1_795_600_000;
            assert_eq!(a.advert(ts, b"x"), b.advert(ts, b"x"));
            assert_ne!(a.advert(ts, b"x"), a.advert(ts + 1, b"x"));

            let frame = advert_frame(&a, ts, "rustrepeater").unwrap();
            assert_eq!(frame[0], 0x11, "ADVERT << 2 | FLOOD");
            assert_eq!(frame[1], 0, "zero-hop, no path yet");
            let adv = parse_advert(&frame[2..]).unwrap();
            assert_eq!(adv.node_id(), a.node_id(), "id is the pubkey prefix");
            assert_eq!(adv.name.as_deref(), Some("rustrepeater"));
            assert!(verify(
                &adv.pubkey,
                adv.timestamp,
                &frame[2 + ADVERT_DATA_OFF..],
                &frame[2 + 36..2 + ADVERT_DATA_OFF]
            ));
        }

        /// A repeater advert that carries a position: flags 0x92 =
        /// repeater(2) | latlon(0x10) | name(0x80), then lat, lon, then the name
        /// (`AdvertDataHelpers.cpp:5-26`). 0x92 is also the first byte of the
        /// live Corruptedstack fixture's app_data, whose name is exactly the 23
        /// bytes this budget allows.
        #[test]
        fn advert_data_at_encodes_flags_lat_lon_name() {
            let d = advert_data_at("rep", true, Some((37_123_456, -122_123_456))).unwrap();
            assert_eq!(d[0], 0x92, "2 | ADV_LATLON_MASK | ADV_NAME_MASK");
            // 37123456 = 0x02367580, -122123456 = 0xF8B88B40, both little-endian.
            assert_eq!(
                d,
                vec![
                    0x92, 0x80, 0x75, 0x36, 0x02, // flags + lat (LE)
                    0x40, 0x8b, 0xb8, 0xf8, // lon (LE)
                    b'r', b'e', b'p', // name, no terminator
                ],
                "flags|lat|lon|name, 12 bytes"
            );
            let p = crate::relay::parse_advert_data(&d).unwrap();
            assert_eq!(p.adv_type, ADV_TYPE_REPEATER);
            assert_eq!(p.name.as_deref(), Some("rep"));
            assert_eq!(p.lat, Some(37_123_456));
            assert_eq!(p.lon, Some(-122_123_456));
        }

        #[test]
        fn advert_data_is_advert_data_at_without_a_position() {
            for name in ["rustrepeater", "🦊 Corruptedstack Rep"] {
                let plain = advert_data(name, true).unwrap();
                let same = advert_data_at(name, true, None).unwrap();
                assert_eq!(plain, same, "advert_data is the None delegation");
                assert_eq!(plain[0], 0x82, "no 0x10 bit without coordinates");
                assert_eq!(
                    plain[0] & ADV_LATLON_MASK,
                    0,
                    "a peer must not read 8 bytes of name as a position"
                );
            }
        }

        #[test]
        fn a_position_shrinks_the_name_budget_to_23_bytes() {
            // MAX_ADVERT_DATA_SIZE - flags - lat - lon (`MeshCore.h:12`,
            // `AdvertDataHelpers.cpp:20-26`).
            let long = "r".repeat(40);
            let d = advert_data_at(&long, true, Some((37_123_456, -122_123_456))).unwrap();
            assert_eq!(d.len(), MAX_ADVERT_DATA_SIZE, "clamped to 32");
            assert_eq!(&d[9..], vec![b'r'; 23].as_slice(), "23 name bytes");
            let p = crate::relay::parse_advert_data(&d).unwrap();
            assert_eq!(p.lat, Some(37_123_456), "position precedes the name");
            assert_eq!(p.lon, Some(-122_123_456));
            assert_eq!(p.name.as_deref().unwrap().len(), 23);

            // Multi-byte codepoints: the cut lands on a boundary, never mid-
            // codepoint (`validUtf8PrefixLength`, UTF8Helpers.h:12-54).
            let foxes = "🦊".repeat(20);
            let d = advert_data_at(&foxes, true, Some((1, -1))).unwrap();
            assert!(d.len() <= MAX_ADVERT_DATA_SIZE);
            assert_eq!(d.len(), 9 + 20, "5 whole foxes fit in the 23-byte budget");
            let name = crate::relay::parse_advert_data(&d).unwrap().name.unwrap();
            assert!(
                !name.ends_with('\u{FFFD}'),
                "truncation split a codepoint: {name:?}"
            );
            assert!(name.chars().all(|c| c == '🦊'));
        }

        #[test]
        fn a_position_does_not_rescue_an_empty_name() {
            assert!(advert_data_at("", true, Some((0, 0))).is_none());
            assert!(advert_data_at("[]:*?,", true, Some((0, 0))).is_none());
        }

        #[test]
        fn a_position_survives_the_whole_advert_payload() {
            let latlon = Some((37_123_456, -122_123_456));
            let data = advert_data_at("rustrepeater", true, latlon).unwrap();
            let blob = crate::relay::build_advert([0x42; 32], 1_795_600_000, &data);
            let a = parse_advert(&blob).expect("advert");
            assert_eq!(a.adv_type, ADV_TYPE_REPEATER);
            assert_eq!(a.name.as_deref(), Some("rustrepeater"));
            assert_eq!(a.lat, Some(37_123_456));
            assert_eq!(a.lon, Some(-122_123_456));
        }

        #[test]
        fn advert_frame_at_signs_the_position() {
            let keys = Keys::from_seed([7u8; SEED_LEN]);
            let latlon = Some((37_123_456, -122_123_456));
            let ts = 1_795_600_000;
            let frame = advert_frame_at(&keys, ts, "rustrepeater", latlon).unwrap();
            assert_eq!(frame[0], 0x11, "ADVERT << 2 | FLOOD");
            let adv = parse_advert(&frame[2..]).unwrap();
            assert_eq!(adv.lat, Some(37_123_456));
            assert_eq!(adv.lon, Some(-122_123_456));
            // The coordinates are inside the signed region, so accepting the
            // advert proves them too.
            assert!(verify(
                &adv.pubkey,
                adv.timestamp,
                &frame[2 + ADVERT_DATA_OFF..],
                &frame[2 + 36..2 + ADVERT_DATA_OFF]
            ));
            assert_eq!(
                frame,
                advert_frame_at(&keys, ts, "rustrepeater", latlon).unwrap(),
                "deterministic from the seed"
            );
            assert_ne!(
                frame,
                advert_frame(&keys, ts, "rustrepeater").unwrap(),
                "a position changes the signed bytes"
            );
        }

        fn hex32(b: &[u8; 32]) -> String {
            b.iter().map(|x| format!("{x:02x}")).collect()
        }

        /// The vectors `tools/mc-ecdh-oracle/check.sh` pins — output of
        /// firmware's own `ed25519_key_exchange` compiled from the pinned
        /// reference checkout. If this test and the oracle ever disagree, one
        /// of them is wrong, and the oracle is the arithmetic a real node runs.
        #[test]
        fn shared_secret_matches_the_firmware_vectors() {
            let a = Keys::from_seed([0x2a; SEED_LEN]);
            let b = Keys::from_seed([0x2b; SEED_LEN]);
            let signbit = Keys::from_seed([0x02; SEED_LEN]);
            // The pubkeys the oracle derived from the same seeds: the
            // seed→point derivation has to agree too, or the peer bytes below
            // are not the bytes a real node would send.
            assert_eq!(
                hex32(&a.pubkey()),
                "197f6b23e16c8532c6abc838facd5ea789be0c76b2920334039bfa8b3d368d61"
            );
            assert_eq!(
                hex32(&b.pubkey()),
                "4508a07aa941707f3eb2db94c8897a80b2c1197476b6de213ac273df7d86c4ff"
            );
            // V1: two nodes.
            assert_eq!(
                hex32(&a.shared_secret(&b.pubkey()).expect("valid point")),
                "cc9861e580e49ad607f4a7476f520df8bfed0d4d5c8ea63cfc4a87e825f9eb33"
            );
            // V2: a self-pair — a different secret from V1 under the same
            // seed, which is the oracle's control against an exchange that
            // ignores the peer key.
            assert_eq!(
                hex32(&a.shared_secret(&a.pubkey()).expect("valid point")),
                "6ac6dfbb5d5b2f1845ab8c8a71887b86a7d832a9878ee83288bda1f2e1426759"
            );
            // V3: the firmware's own known-good test client key as the peer
            // (`mc:src/Identity.cpp:85-90`).
            let test_client: [u8; 32] =
                unhex("1ec77175b0918ed206f9ae04ec136d6d5d4315bb26305427f645b492e9350c10")
                    .try_into()
                    .expect("32 bytes");
            assert_eq!(
                hex32(&a.shared_secret(&test_client).expect("valid point")),
                "0a4da7f605be601e3dc7f7b99624b02de1ad7b4b48074545aebbd6e4ac1f5a26"
            );
            // V4: a peer public key with its sign bit set — firmware masks
            // bit 255 in `fe_frombytes`, so the sign must not enter the
            // Montgomery conversion.
            assert_eq!(signbit.pubkey()[31] & 0x80, 0x80, "the vector's point");
            assert_eq!(
                hex32(&a.shared_secret(&signbit.pubkey()).expect("valid point")),
                "b3a60de7df81218c26e17694960af396337e8e07996a877decf9d96d61256a1d"
            );
        }

        #[test]
        fn shared_secret_is_symmetric() {
            // What firmware's own `validatePrivateKey` test asserts (ss1 ==
            // ss2): each side computing with the other's public key lands on
            // the same secret.
            let a = Keys::from_seed([0x2a; SEED_LEN]);
            let b = Keys::from_seed([0x2b; SEED_LEN]);
            assert_eq!(a.shared_secret(&b.pubkey()), b.shared_secret(&a.pubkey()));
        }

        #[test]
        fn shared_secret_refuses_a_point_that_is_not_on_the_curve() {
            // y=2 has no x on the Edwards form; firmware's ladder would
            // compute over the raw bytes regardless, but a real node never
            // sends one, and refusing keeps a garbage "secret" from becoming
            // a garbage reply.
            let a = Keys::from_seed([0x2a; SEED_LEN]);
            let mut bad = [0u8; 32];
            bad[0] = 2;
            assert!(a.shared_secret(&bad).is_none());
        }
    }
}

/// Unicast requests and the replies a repeater owes them.
///
/// Everything here is cited to `mc:src/Mesh.cpp` (`Mesh::onRecvPacket`,
/// `createDatagram`, `createPathReturn`), `mc:src/Utils.cpp`
/// (`encryptThenMAC`/`MACThenDecrypt`) and the reference repeater's answer
/// handlers (`mc:examples/simple_repeater/MyMesh.cpp`). The crypto is the
/// group channel's, widened to a 32-byte secret: the first 16 bytes key
/// AES-128-ECB and all 32 key the HMAC-SHA256 whose first two bytes are the
/// on-air MAC — [`crate::channel::calc_mac`]'s zero-pad-to-32 is the identity
/// on a 32-byte secret, so one definition serves both families.
///
/// The secret itself is [`crate::identity::Keys::shared_secret`] (ECDH over
/// Ed25519 keys, graded against firmware's C arithmetic by
/// `tools/mc-ecdh-oracle`).
pub mod unicast {
    use crate::channel::{self, AES_KEY_LEN, MAC_LEN};
    use crate::{MAX_PACKET_PAYLOAD, MAX_PATH_BYTES, ROUTE_DIRECT, ROUTE_FLOOD};

    /// `CIPHER_MAC_SIZE` (`mc:src/MeshCore.h`): the truncated HMAC on the wire.
    pub const CIPHER_MAC_SIZE: usize = MAC_LEN;
    /// `CIPHER_BLOCK_SIZE` / `CIPHER_KEY_SIZE`: AES-128, so the block and key
    /// sizes are the same 16 bytes.
    pub const CIPHER_BLOCK_SIZE: usize = AES_KEY_LEN;
    /// The plaintext ceiling a unicast datagram carries — `createDatagram`'s
    /// guard (`mc:src/Mesh.cpp:489-491`): `data_len + MAC + BLOCK-1` must fit
    /// the payload, or the packet is not built.
    pub const MAX_UNICAST_PLAINTEXT: usize =
        MAX_PACKET_PAYLOAD - CIPHER_MAC_SIZE - (CIPHER_BLOCK_SIZE - 1);
    /// `MAX_COMBINED_PATH` (`mc:src/Mesh.cpp:440`): a PATH return's encrypted
    /// interior — the return path plus any bundled extra — must fit this.
    pub const MAX_COMBINED_PATH: usize = MAX_PACKET_PAYLOAD - 2 - CIPHER_BLOCK_SIZE;

    /// `BaseChatMesh` request sub-types (`mc:src/helpers/BaseChatMesh.h:18-19`,
    /// `docs/payloads.md` "Request"): what a REQ's plaintext asks for.
    pub const REQ_GET_STATUS: u8 = 0x01;
    /// Deprecated in firmware (`docs/payloads.md`), and the reference repeater
    /// has no branch for it — a stock node answers it with silence.
    pub const REQ_KEEP_ALIVE: u8 = 0x02;
    pub const REQ_GET_TELEMETRY: u8 = 0x03;
    /// Sensor nodes' time-series query — a repeater with no sensors has no
    /// answer to give.
    pub const REQ_GET_MIN_MAX_AVG: u8 = 0x04;
    /// Admin family: the ACL query is gated on `sender->isAdmin()`
    /// (`MyMesh.cpp:262`).
    pub const REQ_GET_ACL: u8 = 0x05;
    pub const REQ_GET_NEIGHBOURS: u8 = 0x06;
    /// `FIRMWARE_VER_LEVEL >= 2` (`MyMesh.cpp:51`): firmware version, node
    /// name and the owner's contact string.
    pub const REQ_GET_OWNER_INFO: u8 = 0x07;

    /// `ANON_REQ` sub-types (`MyMesh.cpp:55-57`): the anonymous family a
    /// not-yet-known client uses, all of them direct-routed except login.
    pub const ANON_REQ_REGIONS: u8 = 0x01;
    pub const ANON_REQ_OWNER: u8 = 0x02;
    /// "just remote clock" — the liveness/clock-sync request, the ANON family's
    /// ping.
    pub const ANON_REQ_BASIC: u8 = 0x03;

    /// Firmware's login test (`MyMesh.cpp:582`): a sub-type of `0` or of a
    /// printable character is a **password**, not a request sub-type — the
    /// anonymous family's login leg, and admin by definition.
    pub fn anon_is_login(req_type: u8) -> bool {
        req_type == 0 || req_type >= b' '
    }

    /// What a REQ sub-type asks for, in `docs/payloads.md`'s words.
    pub fn req_type_name(t: u8) -> &'static str {
        match t {
            REQ_GET_STATUS => "get stats",
            REQ_KEEP_ALIVE => "keepalive (deprecated)",
            REQ_GET_TELEMETRY => "get telemetry",
            REQ_GET_MIN_MAX_AVG => "get min/max/avg",
            REQ_GET_ACL => "get acl",
            REQ_GET_NEIGHBOURS => "get neighbours",
            REQ_GET_OWNER_INFO => "get owner info",
            _ => "unknown",
        }
    }

    /// What an ANON_REQ sub-type asks for.
    pub fn anon_req_type_name(t: u8) -> &'static str {
        match t {
            ANON_REQ_REGIONS => "regions",
            ANON_REQ_OWNER => "owner info",
            ANON_REQ_BASIC => "clock + status",
            _ => "unknown",
        }
    }

    // ---------------------------------------------------------------- crypto

    /// `Utils::encryptThenMAC` (`mc:src/Utils.cpp:127-145`): the two-byte
    /// HMAC-SHA256 of the ciphertext first, then the zero-padded AES-128-ECB
    /// ciphertext. One call produces the whole sealed tail of a unicast
    /// payload.
    pub fn encrypt_then_mac(secret: &[u8], plaintext: &[u8]) -> Option<Vec<u8>> {
        let ct = channel::encrypt_ecb(secret, plaintext)?;
        let mac = channel::calc_mac(secret, &ct);
        let mut out = Vec::with_capacity(CIPHER_MAC_SIZE + ct.len());
        out.extend_from_slice(&mac);
        out.extend_from_slice(&ct);
        Some(out)
    }

    /// `Utils::MACThenDecrypt` (`mc:src/Utils.cpp:47-77`): verify the leading
    /// two bytes against the HMAC of the ciphertext, then decrypt. The MAC is
    /// the authentication — a wrong key simply fails here, which is what lets
    /// a repeater try candidate senders' keys and keep the one that opens.
    /// The decrypted tail keeps firmware's zero padding (callers parse by
    /// offset, as `Mesh::onRecvPacket`'s handlers do).
    pub fn mac_then_decrypt(secret: &[u8], macanddata: &[u8]) -> Option<Vec<u8>> {
        if macanddata.len() <= CIPHER_MAC_SIZE {
            return None; // "invalid src bytes"
        }
        let (heard, ct) = macanddata.split_at(CIPHER_MAC_SIZE);
        if ct.is_empty() || !ct.len().is_multiple_of(CIPHER_BLOCK_SIZE) {
            return None; // "reject non-block-aligned ciphertext"
        }
        if channel::calc_mac(secret, ct) != [heard[0], heard[1]] {
            return None; // "invalid HMAC"
        }
        channel::decrypt_ecb(secret, ct)
    }

    // --------------------------------------------------------------- requests

    /// A decoded request: `timestamp(4 LE) || req_type(1) || body` — the
    /// plaintext both `PAYLOAD_TYPE_REQ` and `PAYLOAD_TYPE_ANON_REQ` carry
    /// (`BaseChatMesh::onPeerDataRecv`'s REQ branch reads the timestamp, then
    /// hands `&data[4]` down; `MyMesh::onAnonDataRecv` reads `data[4]` as its
    /// sub-type the same way).
    #[derive(Debug, Clone, Copy)]
    pub struct ContactRequest<'a> {
        /// The sender's clock — "which could be wrong" (`Mesh.cpp`'s own
        /// comment), and firmware's replay key: a REQ is answered only when
        /// its timestamp is strictly newer than the last one from this sender.
        pub timestamp: u32,
        /// The sub-type, in [`REQ_GET_STATUS`] / [`ANON_REQ_BASIC`] numbering
        /// depending on the packet's payload type.
        pub req_type: u8,
        /// Everything after the sub-type byte; may be empty.
        pub body: &'a [u8],
    }

    /// Decode a request plaintext. Five bytes is the floor: timestamp plus
    /// sub-type, with the body allowed to be empty (`Mesh.cpp`'s REQ arm
    /// requires `len > 4` before it reads `data[4]`).
    pub fn parse_request(plaintext: &[u8]) -> Option<ContactRequest<'_>> {
        if plaintext.len() < 5 {
            return None;
        }
        Some(ContactRequest {
            timestamp: u32::from_le_bytes(plaintext[..4].try_into().ok()?),
            req_type: plaintext[4],
            body: &plaintext[5..],
        })
    }

    /// `REQ_TYPE_GET_NEIGHBOURS` version 0 (`MyMesh.cpp:276-297`):
    /// `version(1) count(1) offset(2 LE) order_by(1) pubkey_prefix_length(1)`,
    /// then four random bytes "to help packet uniqueness" that firmware never
    /// reads. `order_by`: 0 newest→oldest, 1 oldest→newest, 2 strongest→
    /// weakest, 3 weakest→strongest.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct NeighboursQuery {
        pub version: u8,
        /// How many entries to fetch (0-255).
        pub count: u8,
        /// Offset from the start of the neighbours list.
        pub offset: u16,
        pub order_by: u8,
        /// How many bytes of each neighbour's public key to send; firmware
        /// clamps it to [`crate::PUB_KEY_SIZE`].
        pub prefix_len: u8,
    }

    /// Parse the neighbours query out of a request body. Only version 0 is
    /// defined; a newer version parses (the field is served) and the caller
    /// decides — firmware's `if (request_version == 0)` answers silence to
    /// anything else.
    pub fn parse_neighbours_query(body: &[u8]) -> Option<NeighboursQuery> {
        if body.len() < 6 {
            return None;
        }
        Some(NeighboursQuery {
            version: body[0],
            count: body[1],
            offset: u16::from_le_bytes([body[2], body[3]]),
            order_by: body[4],
            prefix_len: body[5],
        })
    }

    // --------------------------------------------------------------- replies

    /// `RepeaterStats` (`mc:examples/simple_repeater/MyMesh.h:44-62`) — the
    /// GET_STATUS reply body, 56 bytes, every field little-endian at its
    /// natural offset. No padding falls out of this layout, and the app reads
    /// it at fixed offsets, so [`status_reply`] writes it field by field
    /// rather than through a `repr` struct.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct StatusStats {
        pub batt_milli_volts: u16,
        pub curr_tx_queue_len: u16,
        pub noise_floor: i16,
        pub last_rssi: i16,
        pub n_packets_recv: u32,
        pub n_packets_sent: u32,
        pub total_air_time_secs: u32,
        pub total_up_time_secs: u32,
        pub n_sent_flood: u32,
        pub n_sent_direct: u32,
        pub n_recv_flood: u32,
        pub n_recv_direct: u32,
        pub err_events: u16,
        /// Last heard SNR, dB×4 — firmware's `last_snr` is `getLastSNR() * 4`.
        pub last_snr: i16,
        pub n_direct_dups: u16,
        pub n_flood_dups: u16,
        pub total_rx_air_time_secs: u32,
        pub n_recv_errors: u32,
    }

    /// `sizeof(RepeaterStats)`: 4 + 2 + 2 + 2 + 2 + 4·8 + 2 + 2 + 2 + 2 + 4 + 4.
    pub const STATUS_STATS_LEN: usize = 56;

    /// The GET_STATUS reply: the sender's timestamp echoed back as a tag
    /// (`MyMesh.cpp:214` — "kind of like a 'tag'"), then the stats struct.
    pub fn status_reply(timestamp: u32, stats: &StatusStats) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + STATUS_STATS_LEN);
        out.extend_from_slice(&timestamp.to_le_bytes());
        out.extend_from_slice(&stats.batt_milli_volts.to_le_bytes());
        out.extend_from_slice(&stats.curr_tx_queue_len.to_le_bytes());
        out.extend_from_slice(&stats.noise_floor.to_le_bytes());
        out.extend_from_slice(&stats.last_rssi.to_le_bytes());
        out.extend_from_slice(&stats.n_packets_recv.to_le_bytes());
        out.extend_from_slice(&stats.n_packets_sent.to_le_bytes());
        out.extend_from_slice(&stats.total_air_time_secs.to_le_bytes());
        out.extend_from_slice(&stats.total_up_time_secs.to_le_bytes());
        out.extend_from_slice(&stats.n_sent_flood.to_le_bytes());
        out.extend_from_slice(&stats.n_sent_direct.to_le_bytes());
        out.extend_from_slice(&stats.n_recv_flood.to_le_bytes());
        out.extend_from_slice(&stats.n_recv_direct.to_le_bytes());
        out.extend_from_slice(&stats.err_events.to_le_bytes());
        out.extend_from_slice(&stats.last_snr.to_le_bytes());
        out.extend_from_slice(&stats.n_direct_dups.to_le_bytes());
        out.extend_from_slice(&stats.n_flood_dups.to_le_bytes());
        out.extend_from_slice(&stats.total_rx_air_time_secs.to_le_bytes());
        out.extend_from_slice(&stats.n_recv_errors.to_le_bytes());
        debug_assert_eq!(out.len(), 4 + STATUS_STATS_LEN);
        out
    }

    /// The GET_TELEMETRY reply: the sender's timestamp, then the LPP telemetry
    /// buffer. This daemon measures no sensors, so the buffer is **empty** —
    /// firmware's own repeater would at least add a battery-voltage entry, and
    /// an entry this node cannot source is an entry it does not send.
    pub fn telemetry_reply(timestamp: u32) -> Vec<u8> {
        timestamp.to_le_bytes().to_vec()
    }

    /// One neighbour row of a GET_NEIGHBOURS reply.
    #[derive(Debug, Clone, Copy)]
    pub struct NeighbourEntry {
        /// The neighbour's full public key; the reply sends the first
        /// `prefix_len` bytes of it.
        pub pubkey: [u8; crate::PUB_KEY_SIZE],
        /// Seconds since this node last heard the neighbour (firmware's
        /// `heard_seconds_ago`, wrapping like its RTC arithmetic).
        pub heard_secs_ago: u32,
        /// SNR of the last heard advert, dB×4.
        pub snr4: i8,
    }

    /// Firmware's `results_buffer[130]` (`MyMesh.cpp:342`): entries that no
    /// longer fit are dropped, and `results_count` says how many made it.
    pub const NEIGHBOURS_RESULTS_CAP: usize = 130;

    /// The GET_NEIGHBOURS version-0 reply (`MyMesh.cpp:339-370`):
    /// `sender_timestamp(4) || neighbours_total(2 LE) || results_count(2 LE) ||
    /// entries`, one entry per row that fits:
    /// `pubkey_prefix(prefix_len) || heard_secs_ago(4 LE) || snr(1)`.
    /// `prefix_len` is clamped to 32 exactly like firmware's, and the
    /// entries are packed in the order the caller chose (the `order_by`
    /// sort is the caller's — this node's table, its ordering).
    pub fn neighbours_reply(
        timestamp: u32,
        total: u16,
        prefix_len: u8,
        entries: &[NeighbourEntry],
    ) -> Vec<u8> {
        let prefix = (prefix_len as usize).min(crate::PUB_KEY_SIZE);
        let entry_size = prefix + 4 + 1;
        let mut packed: Vec<u8> = Vec::new();
        let mut results = 0u16;
        for e in entries {
            if packed.len() + entry_size > NEIGHBOURS_RESULTS_CAP {
                break; // "no more entries can fit in results buffer"
            }
            packed.extend_from_slice(&e.pubkey[..prefix]);
            packed.extend_from_slice(&e.heard_secs_ago.to_le_bytes());
            packed.push(e.snr4 as u8);
            results += 1;
        }
        let mut out = Vec::with_capacity(8 + packed.len());
        out.extend_from_slice(&timestamp.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&results.to_le_bytes());
        out.extend_from_slice(&packed);
        out
    }

    /// The ANON clock+status reply (`MyMesh.cpp:184-209`): the sender's
    /// timestamp echoed as a tag, this node's clock for sync, and one features
    /// byte. Firmware's features bits are the bridge type and the
    /// forwarding-disabled flag; a repeater with neither is 0.
    pub fn clock_reply(sender_timestamp: u32, now: u32, features: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(9);
        out.extend_from_slice(&sender_timestamp.to_le_bytes());
        out.extend_from_slice(&now.to_le_bytes());
        out.push(features);
        out
    }

    // ---------------------------------------------------------------- frames

    /// How a reply frame leaves the radio — firmware's two senders,
    /// `Mesh::sendFlood` (`mc:src/Mesh.cpp:637-691`) and `Mesh::sendDirect`
    /// (`:693-717`). Both `markSeen` the packet on the way out ("in case it is
    /// rebroadcast back to us"); the engine's own seen-ring does the
    /// equivalent when a copy comes home.
    #[derive(Debug, Clone, Copy)]
    pub enum ReplyRoute<'a> {
        /// Flooded back on the air the request arrived on: `ROUTE_TYPE_FLOOD`,
        /// an empty path, and the request's hash size — `sendFlood` refuses a
        /// size of 0 or above 3.
        Flood { hash_size: u8 },
        /// Direct along a path the requester supplied in its request:
        /// `ROUTE_TYPE_DIRECT` with that path copied into the header and its
        /// `path_len` byte verbatim (`Packet::copyPath` returns it unchanged).
        Direct { path_len: u8, path: &'a [u8] },
    }

    /// `Mesh::createDatagram` (`mc:src/Mesh.cpp:487-511`): the payload of a
    /// unicast frame is `dest_hash(1) || src_hash(1) || encryptThenMAC(...)`,
    /// and only the three datagram types may ride it.
    pub fn build_unicast_frame(
        payload_type: u8,
        dest_hash: u8,
        src_hash: u8,
        secret: &[u8],
        plaintext: &[u8],
        route: ReplyRoute<'_>,
    ) -> Option<Vec<u8>> {
        match payload_type {
            crate::PT_TXT_MSG | crate::PT_REQ | crate::PT_RESPONSE => {}
            _ => return None, // "invalid type"
        }
        if plaintext.len() + CIPHER_MAC_SIZE + CIPHER_BLOCK_SIZE - 1 > MAX_PACKET_PAYLOAD {
            return None; // too long!!
        }
        let sealed = encrypt_then_mac(secret, plaintext)?;
        let mut payload = Vec::with_capacity(2 + sealed.len());
        payload.push(dest_hash);
        payload.push(src_hash);
        payload.extend_from_slice(&sealed);
        assemble_frame(payload_type, &payload, route)
    }

    /// `Mesh::createPathReturn` (`mc:src/Mesh.cpp:441-485`): the PATH payload
    /// is `dest_hash(1) || src_hash(1) || encryptThenMAC(secret, inner)`, and
    /// the inner plaintext is `path_len(1) || path bytes || extra_type(1) ||
    /// extra` — the bundled extra is how a flood-routed answer reaches the
    /// requester together with the return path (`BaseChatMesh::onContactPathRecv`
    /// reads `extra_type == PAYLOAD_TYPE_RESPONSE` and answers it).
    ///
    /// This daemon never originates a **bare** path return (firmware's
    /// `0xFF` dummy-type + 4-random-bytes tail is a client-side courtesy, and
    /// a fixed tail would collide in the packet hash); an empty `extra` is
    /// refused rather than padded.
    #[allow(clippy::too_many_arguments)]
    pub fn build_path_return_frame(
        dest_hash: u8,
        src_hash: u8,
        secret: &[u8],
        path_len: u8,
        path: &[u8],
        extra_type: u8,
        extra: &[u8],
        route: ReplyRoute<'_>,
    ) -> Option<Vec<u8>> {
        if extra.is_empty() {
            return None;
        }
        let hash_size = (path_len >> 6) + 1;
        let count = (path_len & 63) as usize;
        let size = hash_size as usize;
        if hash_size == 4 || count * size > MAX_PATH_BYTES {
            return None; // "bad path_len" / beyond the path buffer
        }
        let path_bytes = path.get(..count * size)?;
        // `path_hash_count*path_hash_size + extra_len + 5 > MAX_COMBINED_PATH`
        if 1 + path_bytes.len() + 1 + extra.len() > MAX_COMBINED_PATH {
            return None; // "too long!!"
        }
        let mut inner = Vec::with_capacity(2 + path_bytes.len() + extra.len());
        inner.push(path_len);
        inner.extend_from_slice(path_bytes);
        inner.push(extra_type);
        inner.extend_from_slice(extra);
        let sealed = encrypt_then_mac(secret, &inner)?;
        let mut payload = Vec::with_capacity(2 + sealed.len());
        payload.push(dest_hash);
        payload.push(src_hash);
        payload.extend_from_slice(&sealed);
        assemble_frame(crate::PT_PATH, &payload, route)
    }

    /// The shared tail of both builders: the header byte, the `path_len` byte,
    /// the path (flood: none, size declared in the byte; direct: the supplied
    /// path), then the payload.
    fn assemble_frame(payload_type: u8, payload: &[u8], route: ReplyRoute<'_>) -> Option<Vec<u8>> {
        let (route_nib, path_len, path): (u8, u8, &[u8]) = match route {
            ReplyRoute::Flood { hash_size } => {
                if hash_size == 0 || hash_size > 3 {
                    return None; // "invalid path_hash_size"
                }
                // `setPathHashSizeAndCount(size, 0)`: the size is declared,
                // the count is zero, and no path bytes follow.
                (ROUTE_FLOOD, (hash_size - 1) << 6, &[])
            }
            ReplyRoute::Direct { path_len, path } => {
                // `Packet::isValidPathLen`: the reserved size-4 encoding is
                // refused, and the path must fit the buffer.
                let size = (path_len >> 6) + 1;
                if size == 4 || (path_len & 63) as usize * size as usize > MAX_PATH_BYTES {
                    return None;
                }
                let bytes = path.get(..(path_len & 63) as usize * size as usize)?;
                (ROUTE_DIRECT, path_len, bytes)
            }
        };
        let mut frame = Vec::with_capacity(2 + path.len() + payload.len());
        frame.push((payload_type << 2) | route_nib);
        frame.push(path_len);
        frame.extend_from_slice(path);
        frame.extend_from_slice(payload);
        Some(frame)
    }
}

#[cfg(test)]
mod unicast_tests {
    use super::unicast::*;
    use super::*;

    /// A 32-byte unicast secret (the shape `Keys::shared_secret` produces).
    fn secret() -> [u8; 32] {
        let mut s = [0u8; 32];
        for (i, b) in s.iter_mut().enumerate() {
            *b = i as u8 + 1;
        }
        s
    }

    #[test]
    fn a_sealed_tail_round_trips_and_keeps_firmware_s_layout() {
        let s = secret();
        // An empty plaintext is **not** in this list on purpose: firmware's
        // `MACThenDecrypt` refuses `src_len <= CIPHER_MAC_SIZE`, so a sealed
        // empty tail does not round-trip there either — graded below.
        for plain in [
            vec![7u8; 1],
            vec![7u8; 5],
            vec![7u8; 16],
            vec![7u8; 17],
            vec![7u8; 60],
        ] {
            let sealed = encrypt_then_mac(&s, &plain).expect("seals");
            assert_eq!(
                sealed.len(),
                CIPHER_MAC_SIZE + plain.len().div_ceil(CIPHER_BLOCK_SIZE) * CIPHER_BLOCK_SIZE,
                "MAC first, then the zero-padded ciphertext"
            );
            // The MAC is the first two bytes of the HMAC over the ciphertext.
            assert_eq!(
                &sealed[..CIPHER_MAC_SIZE],
                &channel::calc_mac(&s, &sealed[CIPHER_MAC_SIZE..])[..]
            );
            let open = mac_then_decrypt(&s, &sealed).expect("opens");
            assert_eq!(&open[..plain.len()], plain.as_slice());
            assert!(
                open[plain.len().min(open.len())..].iter().all(|&z| z == 0),
                "the tail past the plaintext is zero padding, as firmware decrypts it"
            );
        }
    }

    #[test]
    fn a_tampered_or_wrong_key_tail_opens_nothing() {
        let s = secret();
        let sealed = encrypt_then_mac(&s, b"hello meshcore").expect("seals");
        let mut other = secret();
        other[0] ^= 0xFF;
        assert!(mac_then_decrypt(&other, &sealed).is_none(), "wrong key");
        let mut bad_mac = sealed.clone();
        bad_mac[0] ^= 0x01;
        assert!(mac_then_decrypt(&s, &bad_mac).is_none(), "tampered MAC");
        let mut bad_ct = sealed.clone();
        *bad_ct.last_mut().unwrap() ^= 0x01;
        assert!(
            mac_then_decrypt(&s, &bad_ct).is_none(),
            "tampered ciphertext"
        );
        assert!(
            mac_then_decrypt(&s, &sealed[..2]).is_none(),
            "no ciphertext"
        );
        assert!(
            mac_then_decrypt(&s, &[0u8; 3]).is_none(),
            "non-block-aligned ciphertext"
        );
        // The empty-plaintext edge, pinned: it seals to a bare MAC, and the
        // open refuses it exactly like `MACThenDecrypt`'s `src_len <= 2`.
        let bare = encrypt_then_mac(&s, &[]).expect("seals");
        assert_eq!(bare.len(), CIPHER_MAC_SIZE);
        assert!(mac_then_decrypt(&s, &bare).is_none());
    }

    #[test]
    fn a_request_parses_to_its_timestamp_type_and_body() {
        let mut plain = vec![];
        plain.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        plain.push(REQ_GET_NEIGHBOURS);
        plain.extend_from_slice(&[0, 5, 0, 0, 0, 1, 9, 9, 9, 9]);
        let r = parse_request(&plain).expect("parses");
        assert_eq!(r.timestamp, 0x1234_5678);
        assert_eq!(r.req_type, REQ_GET_NEIGHBOURS);
        assert_eq!(r.body.len(), 10);
        assert!(
            parse_request(&[0u8; 4]).is_none(),
            "four bytes is not a request"
        );
        let bare = parse_request(&[0, 0, 0, 0, REQ_GET_STATUS]).expect("empty body is legal");
        assert!(bare.body.is_empty());
    }

    #[test]
    fn a_neighbours_query_reads_its_fields_and_ignores_the_random_tail() {
        let body = [0u8, 5, 0x02, 0x00, 2, 6, 0xDE, 0xAD, 0xBE, 0xEF];
        let q = parse_neighbours_query(&body).expect("v0 query");
        assert_eq!(
            q,
            NeighboursQuery {
                version: 0,
                count: 5,
                offset: 2,
                order_by: 2,
                prefix_len: 6,
            }
        );
        assert!(parse_neighbours_query(&[0; 5]).is_none(), "too short");
        let newer =
            parse_neighbours_query(&[1, 0, 0, 0, 0, 1]).expect("a newer version still parses");
        assert_eq!(newer.version, 1, "the caller decides what to answer");
    }

    #[test]
    fn the_status_reply_is_sixty_bytes_at_firmware_offsets() {
        let stats = StatusStats {
            batt_milli_volts: 0x0102,
            curr_tx_queue_len: 0x0304,
            noise_floor: -(0x0506u16 as i16),
            last_rssi: -(0x0708u16 as i16),
            n_packets_recv: 1234_5678,
            n_packets_sent: 0x0B0C_0D0E,
            total_air_time_secs: 0x0F01_0203,
            total_up_time_secs: 0x1112_1314,
            n_sent_flood: 0x1516_1718,
            n_sent_direct: 0x191A_1B1C,
            n_recv_flood: 0x1D1E_1F20,
            n_recv_direct: 0x2122_2324,
            err_events: 0x2526,
            last_snr: -(0x2728u16 as i16),
            n_direct_dups: 0x292A,
            n_flood_dups: 0x2B2C,
            total_rx_air_time_secs: 0x2D2E_2F30,
            n_recv_errors: 0x3132_3334,
        };
        let reply = status_reply(0xAABB_CCDD, &stats);
        assert_eq!(reply.len(), 4 + STATUS_STATS_LEN);
        assert_eq!(
            &reply[..4],
            &0xAABB_CCDDu32.to_le_bytes(),
            "the tag comes first"
        );
        let body = &reply[4..];
        assert_eq!(&body[0..2], &0x0102u16.to_le_bytes());
        assert_eq!(&body[2..4], &0x0304u16.to_le_bytes());
        assert_eq!(i16::from_le_bytes(body[4..6].try_into().unwrap()), -0x0506);
        assert_eq!(i16::from_le_bytes(body[6..8].try_into().unwrap()), -0x0708);
        assert_eq!(
            u32::from_le_bytes(body[8..12].try_into().unwrap()),
            stats.n_packets_recv
        );
        assert_eq!(
            u32::from_le_bytes(body[48..52].try_into().unwrap()),
            stats.total_rx_air_time_secs
        );
        assert_eq!(
            &body[52..56],
            &0x3132_3334u32.to_le_bytes(),
            "the last field lands at 52"
        );
    }

    #[test]
    fn the_clock_and_telemetry_replies_are_their_exact_lengths() {
        let c = clock_reply(0x1111_2222, 0x3333_4444, 0);
        assert_eq!(c, [0x22, 0x22, 0x11, 0x11, 0x44, 0x44, 0x33, 0x33, 0x00]);
        let t = telemetry_reply(0x5566_7788);
        assert_eq!(
            t,
            0x5566_7788u32.to_le_bytes(),
            "no sensors: an empty LPP buffer"
        );
    }

    #[test]
    fn the_neighbours_reply_counts_total_and_results_and_caps_entries() {
        let entries: Vec<NeighbourEntry> = (0..40)
            .map(|i| NeighbourEntry {
                pubkey: [i as u8; 32],
                heard_secs_ago: 100 + i,
                snr4: -(i as i8),
            })
            .collect();
        let reply = neighbours_reply(0x99, 57, 1, &entries);
        // prefix 1 + 4 + 1 = 6 bytes per entry; 130 // 6 = 21 fit.
        let results = u16::from_le_bytes(reply[6..8].try_into().unwrap());
        assert_eq!(results, 21, "the 130-byte results buffer is firmware's");
        assert_eq!(u16::from_le_bytes(reply[4..6].try_into().unwrap()), 57);
        assert_eq!(reply.len(), 8 + 21 * 6);
        assert_eq!(&reply[8..9], &[0], "the first entry's prefix");
        assert_eq!(u32::from_le_bytes(reply[9..13].try_into().unwrap()), 100);
        assert_eq!(reply[13], -(0i8) as u8);
        // A prefix longer than 32 clamps like firmware's.
        let clamped = neighbours_reply(0, 0, 200, &entries[..1]);
        assert_eq!(clamped.len(), 8 + 32 + 4 + 1);
    }

    #[test]
    fn a_flood_unicast_frame_declares_the_hash_size_and_carries_no_path() {
        let s = secret();
        let frame = build_unicast_frame(
            PT_RESPONSE,
            0xCD,
            0xAB,
            &s,
            b"reply body",
            ReplyRoute::Flood { hash_size: 1 },
        )
        .expect("frames");
        assert_eq!(frame[0], (PT_RESPONSE << 2) | ROUTE_FLOOD);
        assert_eq!(frame[1], 0, "size 1, count 0");
        assert_eq!(frame[2], 0xCD, "dest hash first");
        assert_eq!(frame[3], 0xAB, "then src");
        let open = mac_then_decrypt(&s, &frame[4..]).expect("the reply opens");
        assert_eq!(&open[..10], b"reply body");
        assert!(
            build_unicast_frame(
                PT_RESPONSE,
                0,
                0,
                &s,
                b"x",
                ReplyRoute::Flood { hash_size: 0 }
            )
            .is_none(),
            "sendFlood refuses size 0"
        );
        assert!(
            build_unicast_frame(
                PT_RESPONSE,
                0,
                0,
                &s,
                b"x",
                ReplyRoute::Flood { hash_size: 4 }
            )
            .is_none(),
            "and above 3"
        );
        assert!(
            build_unicast_frame(
                PT_ADVERT,
                0,
                0,
                &s,
                b"x",
                ReplyRoute::Flood { hash_size: 1 }
            )
            .is_none(),
            "only the three datagram types ride createDatagram"
        );
    }

    #[test]
    fn a_direct_frame_copies_the_supplied_path_verbatim() {
        let s = secret();
        // One 1-byte-hash entry: path_len byte 0x00, size 1, count 0... use a
        // two-entry path instead: size 1 => ((1-1)<<6)|2 = 0x02.
        let frame = build_unicast_frame(
            PT_RESPONSE,
            0x11,
            0x22,
            &s,
            b"direct reply",
            ReplyRoute::Direct {
                path_len: 0x02,
                path: &[0xB4, 0x35],
            },
        )
        .expect("frames");
        assert_eq!(frame[0], (PT_RESPONSE << 2) | ROUTE_DIRECT);
        assert_eq!(
            &frame[1..4],
            &[0x02, 0xB4, 0x35],
            "the path rides the header"
        );
        assert!(
            build_unicast_frame(
                PT_RESPONSE,
                0,
                0,
                &s,
                b"x",
                ReplyRoute::Direct {
                    path_len: 0xC0,
                    path: &[],
                }
            )
            .is_none(),
            "the reserved size-4 encoding is refused"
        );
    }

    #[test]
    fn a_path_return_bundles_the_response_and_keeps_the_return_path() {
        let s = secret();
        let frame = build_path_return_frame(
            0xCD,
            0xAB,
            &s,
            0x01,        // one 1-byte-hash entry
            &[0x7D],     // the path we heard the request on
            PT_RESPONSE, // the bundled extra type
            b"\x01\x00\x00\x00body",
            ReplyRoute::Flood { hash_size: 1 },
        )
        .expect("frames");
        assert_eq!(frame[0], (PT_PATH << 2) | ROUTE_FLOOD);
        assert_eq!(
            frame[1], 0x00,
            "the frame's own path is empty; hash size 1 is declared in the byte, and the \
             return path rides inside the sealed interior"
        );
        assert_eq!(&frame[2..4], &[0xCD, 0xAB]);
        let inner = mac_then_decrypt(&s, &frame[4..]).expect("opens");
        assert_eq!(inner[0], 0x01, "the inner path_len byte");
        assert_eq!(inner[1], 0x7D, "the return path survives");
        assert_eq!(inner[2], PT_RESPONSE, "the extra type");
        assert_eq!(
            &inner[3..11],
            b"\x01\x00\x00\x00body",
            "the bundled response"
        );
        assert!(
            inner[11..].iter().all(|&z| z == 0),
            "the tail is zero padding, as MACThenDecrypt returns it"
        );
        assert!(
            build_path_return_frame(
                0,
                0,
                &s,
                0,
                &[],
                PT_RESPONSE,
                b"",
                ReplyRoute::Flood { hash_size: 1 }
            )
            .is_none(),
            "a bare path return is not originated here"
        );
        // An interior past MAX_COMBINED_PATH is refused, like createPathReturn's.
        let big = vec![0u8; MAX_COMBINED_PATH]; // path_len 0x00 => empty path, so the extra alone must overflow
        assert!(build_path_return_frame(
            0,
            0,
            &s,
            0x00,
            &[],
            PT_RESPONSE,
            &big,
            ReplyRoute::Flood { hash_size: 1 }
        )
        .is_none());
    }

    #[test]
    fn an_overlong_plaintext_is_refused_before_the_radio_sees_it() {
        let s = secret();
        let ok = vec![0u8; MAX_UNICAST_PLAINTEXT];
        assert!(build_unicast_frame(
            PT_RESPONSE,
            0,
            0,
            &s,
            &ok,
            ReplyRoute::Flood { hash_size: 1 }
        )
        .is_some());
        let too_long = vec![0u8; MAX_UNICAST_PLAINTEXT + 1];
        assert!(build_unicast_frame(
            PT_RESPONSE,
            0,
            0,
            &s,
            &too_long,
            ReplyRoute::Flood { hash_size: 1 }
        )
        .is_none());
    }
}
