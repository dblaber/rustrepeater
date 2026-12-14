//! The Meshtastic MQTT uplink frame: a `ServiceEnvelope` protobuf, exactly as
//! firmware encodes and publishes it.
//!
//! This is the type that makes a rustrepeater uplink readable by everything
//! else on a Meshtastic broker. The contract is read out of the firmware tree
//! in `references/firmware`, not from memory:
//!
//! * `src/mqtt/MQTT.cpp:807-819` builds
//!   `ServiceEnvelope{packet, channel_id, gateway_id}`, encodes it with
//!   `pb_encode_to_bytes` and publishes the **binary** result — not base64, not
//!   JSON — to `cryptTopic + channelId + "/" + nodeId` with `retained = false`.
//! * `src/mqtt/MQTT.cpp:406-407` sets `cryptTopic = root + "/2/e/"`, so the
//!   whole topic is `<root>/2/e/<channel name>/<our !nodeid>`.
//! * `src/mqtt/MQTT.cpp:789-790`: with `encryption_enabled` the packet that
//!   goes in is `mp_encrypted` — the frame **as heard**, its AES-CTR ciphertext
//!   untouched. `encryption_enabled` is what the app labels "Send encrypted
//!   packets to MQTT", and it is why a gateway can uplink traffic it cannot
//!   read.
//! * `src/mqtt/MQTT.cpp:792-802`: without it, the `decoded` variant is
//!   published, and a packet this gateway cannot decrypt publishes **nothing**
//!   ("nothing, pkt not decrypted") rather than a row with an empty payload.
//! * `src/mesh/generated/meshtastic/mqtt.pb.h:74-76` fixes the envelope's field
//!   numbers (packet 1, channel_id 2, gateway_id 3) and
//!   `mesh.pb.h:2380-2399` the packet's (from 1, to 2, channel 3, decoded 4,
//!   encrypted 5, id 6, rx_time 7, rx_snr 8, hop_limit 9, rx_rssi 12,
//!   hop_start 15).
//!
//! The encoder is hand-rolled, like [`crate::identity`]'s: proto3 on the wire is
//! a tag/value stream and this crate already writes NodeInfo with it, so adding
//! a protobuf dependency to publish one message would cost more than it saves.
//! Being hand-rolled is only defensible if it is graded against a real encoder,
//! so the tests in this module assert byte equality with vectors produced by
//! `meshtastic.mqtt_pb2` (the official generated Python bindings) — see
//! `tools/mqtt-envelope-oracle/check.sh` for how to re-generate them.
//!
//! Two wire details that a hand-rolled encoder gets wrong quietly, both pinned
//! by a test below: `rx_snr` is a `float` (wire type 5, 4 bytes little-endian
//! IEEE-754), while `rx_rssi` is an `int32` — a varint, and a **negative** int32
//! is sign-extended to 64 bits, so −55 dBm is ten bytes, not one.

use crate::identity::varint;

/// The payload half of [`Heard`]: one of the two shapes firmware publishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AirPayload {
    /// The ciphertext exactly as it arrived after the 16-byte radio header.
    /// What `encryption_enabled` puts on the bus.
    Encrypted(Vec<u8>),
    /// What we decrypted it to. What firmware puts on the bus when
    /// `encryption_enabled` is off — and only when it could decrypt.
    Decoded { portnum: u32, payload: Vec<u8> },
}

/// One frame this radio heard, in the fields `MeshPacket` carries.
///
/// Every `Option` here is a measurement, not a formatting choice: a field whose
/// value we did not observe is **absent**, and proto3 omits absent scalars, so a
/// consumer sees the same bytes it would see from a node that also did not
/// measure it. An invented `0` would read as "this frame arrived at signal
/// strength 0" on the receiving side.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// The sender's node number, from the radio header.
    pub from: u32,
    /// The destination node number (broadcast is `u32::MAX`).
    pub to: u32,
    /// The packet id, from the radio header. Firmware's AES-CTR nonce is built
    /// from `from` and this, so the two must agree with the ciphertext.
    pub id: u32,
    /// Firmware's *channel index* (its position in the device's channel array).
    /// A gateway that does not hold the sender's channel list does not know it:
    /// `None` omits the field, which is what proto3 does with 0 anyway.
    pub channel_index: Option<u8>,
    pub hop_limit: Option<u8>,
    pub hop_start: Option<u8>,
    /// Unix second this frame was received.
    pub rx_time: Option<u32>,
    pub snr_db: Option<f32>,
    pub rssi_dbm: Option<i32>,
    pub payload: AirPayload,
}

/// Encode `ServiceEnvelope{packet, channel_id, gateway_id}`.
///
/// `channel_id` is firmware's `channels.getGlobalId(chIndex)` — the channel
/// **name** as configured (`"LongFast"` for the default channel, `"PKI"` for a
/// PKI-encrypted one), which is also the name segment of the topic.
/// `gateway_id` is this node's `!<8 hex>` id, and must be the same string the
/// topic ends with.
pub fn service_envelope(heard: &Heard, channel_id: &str, gateway_id: &str) -> Vec<u8> {
    let mut packet = Vec::with_capacity(64);
    // Field order follows the field numbers, which is what both nanopb and the
    // generated bindings emit; a consumer must not have to care, but matching
    // it is what lets the encoder be graded byte-for-byte.
    field_fixed32(&mut packet, 1, heard.from);
    field_fixed32(&mut packet, 2, heard.to);
    field_varint(
        &mut packet,
        3,
        heard.channel_index.map(u32::from).unwrap_or(0),
    );
    if let AirPayload::Decoded { portnum, payload } = &heard.payload {
        let mut data = Vec::with_capacity(payload.len() + 8);
        field_varint(&mut data, 1, *portnum);
        field_bytes(&mut data, 2, payload);
        field_embedded(&mut packet, 4, &data);
    }
    if let AirPayload::Encrypted(ct) = &heard.payload {
        field_bytes(&mut packet, 5, ct);
    }
    field_fixed32(&mut packet, 6, heard.id);
    if let Some(t) = heard.rx_time {
        field_fixed32_present(&mut packet, 7, t);
    }
    if let Some(snr) = heard.snr_db {
        field_float(&mut packet, 8, snr);
    }
    if let Some(hops) = heard.hop_limit {
        field_varint(&mut packet, 9, u32::from(hops));
    }
    if let Some(rssi) = heard.rssi_dbm {
        field_int32(&mut packet, 12, rssi);
    }
    if let Some(start) = heard.hop_start {
        field_varint(&mut packet, 15, u32::from(start));
    }

    let mut out = Vec::with_capacity(packet.len() + channel_id.len() + gateway_id.len() + 16);
    field_embedded(&mut out, 1, &packet);
    field_string(&mut out, 2, channel_id);
    field_string(&mut out, 3, gateway_id);
    out
}

/// A field's key on the wire: `number << 3 | wire_type`. Named because the wire
/// type is part of the value and `| 0` on its own reads like a mistake.
fn tag(number: u32, wire_type: u32) -> u64 {
    u64::from((number << 3) | wire_type)
}

/// A proto3 zero is absent, which is what both nanopb and the generated bindings
/// emit — so an unmeasured field is not encoded at all rather than sent as 0.
fn field_varint(out: &mut Vec<u8>, number: u32, value: u32) {
    if value != 0 {
        out.extend(varint(tag(number, 0)));
        out.extend(varint(u64::from(value)));
    }
}

/// An `int32` on the wire is a varint sign-extended to 64 bits: −55 is
/// `c9 ff ff ff ff ff ff ff ff 01`. Truncating it to four bytes instead is the
/// quiet bug this function exists to prevent, and it is why `rx_rssi` is not
/// encoded like the `uint32`s around it.
fn field_int32(out: &mut Vec<u8>, number: u32, value: i32) {
    if value == 0 {
        return;
    }
    out.extend(varint(tag(number, 0)));
    out.extend(varint(value as i64 as u64));
}

/// Wire type 5, emitted only when non-zero: `from`/`to`/`id` are never 0 in a
/// real frame, and a zero one would be indistinguishable from an absent one to
/// a proto3 consumer anyway.
fn field_fixed32(out: &mut Vec<u8>, number: u32, value: u32) {
    if value != 0 {
        field_fixed32_present(out, number, value);
    }
}

fn field_fixed32_present(out: &mut Vec<u8>, number: u32, value: u32) {
    out.extend(varint(tag(number, 5)));
    out.extend(value.to_le_bytes());
}

/// `float rx_snr`: wire type 5, four bytes of IEEE-754. Zero is emitted when it
/// was measured, because a frame at exactly 0 dB is a real (and interesting)
/// reading — presence is carried by the `Option`, not by the value.
fn field_float(out: &mut Vec<u8>, number: u32, value: f32) {
    out.extend(varint(tag(number, 5)));
    out.extend(value.to_le_bytes());
}

fn field_bytes(out: &mut Vec<u8>, number: u32, value: &[u8]) {
    if value.is_empty() {
        return;
    }
    out.extend(varint(tag(number, 2)));
    out.extend(varint(value.len() as u64));
    out.extend_from_slice(value);
}

fn field_string(out: &mut Vec<u8>, number: u32, value: &str) {
    field_bytes(out, number, value.as_bytes());
}

fn field_embedded(out: &mut Vec<u8>, number: u32, value: &[u8]) {
    out.extend(varint(tag(number, 2)));
    out.extend(varint(value.len() as u64));
    out.extend_from_slice(value);
}

/// The `!<8 lowercase hex>` form of a node number: what firmware's
/// `NodeDB::getNodeId()` returns, what both the topic's last segment and
/// `ServiceEnvelope.gateway_id` carry, and what every consumer resolves a node
/// by. Fixed width matters — `!f00d1a2b`, never `!f00d1a2`.
pub fn node_id(node: u32) -> String {
    format!("!{node:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encrypted_frame() -> Heard {
        Heard {
            from: 0x1234_5678,
            to: u32::MAX,
            id: 0xABCD_EF01,
            channel_index: Some(0),
            hop_limit: Some(3),
            hop_start: Some(7),
            rx_time: Some(1_764_000_000),
            snr_db: Some(8.25),
            rssi_dbm: Some(-55),
            payload: AirPayload::Encrypted(vec![0x01, 0x02, 0x03]),
        }
    }

    /// `meshtastic.mqtt_pb2`, Python protobuf 5.x, the fields above:
    ///
    /// ```text
    /// e = mqtt_pb2.ServiceEnvelope()
    /// setattr(e.packet, "from", 0x12345678); e.packet.to = 0xFFFFFFFF
    /// e.packet.id = 0xABCDEF01; e.packet.channel = 0
    /// e.packet.hop_limit = 3; e.packet.hop_start = 7
    /// e.packet.rx_time = 1764000000; e.packet.encrypted = b"\x01\x02\x03"
    /// e.packet.rx_snr = 8.25; e.packet.rx_rssi = -55
    /// e.channel_id = "LongFast"; e.gateway_id = "!f00d1a2b"
    /// e.SerializeToString().hex()
    /// ```
    const ORACLE_ENCRYPTED: &str = "0a2d0d7856341215ffffffff2a030102033501efcdab3d0081246945\
        00000441480360c9ffffffffffffffff01780712084c6f6e67466173741a09216630306431613262";

    #[test]
    fn the_encrypted_uplink_is_byte_identical_to_the_official_encoder() {
        let got = service_envelope(&encrypted_frame(), "LongFast", "!f00d1a2b");
        let want = hex(ORACLE_ENCRYPTED);
        assert_eq!(
            got,
            want,
            "our bytes: {}\noracle:    {ORACLE_ENCRYPTED}",
            hex_of(&got)
        );
    }

    /// The same frame through a consumer's decoder reads back as what we heard:
    /// the ciphertext is the as-heard bytes, so `encryption_enabled` uplinks do
    /// not require us to hold the key — and cannot leak a plaintext we never
    /// had.
    #[test]
    fn an_encrypted_envelope_carries_the_ciphertext_untouched() {
        let ct = [0xde, 0xad, 0xbe, 0xef];
        let mut h = encrypted_frame();
        h.payload = AirPayload::Encrypted(ct.to_vec());
        let wire = service_envelope(&h, "LongFast", "!f00d1a2b");
        // Tag 0x2a (field 5, wire 2) + length 4 + the four bytes, verbatim: a
        // consumer with no key gets the same ciphertext the air had.
        let at = wire
            .windows(6)
            .position(|w| w[0] == 0x2a && w[1] == 4 && w[2..] == ct)
            .expect("the ciphertext must appear verbatim after its tag and length");
        assert_eq!(&wire[at + 2..at + 6], &ct);
    }

    /// The `decoded` variant, same oracle:
    ///
    /// ```text
    /// e2.packet.decoded.portnum = 1; e2.packet.decoded.payload = b"hello"
    /// ```
    const ORACLE_DECODED: &str = "0a1e0db63f894015ffffffff22090801120568656c6c6f3544332211\
        480578071203646d621a09216630306431613262";

    #[test]
    fn the_decoded_uplink_is_byte_identical_to_the_official_encoder() {
        let mut h = encrypted_frame();
        h.from = 0x4089_3FB6;
        h.id = 0x1122_3344;
        h.channel_index = None;
        h.hop_limit = Some(5);
        // The oracle vector sets no rx_time and reads no signal level, so the
        // frame under test must not either — that is half of what makes it
        // byte-comparable.
        h.rx_time = None;
        h.snr_db = None;
        h.rssi_dbm = None;
        h.payload = AirPayload::Decoded {
            portnum: 1,
            payload: b"hello".to_vec(),
        };
        let got = service_envelope(&h, "dmb", "!f00d1a2b");
        assert_eq!(got, hex(ORACLE_DECODED), "our bytes: {}", hex_of(&got));
    }

    /// A measurement we did not make must not appear at all. An invented 0 dBm
    /// would tell a listener the frame arrived at the noise floor; an invented
    /// rx_time would tell them a frame from 1970.
    #[test]
    fn a_field_that_was_not_measured_is_absent_not_zero() {
        let h = Heard {
            from: 0x4089_3FB6,
            to: u32::MAX,
            id: 7,
            channel_index: None,
            hop_limit: None,
            hop_start: None,
            rx_time: None,
            snr_db: None,
            rssi_dbm: None,
            payload: AirPayload::Encrypted(vec![0x11]),
        };
        let wire = service_envelope(&h, "0x9c", "!f00d1a2b");
        // from + to + encrypted + id, and nothing else. This is a third oracle
        // vector (`meshtastic.mqtt_pb2`, same frame): exact equality is the
        // assertion, because scanning for a stray tag byte would false-positive
        // on data anyway — this frame's channel name "0x9c" contains 0x78,
        // which is also hop_start's tag.
        assert_eq!(
            wire,
            hex("0a120db63f894015ffffffff2a011135070000001204307839631a09216630306431613262"),
            "our bytes: {}",
            hex_of(&wire)
        );
    }

    /// The negative-rssi varint is the one place a hand-rolled proto3 writer
    /// most often differs from a real one, so it is asserted on its own.
    #[test]
    fn a_negative_rssi_is_a_ten_byte_sign_extended_varint() {
        let mut out = Vec::new();
        field_int32(&mut out, 12, -55);
        assert_eq!(out[0], 0x60, "field 12, wire type 0");
        assert_eq!(
            &out[1..],
            &[0xc9, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
            "an int32 is sign-extended to 64 bits on the wire"
        );
        let mut zero = Vec::new();
        field_int32(&mut zero, 12, 0);
        assert!(zero.is_empty(), "proto3: a zero scalar is absent");
    }

    /// A `float` is four bytes of IEEE-754, and unlike the scalars around it a
    /// measured 0.0 dB is emitted rather than dropped.
    #[test]
    fn a_measured_zero_snr_is_still_emitted() {
        let wire = service_envelope(
            &Heard {
                snr_db: Some(0.0),
                rssi_dbm: Some(0),
                ..encrypted_frame()
            },
            "LongFast",
            "!f00d1a2b",
        );
        assert!(
            wire.windows(5)
                .any(|w| w[0] == 0x45 && w[1..] == [0, 0, 0, 0]),
            "a 0.0 dB SNR that was measured must be on the wire"
        );
    }

    /// The gateway segment of a firmware topic and the envelope's `gateway_id`
    /// are the same string (`MQTT.cpp:805-815` uses one `nodeId` for both), and
    /// `!` plus eight lowercase hex digits is the only form a client resolves.
    #[test]
    fn a_gateway_id_is_the_bang_form_of_a_node_number() {
        assert_eq!(node_id(0xF00D_1A2B), "!f00d1a2b");
        assert_eq!(node_id(0), "!00000000");
        assert_eq!(node_id(0xFF).len(), 9, "always eight hex digits");
    }

    fn hex(text: &str) -> Vec<u8> {
        let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        (0..clean.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap())
            .collect()
    }

    fn hex_of(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
