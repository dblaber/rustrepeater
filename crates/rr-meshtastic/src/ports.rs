//! What a Meshtastic portnum *means*, and the port-specific decode this daemon
//! performs on a payload a channel key opened.
//!
//! The reason this module exists is the operator's complaint about the snoop
//! viewer: a dialog that shows `portnum=1` and a protobuf field dump tells an
//! operator nothing. `portnum` is an enum, `Data.payload` is a message whose
//! schema belongs to that enum, and both are knowable from firmware's own
//! generated headers — so the daemon should say `TEXT_MESSAGE_APP` and the
//! text, and say *"port 67 (TELEMETRY_APP), 24 bytes, not decoded by this
//! daemon"* when it cannot. Never silence, never a fake decode.
//!
//! Every field number here is read out of the firmware tree, not from memory.
//! `references/firmware/src/mesh/protobufs` is not checked out on this host, so
//! the in-tree citation is the generated nanopb header, whose `_tag` defines
//! are the field numbers verbatim:
//!
//! * `src/mesh/generated/meshtastic/portnums.pb.h:25-187` — the whole `PortNum`
//!   enum, and the comment above each value that says what it carries.
//! * `src/mesh/generated/meshtastic/mesh.pb.h:2325-2334` — `Data`: portnum 1,
//!   payload 2, want_response 3, dest 4, source 5, request_id 6, reply_id 7,
//!   emoji 8, bitfield 9, xeddsa_signature 10.
//! * `mesh.pb.h:2285-2307` — `Position`: latitude_i 1, longitude_i 2, altitude
//!   3, time 4, location_source 5, altitude_source 6, altitude_hae 9,
//!   precision_bits 23.
//! * `mesh.pb.h:2308-2316` — `User`: id 1, long_name 2, short_name 3, macaddr 4
//!   (deprecated), hw_model 5, is_licensed 6, role 7, public_key 8.
//! * `mesh.pb.h:2317-2320` — `RouteDiscovery`: route 1, snr_towards 2,
//!   route_back 3, snr_back 4.
//! * `mesh.pb.h:2321-2324` — `Routing`: route_request 1, route_reply 2,
//!   error_reason 3 (`oneof variant`, so at most one is on the wire).
//! * `mesh.pb.h:2362-2374` — `Waypoint`: id 1, latitude_i 2, longitude_i 3,
//!   expire 4, locked_to 5, name 6, description 7, icon 8.
//! * `mesh.pb.h:495-516` (`LocSource`/`AltSource`), `:523-561`
//!   (`Routing.Error`), `:27-366` (`HardwareModel`), and
//!   `config.pb.h:19-74` (`Config.DeviceConfig.Role`) — the enums.
//!
//! The header gives numbers, not wire types, so the *types* are cited to the
//! `.proto` the header was generated from — the vendored copy at
//! `/home/dmb/Projects/corruptedmesh/protobufs/meshtastic/mesh.proto`
//! (`latitude_i` is `sfixed32` at `:27`, `longitude_i` `:32`, `altitude`
//! `int32` `:37`, `time` `fixed32` `:45`, `Data.payload` `bytes` `:1220`,
//! `RouteDiscovery.route` `repeated fixed32` `:1065`). The reader below does not
//! need a schema to *walk* a message — the wire type is in the tag byte — so a
//! field whose type we did not transcribe still shows up in the tree with its
//! number and wire type; only the *interpretation* needs the schema.
//!
//! Like [`crate::envelope`] and [`crate::identity`], this is hand-rolled: the
//! workspace has no protobuf dependency and one small reader does not justify
//! adding one. It is a *reader*, and it is graded against bytes the firmware
//! writer produces — [`crate::crypto::data_packet`],
//! [`crate::identity::user_payload`] and a captured `ServiceEnvelope` — so a
//! drift here fails a test rather than making the dashboard lie.

use std::borrow::Cow;

/// One portnum: firmware's name for it, and what firmware says it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Portnum {
    /// The integer off the wire.
    pub number: u32,
    /// Firmware's enum name, or `UNKNOWN_PORTNUM_<n>` for a value this firmware
    /// version does not name. A number alone is what the operator complained
    /// about; a name we invented would be a claim.
    pub name: String,
    /// One line, from the comment firmware puts above the enum value. For an
    /// unknown port, what that means rather than a guess at the schema.
    pub carries: String,
    /// Whether firmware names this port at all — the difference between "we do
    /// not decode this port" and "this port does not exist in this firmware".
    pub known: bool,
}

/// `(number, NAME, what firmware's comment says it carries)` — every row is
/// `portnums.pb.h`, whose line is cited beside it. The wording is condensed
/// from firmware's own comment; the `ENCODING:` line it spells out is kept
/// because that is what tells us whether a payload is text or a message.
const PORTNUMS: &[(u32, &str, &str)] = &[
    (0, "UNKNOWN_APP", "a message the mesh does not understand (deprecated, formerly OPAQUE); binary undefined (portnums.pb.h:30)"),
    (1, "TEXT_MESSAGE_APP", "a UTF-8 text message, the one every node can show (portnums.pb.h:35)"),
    (2, "REMOTE_HARDWARE_APP", "a GPIO/pin control message, `HardwareMessage` (portnums.pb.h:39)"),
    (3, "POSITION_APP", "a node's position: a `Position` message (portnums.pb.h:43)"),
    (4, "NODEINFO_APP", "a node's identity: a `User` message — long name, short name, hardware model (portnums.pb.h:47)"),
    (5, "ROUTING_APP", "mesh protocol control: a `Routing` message — a route request/reply, or a delivery failure/acknowledgement (portnums.pb.h:51)"),
    (6, "ADMIN_APP", "admin control: an `AdminMessage` (portnums.pb.h:55)"),
    (7, "TEXT_MESSAGE_COMPRESSED_APP", "a text message compressed with Unishox2; firmware decompresses it to port 1 (portnums.pb.h:61)"),
    (8, "WAYPOINT_APP", "a named location: a `Waypoint` message (portnums.pb.h:65)"),
    (9, "AUDIO_APP", "codec2 audio frames, 2.4 GHz bandwidths only (portnums.pb.h:71)"),
    (10, "DETECTION_SENSOR_APP", "text, from the detection-sensor module (portnums.pb.h:74)"),
    (11, "ALERT_APP", "text, for a critical alert the recipient does not confirm (portnums.pb.h:76)"),
    (12, "KEY_VERIFICATION_APP", "safety-number key verification (portnums.pb.h:78)"),
    (13, "REMOTE_SHELL_APP", "primitive remote shell access (portnums.pb.h:80)"),
    (32, "REPLY_APP", "a ping service: replies to anything it receives, ASCII text (portnums.pb.h:84)"),
    (33, "IP_TUNNEL_APP", "an IP packet, for the python IP tunnel (portnums.pb.h:87)"),
    (34, "PAXCOUNTER_APP", "a people count: protobuf (portnums.pb.h:90)"),
    (35, "STORE_FORWARD_PLUSPLUS_APP", "a Git-style chain of stored messages, protobuf (portnums.pb.h:95)"),
    (36, "NODE_STATUS_APP", "a node's extra status string, protobuf (portnums.pb.h:100)"),
    (37, "MESH_BEACON_APP", "a beacon: a text message plus optional channel/preset offers, protobuf (portnums.pb.h:105)"),
    (38, "PAGING_APP", "acknowledged paging: a `PagingPacket` — someone is expected to confirm they saw it (portnums.pb.h:111)"),
    (64, "SERIAL_APP", "bytes from a node's hardware serial port; binary undefined (portnums.pb.h:118)"),
    (65, "STORE_FORWARD_APP", "store-and-forward requests and replies, protobuf (portnums.pb.h:122)"),
    (66, "RANGE_TEST_APP", "a range-test exchange, ASCII text (portnums.pb.h:126)"),
    (67, "TELEMETRY_APP", "device telemetry: a `Telemetry` message (portnums.pb.h:130)"),
    (68, "ZPS_APP", "estimated position without a GPS: arrays of int64 (portnums.pb.h:135)"),
    (69, "SIMULATOR_APP", "native-app simulator traffic, protobuf (portnums.pb.h:141)"),
    (70, "TRACEROUTE_APP", "a route a packet would take: a `RouteDiscovery` message (portnums.pb.h:145)"),
    (71, "NEIGHBORINFO_APP", "a node's neighbour list, protobuf (portnums.pb.h:148)"),
    (72, "ATAK_PLUGIN", "a payload from the official Meshtastic ATAK plugin (portnums.pb.h:151)"),
    (73, "MAP_REPORT_APP", "unencrypted node information for a map over MQTT (portnums.pb.h:153)"),
    (74, "POWERSTRESS_APP", "power-consumption test traffic (portnums.pb.h:155)"),
    (75, "LORAWAN_BRIDGE", "a LoRaWAN payload: `LoRaWANBridge` (portnums.pb.h:158)"),
    (76, "RETICULUM_TUNNEL_APP", "a fragmented Reticulum Network Stack packet (portnums.pb.h:161)"),
    (77, "CAYENNE_APP", "Cayenne Low Power Payload, arbitrary sensor telemetry (portnums.pb.h:165)"),
    (78, "ATAK_PLUGIN_V2", "an ATAK plugin payload as `TAKPacketV2`, zstd-dictionary compressed (portnums.pb.h:169)"),
    (79, "LORA_OTA_APP", "signed firmware updates over LoRa: ota-common transport frames (portnums.pb.h:173)"),
    (112, "GROUPALARM_APP", "GroupAlarm messages between nodes and companion apps (portnums.pb.h:177)"),
    (256, "PRIVATE_APP", "a private application's own payload (portnums.pb.h:181)"),
    (257, "ATAK_FORWARDER", "an ATAK forwarder payload, libcotshrink (portnums.pb.h:184)"),
];

/// Firmware's name for a portnum, with what it carries. An unnamed value is
/// reported as `UNKNOWN_PORTNUM_<n>` and `known: false`, which is a different
/// fact from "this daemon does not decode it" and is stated as one.
pub fn portnum(number: u32) -> Portnum {
    match PORTNUMS.iter().find(|(n, _, _)| *n == number) {
        Some((_, name, carries)) => Portnum {
            number,
            name: (*name).to_string(),
            carries: (*carries).to_string(),
            known: true,
        },
        None => Portnum {
            number,
            name: format!("UNKNOWN_PORTNUM_{number}"),
            carries: "no portnum this firmware version names (the enum runs to \
                      `PortNum.MAX` = 511, portnums.pb.h:186)"
                .to_string(),
            known: false,
        },
    }
}

/// The ports whose payload *is* the message text, per firmware's own
/// `ENCODING:` comment — UTF-8 or ASCII plaintext, not a protobuf. Showing a
/// field tree for these would be the exact thing the operator objected to.
pub fn is_text_port(number: u32) -> bool {
    matches!(number, 1 | 10 | 11 | 32 | 66)
}

/// The semantic bucket a portnum belongs in, for the snoop feed. This is the
/// port's own kind, not "did a channel open it": an encrypted `POSITION_APP`
/// and a decrypted one are both `position`.
///
/// `1`, `10`, `11`, `32` and `66` are plaintext per firmware's own `ENCODING:`
/// comment. `7` (`TEXT_MESSAGE_COMPRESSED_APP`) is text too, but compressed
/// with Unishox2 — firmware decompresses it to port 1, and this daemon does
/// **not** decompress it, so [`kind`] says `text` while [`decode`] answers
/// [`Decoded::Undecoded`] and the feed shows the bytes undecoded rather than
/// pretending the payload is plaintext.
pub fn kind(number: u32) -> &'static str {
    match number {
        1 | 7 | 10 | 11 | 32 | 66 => "text",
        3 => "position",
        4 => "nodeinfo",
        5 => "routing",
        6 => "admin",
        8 => "waypoint",
        67 => "telemetry",
        70 => "traceroute",
        _ => "packet",
    }
}

/// Which message a port's payload holds, when it holds one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Msg {
    /// `mesh.proto.Data` — the envelope a Meshtastic frame's payload sits in.
    Data,
    /// `mesh.proto.Position` (`POSITION_APP`).
    Position,
    /// `mesh.proto.User` (`NODEINFO_APP`).
    User,
    /// `mesh.proto.Routing` (`ROUTING_APP`).
    Routing,
    /// `mesh.proto.RouteDiscovery` (`TRACEROUTE_APP`, and inside `Routing`).
    RouteDiscovery,
    /// `mesh.proto.Waypoint` (`WAYPOINT_APP`).
    Waypoint,
}

impl Msg {
    /// The message name as firmware's `.proto` spells it, so a structure dump
    /// can be read against the schema it came from.
    pub fn as_str(self) -> &'static str {
        match self {
            Msg::Data => "mesh.proto.Data",
            Msg::Position => "mesh.proto.Position",
            Msg::User => "mesh.proto.User",
            Msg::Routing => "mesh.proto.Routing",
            Msg::RouteDiscovery => "mesh.proto.RouteDiscovery",
            Msg::Waypoint => "mesh.proto.Waypoint",
        }
    }
}

/// The message a port's payload is, or `None` when firmware's comment says the
/// payload is not a message this daemon has a schema for.
pub fn payload_message(number: u32) -> Option<Msg> {
    match number {
        3 => Some(Msg::Position),
        4 => Some(Msg::User),
        5 => Some(Msg::Routing),
        8 => Some(Msg::Waypoint),
        70 => Some(Msg::RouteDiscovery),
        _ => None,
    }
}

/// The wire type in a tag byte: `number << 3 | wire_type`. Groups (3 and 4) are
/// a deprecated encoding nothing in this protocol emits, so they are a parse
/// failure rather than a shape the viewer has to guess at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    Varint,
    Fixed64,
    LengthDelimited,
    Fixed32,
}

impl Wire {
    /// The name the structure section prints. These are the protobuf names, so
    /// an operator reading firmware's `.proto` sees the same words.
    pub fn as_str(self) -> &'static str {
        match self {
            Wire::Varint => "varint",
            Wire::Fixed64 => "fixed64",
            Wire::LengthDelimited => "bytes",
            Wire::Fixed32 => "fixed32",
        }
    }

    fn from_tag(wt: u8) -> Option<Self> {
        match wt {
            0 => Some(Wire::Varint),
            1 => Some(Wire::Fixed64),
            2 => Some(Wire::LengthDelimited),
            5 => Some(Wire::Fixed32),
            _ => None,
        }
    }
}

/// One field's value, exactly as the wire carried it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Varint(u64),
    Fixed64(u64),
    /// Wire type 5, four bytes. Kept unsigned: whether it is a `uint32`, a
    /// `fixed32`, an `sfixed32` or a `float` is the schema's business, and the
    /// schema is applied where it is known and not invented where it is not.
    Fixed32(u32),
    Bytes(Vec<u8>),
}

impl Value {
    /// The bytes of a length-delimited field.
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// A varint read as a signed value: an `int32`/`int64` negative is
    /// sign-extended to 64 bits on the wire (see [`crate::envelope`]'s
    /// `field_int32`), so the top bits being set is the negative case.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Varint(v) => Some(*v as i64),
            Value::Fixed32(v) => Some(*v as i32 as i64),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Varint(v) => Some(*v),
            Value::Fixed32(v) => Some(u64::from(*v)),
            Value::Fixed64(v) => Some(*v),
            _ => None,
        }
    }

    /// An `sfixed32`/`fixed32`/`int32` read as a 32-bit signed value. A sender
    /// that used the varint form of `int32` (legal, and what a non-nanopb
    /// encoder emits) is accepted too rather than reported as absent.
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Value::Fixed32(v) => Some(*v as i32),
            Value::Varint(v) => Some(*v as u32 as i32),
            _ => None,
        }
    }

    /// A `float` (wire type 5, IEEE-754 little endian).
    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Value::Fixed32(v) => Some(f32::from_bits(*v)),
            _ => None,
        }
    }

    /// A `string` field: the bytes, kept as UTF-8 when they are UTF-8 and as
    /// lossy text when they are not, because a firmware node will display them
    /// either way and a blank would read as an empty name.
    pub fn as_str(&self) -> Option<Cow<'_, str>> {
        self.bytes().map(|b| String::from_utf8_lossy(b))
    }
}

/// One field of one message: number, wire type, value. `name` is added by the
/// caller from [`field_name`], so an unknown field still appears — an unnamed
/// field is information, a dropped one is a lie about what was parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub number: u32,
    pub wire: Wire,
    pub value: Value,
}

impl Field {
    pub fn name(&self, msg: Msg) -> Option<&'static str> {
        field_name(msg, self.number)
    }
}

/// Walk one message's tag/value stream. `None` means these bytes are not a
/// protobuf message — which is an answer, not a failure: it is how a text
/// payload is told apart from a message, and how a truncated one is refused
/// instead of half-decoded.
///
/// Fields are returned in wire order, and a repeated field appears once per
/// entry (or once packed), because that is what was heard.
pub fn read_message(buf: &[u8]) -> Option<Vec<Field>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < buf.len() {
        let (tag, n) = varint(&buf[i..])?;
        i += n;
        // Field numbers start at 1; a 0 tag is not a message, and accepting it
        // is how a stray NUL becomes a phantom field.
        if tag >> 3 == 0 {
            return None;
        }
        let wire = Wire::from_tag((tag & 7) as u8)?;
        let value = match wire {
            Wire::Varint => {
                let (v, n) = varint(&buf[i..])?;
                i += n;
                Value::Varint(v)
            }
            Wire::Fixed64 => {
                let b = buf.get(i..i + 8)?;
                i += 8;
                Value::Fixed64(u64::from_le_bytes(b.try_into().ok()?))
            }
            Wire::LengthDelimited => {
                let (len, n) = varint(&buf[i..])?;
                i += n;
                let end = i.checked_add(usize::try_from(len).ok()?)?;
                let b = buf.get(i..end)?;
                i = end;
                Value::Bytes(b.to_vec())
            }
            Wire::Fixed32 => {
                let b = buf.get(i..i + 4)?;
                i += 4;
                Value::Fixed32(u32::from_le_bytes(b.try_into().ok()?))
            }
        };
        out.push(Field {
            number: (tag >> 3) as u32,
            wire,
            value,
        });
    }
    Some(out)
}

/// A base-128 varint: `(value, bytes consumed)`. Ten bytes is the most a 64-bit
/// varint can be; an eleventh continuation byte is a corrupt stream.
fn varint(b: &[u8]) -> Option<(u64, usize)> {
    let mut v: u64 = 0;
    for (k, &byte) in b.iter().enumerate().take(10) {
        v |= u64::from(byte & 0x7f) << (7 * k);
        if byte & 0x80 == 0 {
            return Some((v, k + 1));
        }
    }
    None
}

/// The first field with this number. `oneof` fields are mutually exclusive on
/// the wire, so "first" is only a tie-break for a malformed sender.
pub fn field(fields: &[Field], number: u32) -> Option<&Field> {
    fields.iter().find(|f| f.number == number)
}

/// Every field with this number, in wire order — the shape of a `repeated`
/// field written one entry at a time.
pub fn fields(fields: &[Field], number: u32) -> Vec<&Field> {
    fields.iter().filter(|f| f.number == number).collect()
}

/// A `repeated fixed32` (or `repeated float`): unpacked entries, or one packed
/// length-delimited run of 4-byte elements. Both are legal proto3 and both are
/// seen — nanopb writes them one at a time, other encoders pack them.
pub fn fixed32_list(all: &[Field], number: u32) -> Vec<Value> {
    let mut out = Vec::new();
    for f in fields(all, number) {
        match &f.value {
            Value::Fixed32(v) => out.push(Value::Fixed32(*v)),
            Value::Bytes(b) if b.len() % 4 == 0 => {
                for chunk in b.chunks(4) {
                    if let Ok(w) = chunk.try_into() {
                        out.push(Value::Fixed32(u32::from_le_bytes(w)));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The field name from the generated header, cited at the top of this module.
/// `None` means this daemon's table does not cover that field of this message —
/// which the viewer prints rather than hiding.
pub fn field_name(msg: Msg, number: u32) -> Option<&'static str> {
    let table: &[(u32, &str)] = match msg {
        // mesh.pb.h:2325-2334
        Msg::Data => &[
            (1, "portnum"),
            (2, "payload"),
            (3, "want_response"),
            (4, "dest"),
            (5, "source"),
            (6, "request_id"),
            (7, "reply_id"),
            (8, "emoji"),
            (9, "bitfield"),
            (10, "xeddsa_signature"),
        ],
        // mesh.pb.h:2285-2307
        Msg::Position => &[
            (1, "latitude_i"),
            (2, "longitude_i"),
            (3, "altitude"),
            (4, "time"),
            (5, "location_source"),
            (6, "altitude_source"),
            (7, "timestamp"),
            (8, "timestamp_millis_adjust"),
            (9, "altitude_hae"),
            (10, "altitude_geoidal_separation"),
            (11, "PDOP"),
            (12, "HDOP"),
            (13, "VDOP"),
            (14, "gps_accuracy"),
            (15, "ground_speed"),
            (16, "ground_track"),
            (17, "fix_quality"),
            (18, "fix_type"),
            (19, "sats_in_view"),
            (20, "sensor_id"),
            (21, "next_update"),
            (22, "seq_number"),
            (23, "precision_bits"),
        ],
        // mesh.pb.h:2308-2316
        Msg::User => &[
            (1, "id"),
            (2, "long_name"),
            (3, "short_name"),
            (4, "macaddr"),
            (5, "hw_model"),
            (6, "is_licensed"),
            (7, "role"),
            (8, "public_key"),
            (9, "is_unmessagable"),
        ],
        // mesh.pb.h:2317-2320
        Msg::RouteDiscovery => &[
            (1, "route"),
            (2, "snr_towards"),
            (3, "route_back"),
            (4, "snr_back"),
        ],
        // mesh.pb.h:2321-2324
        Msg::Routing => &[
            (1, "route_request"),
            (2, "route_reply"),
            (3, "error_reason"),
            (4, "ack_proof"),
        ],
        // mesh.pb.h:2362-2374
        Msg::Waypoint => &[
            (1, "id"),
            (2, "latitude_i"),
            (3, "longitude_i"),
            (4, "expire"),
            (5, "locked_to"),
            (6, "name"),
            (7, "description"),
            (8, "icon"),
            (9, "geofence_radius"),
            (10, "bounding_box"),
            (11, "notify_on_enter"),
            (12, "notify_on_exit"),
            (13, "notify_favorites_only"),
        ],
    };
    table.iter().find(|(n, _)| *n == number).map(|(_, s)| *s)
}

/// The nested message a length-delimited field holds, when the schema says so.
/// Without this the structure section would stop at the first `bytes` field and
/// show a `Routing` as an opaque blob — the complaint again.
///
/// `Data.payload` is deliberately *not* here: what it holds is decided by the
/// `portnum` beside it, not by `Data`, and the caller that knows the port calls
/// [`payload_message`] for it.
pub fn nested_message(msg: Msg, number: u32) -> Option<Msg> {
    match (msg, number) {
        (Msg::Routing, 1) | (Msg::Routing, 2) => Some(Msg::RouteDiscovery),
        _ => None,
    }
}

/// An enum field's name. `None` leaves the number alone, which is honest: an
/// enum value this header does not define is not a name we get to invent.
pub fn enum_name(msg: Msg, number: u32, value: u64) -> Option<&'static str> {
    let v = u32::try_from(value).ok()?;
    let table: &[(u32, &str)] = match (msg, number) {
        // mesh.pb.h:495-501
        (Msg::Position, 5) => &[
            (0, "LOC_UNSET"),
            (1, "LOC_MANUAL"),
            (2, "LOC_INTERNAL"),
            (3, "LOC_EXTERNAL"),
        ],
        // mesh.pb.h:508-516
        (Msg::Position, 6) => &[
            (0, "ALT_UNSET"),
            (1, "ALT_MANUAL"),
            (2, "ALT_INTERNAL"),
            (3, "ALT_EXTERNAL"),
            (4, "ALT_BAROMETRIC"),
        ],
        // mesh.pb.h:523-561
        (Msg::Routing, 3) => &[
            (0, "NONE"),
            (1, "NO_ROUTE"),
            (2, "GOT_NAK"),
            (3, "TIMEOUT"),
            (4, "NO_INTERFACE"),
            (5, "MAX_RETRANSMIT"),
            (6, "NO_CHANNEL"),
            (7, "TOO_LARGE"),
            (8, "NO_RESPONSE"),
            (9, "DUTY_CYCLE_LIMIT"),
            (32, "BAD_REQUEST"),
            (33, "NOT_AUTHORIZED"),
            (34, "PKI_FAILED"),
            (35, "PKI_UNKNOWN_PUBKEY"),
            (36, "ADMIN_BAD_SESSION_KEY"),
            (37, "ADMIN_PUBLIC_KEY_UNAUTHORIZED"),
            (38, "RATE_LIMIT_EXCEEDED"),
            (39, "PKI_SEND_FAIL_PUBLIC_KEY"),
        ],
        // config.pb.h:19-74
        (Msg::User, 7) => &[
            (0, "CLIENT"),
            (1, "CLIENT_MUTE"),
            (2, "ROUTER"),
            (3, "ROUTER_CLIENT"),
            (4, "REPEATER"),
            (5, "TRACKER"),
            (6, "SENSOR"),
            (7, "TAK"),
            (8, "CLIENT_HIDDEN"),
            (9, "LOST_AND_FOUND"),
            (10, "TAK_TRACKER"),
            (11, "ROUTER_LATE"),
            (12, "CLIENT_BASE"),
        ],
        _ => return None,
    };
    table.iter().find(|(n, _)| *n == v).map(|(_, s)| *s)
}

/// `HardwareModel` (`mesh.pb.h:27-366`) for the models this air actually
/// carries. A value outside the table is reported by number, never as a board
/// name: the enum has ~150 entries and grows with every firmware release, and a
/// wrong board claim on a dashboard is worse than an unnamed one.
pub fn hw_model_name(value: u32) -> Option<&'static str> {
    const MODELS: &[(u32, &str)] = &[
        (0, "UNSET"),
        (1, "TLORA_V2"),
        (4, "TBEAM"),
        (5, "HELTEC_V2_0"),
        (9, "RAK4631"),
        (10, "HELTEC_V2_1"),
        (12, "LILYGO_TBEAM_S3_CORE"),
        (25, "STATION_G1"),
        (26, "RAK11310"),
        (32, "LORA_RELAY_V1"),
        (37, "PORTDUINO"),
        (43, "HELTEC_V3"),
        (48, "HELTEC_WIRELESS_TRACKER"),
        (50, "T_DECK"),
        (51, "T_WATCH_S3"),
        (69, "HELTEC_MESH_NODE_T114"),
        (79, "RPI_PICO2"),
        (84, "WISMESH_TAP"),
        (102, "T_DECK_PRO"),
        (106, "RAK3312"),
        (110, "HELTEC_V4"),
        (254, "VIRTUAL_NODE"),
        (255, "PRIVATE_HW"),
    ];
    MODELS.iter().find(|(n, _)| *n == value).map(|(_, s)| *s)
}

/// `latitude_i`/`longitude_i` are degrees multiplied by 1e7
/// (`mesh.proto:24-32` — "multiply by 1e-7 to get degrees"; firmware does
/// exactly that at `graphics/draw/NodeListRenderer.cpp:425`).
pub fn degrees(raw: i32) -> f64 {
    f64::from(raw) * 1e-7
}

/// A position, in the units firmware defines them in.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Position {
    pub latitude_i: Option<i32>,
    pub longitude_i: Option<i32>,
    /// Metres above mean sea level (`mesh.proto:37`).
    pub altitude_m: Option<i32>,
    /// Seconds since 1970 (`mesh.proto:45`, `fixed32`).
    pub time: Option<u32>,
    pub location_source: Option<u32>,
    pub altitude_source: Option<u32>,
    /// How many top bits of lat/lon the sender left in: a coarse position is a
    /// deliberate one, and saying so is the difference between a location and a
    /// location the node chose not to publish precisely (`mesh.proto:211`).
    pub precision_bits: Option<u32>,
}

/// A node's published identity (`NODEINFO_APP`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct User {
    /// `!<8 hex>` for a macaddr-derived node, or the account id the app uses.
    pub id: Option<String>,
    pub long_name: Option<String>,
    pub short_name: Option<String>,
    pub hw_model: Option<u32>,
    pub role: Option<u32>,
    /// `User.public_key` is present: the node publishes the key its identity is
    /// derived from. Not the key itself — that belongs in a packet viewer the
    /// way a fingerprint belongs in one.
    pub has_public_key: bool,
}

/// A `RouteDiscovery`: the node numbers a route runs through, and the SNR
/// measured along it (`mesh.proto:1061-1080`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RouteDiscovery {
    pub route: Vec<u32>,
    pub snr_towards: Vec<f32>,
    pub route_back: Vec<u32>,
    pub snr_back: Vec<f32>,
}

/// A `Routing`. It is a `oneof`, so exactly one of these is set — and an *empty*
/// `Routing` (proto3 elides a zero `error_reason`) is the common case: it is a
/// successful acknowledgement, not a message with nothing in it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Routing {
    pub error_reason: Option<u32>,
    pub route_request: Option<RouteDiscovery>,
    pub route_reply: Option<RouteDiscovery>,
}

/// A `Waypoint`: a named place.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Waypoint {
    pub id: Option<u32>,
    pub latitude_i: Option<i32>,
    pub longitude_i: Option<i32>,
    pub name: Option<String>,
    pub description: Option<String>,
}

/// What a payload turned into. `Undecoded` is a first-class answer: the daemon
/// heard the bytes, named the port, and did not parse it, and the viewer says
/// all three.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    /// A text port's payload, lossily decoded to UTF-8 the way firmware's own
    /// display would, and `lossy` when it was not valid UTF-8 to begin with.
    Text {
        text: String,
        lossy: bool,
    },
    Position(Position),
    User(User),
    Routing(Routing),
    RouteDiscovery(RouteDiscovery),
    Waypoint(Waypoint),
    Undecoded,
}

/// Decode one port's payload. `payload` is `Data.payload` — the port's own
/// message, not the `Data` envelope (the ring keeps the port payload:
/// `data_decode` returns `(portnum, payload)` and the engine stores that).
///
/// A payload that does not parse as the message its port names is `Undecoded`,
/// never a half-filled struct: a `Position` with a missing latitude is a fact,
/// a `Position` built from bytes that were not a `Position` is a fabrication.
pub fn decode(number: u32, payload: &[u8]) -> Decoded {
    if is_text_port(number) {
        let text = String::from_utf8_lossy(payload);
        return Decoded::Text {
            lossy: matches!(text, Cow::Owned(_)),
            text: text.trim_end().to_string(),
        };
    }
    match payload_message(number) {
        Some(Msg::Position) => {
            decode_position(payload).map_or(Decoded::Undecoded, Decoded::Position)
        }
        Some(Msg::User) => decode_user(payload).map_or(Decoded::Undecoded, Decoded::User),
        Some(Msg::Routing) => decode_routing(payload).map_or(Decoded::Undecoded, Decoded::Routing),
        Some(Msg::RouteDiscovery) => {
            decode_route_discovery(payload).map_or(Decoded::Undecoded, Decoded::RouteDiscovery)
        }
        Some(Msg::Waypoint) => {
            decode_waypoint(payload).map_or(Decoded::Undecoded, Decoded::Waypoint)
        }
        // `Data` is the envelope these payloads normally sit *inside*, and a port whose
        // payload message is `Data` is a port this daemon names but does not
        // parse. Naming it and stopping is the answer; recursing into the
        // envelope we already decoded would be a loop.
        Some(Msg::Data) | None => Decoded::Undecoded,
    }
}

/// `mesh.proto.Position`. Only the fields with a transcribed type are read as
/// numbers; everything else is still in the structure tree.
pub fn decode_position(payload: &[u8]) -> Option<Position> {
    let f = read_message(payload)?;
    Some(Position {
        latitude_i: field(&f, 1).and_then(|x| x.value.as_i32()),
        longitude_i: field(&f, 2).and_then(|x| x.value.as_i32()),
        altitude_m: field(&f, 3).and_then(|x| x.value.as_i32()),
        time: field(&f, 4)
            .and_then(|x| x.value.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        location_source: field(&f, 5)
            .and_then(|x| x.value.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        altitude_source: field(&f, 6)
            .and_then(|x| x.value.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        precision_bits: field(&f, 23)
            .and_then(|x| x.value.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
    })
}

/// `mesh.proto.User`.
pub fn decode_user(payload: &[u8]) -> Option<User> {
    let f = read_message(payload)?;
    let str_field = |n: u32| {
        field(&f, n)
            .and_then(|x| x.value.as_str())
            .map(|s| s.trim_end().to_string())
    };
    Some(User {
        id: str_field(1),
        long_name: str_field(2),
        short_name: str_field(3),
        hw_model: field(&f, 5)
            .and_then(|x| x.value.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        role: field(&f, 7)
            .and_then(|x| x.value.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        has_public_key: field(&f, 8).is_some(),
    })
}

/// `mesh.proto.RouteDiscovery`.
pub fn decode_route_discovery(payload: &[u8]) -> Option<RouteDiscovery> {
    let f = read_message(payload)?;
    let nodes = |n: u32| {
        fixed32_list(&f, n)
            .iter()
            .filter_map(|v| v.as_u64())
            .filter_map(|v| u32::try_from(v).ok())
            .collect::<Vec<_>>()
    };
    let snrs = |n: u32| {
        fixed32_list(&f, n)
            .iter()
            .filter_map(|v| v.as_f32())
            .collect::<Vec<_>>()
    };
    Some(RouteDiscovery {
        route: nodes(1),
        snr_towards: snrs(2),
        route_back: nodes(3),
        snr_back: snrs(4),
    })
}

/// `mesh.proto.Routing`.
pub fn decode_routing(payload: &[u8]) -> Option<Routing> {
    let f = read_message(payload)?;
    let discovery = |n: u32| {
        field(&f, n)
            .and_then(|x| x.value.bytes())
            .and_then(decode_route_discovery)
    };
    Some(Routing {
        error_reason: field(&f, 3)
            .and_then(|x| x.value.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        route_request: discovery(1),
        route_reply: discovery(2),
    })
}

/// `mesh.proto.Waypoint`.
pub fn decode_waypoint(payload: &[u8]) -> Option<Waypoint> {
    let f = read_message(payload)?;
    Some(Waypoint {
        id: field(&f, 1)
            .and_then(|x| x.value.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        latitude_i: field(&f, 2).and_then(|x| x.value.as_i32()),
        longitude_i: field(&f, 3).and_then(|x| x.value.as_i32()),
        name: field(&f, 6)
            .and_then(|x| x.value.as_str())
            .map(|s| s.trim_end().to_string()),
        description: field(&f, 7)
            .and_then(|x| x.value.as_str())
            .map(|s| s.trim_end().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::data_packet;
    use crate::identity::user_payload;

    #[test]
    fn a_known_port_is_named_and_a_unknown_one_says_so() {
        let p = portnum(1);
        assert_eq!(p.name, "TEXT_MESSAGE_APP");
        assert!(p.known);
        assert!(p.carries.contains("UTF-8"));
        // 4 is NODEINFO, not 6: firmware's enum says so, and a TODO note that
        // remembered it as 6 was remembering ADMIN_APP's number.
        assert_eq!(portnum(4).name, "NODEINFO_APP");
        assert_eq!(portnum(6).name, "ADMIN_APP");
        let p = portnum(400);
        assert_eq!(p.name, "UNKNOWN_PORTNUM_400");
        assert!(!p.known, "an unnamed port must not be reported as named");
    }

    #[test]
    fn the_text_ports_are_the_ones_firmware_calls_plaintext() {
        for n in [1, 10, 11, 32, 66] {
            assert!(is_text_port(n), "{n}");
        }
        // A compressed text is *not* plaintext on the wire, and we do not run
        // Unishox2: claiming it as text would be the fake decode.
        assert!(!is_text_port(7));
        assert!(!is_text_port(3));
    }

    #[test]
    fn a_portnum_has_one_semantic_kind() {
        for n in [1, 10, 11, 32, 66] {
            assert_eq!(kind(n), "text", "{n} is plaintext");
        }
        // Compressed text is still text on the portnum axis; the daemon does
        // not have Unishox2, so `decode(7, …)` stays Undecoded even though the
        // bucket is `text`.
        assert_eq!(kind(7), "text");
        assert_eq!(decode(7, b"compressed"), Decoded::Undecoded);
        assert_eq!(kind(3), "position");
        assert_eq!(kind(4), "nodeinfo");
        assert_eq!(kind(5), "routing");
        assert_eq!(kind(6), "admin");
        assert_eq!(kind(8), "waypoint");
        assert_eq!(kind(67), "telemetry");
        assert_eq!(kind(70), "traceroute");
        // Everything firmware names but this daemon has no bucket for, and
        // every number it does not name at all, is a packet.
        for n in [0, 2, 9, 64, 65, 68, 71, 73, 400] {
            assert_eq!(kind(n), "packet", "{n}");
        }
    }

    /// The writer in this very crate is the oracle for the reader: a `Data`
    /// built by [`crate::crypto::data_packet`] must read back as the port and
    /// payload that went into it.
    #[test]
    fn the_reader_reads_what_this_crates_writer_writes() {
        let wire = data_packet(1, b"replay me");
        let f = read_message(&wire).expect("a Data message parses");
        assert_eq!(field(&f, 1).unwrap().value, Value::Varint(1));
        assert_eq!(field(&f, 2).unwrap().value.bytes().unwrap(), b"replay me");
        assert_eq!(field(&f, 1).unwrap().name(Msg::Data), Some("portnum"));
        assert_eq!(field(&f, 2).unwrap().name(Msg::Data), Some("payload"));
    }

    /// A text payload is not a message, and the reader must say so rather than
    /// invent fields: `read_message` on ASCII fails on the first tag's length.
    #[test]
    fn a_text_payload_is_not_read_as_a_message() {
        assert!(read_message(b"replay me").is_none());
        assert!(
            read_message(&[0x00, 0x01]).is_none(),
            "field 0 is not a field"
        );
        assert!(
            read_message(&[0x0a, 0xff, 0x01]).is_none(),
            "a length past the end"
        );
        assert!(
            read_message(&[0x0b]).is_none(),
            "a group is not this protocol"
        );
    }

    /// A real `User`, built by the same code that builds our own advertised
    /// nodeinfo (`identity::user_payload`, whose field numbers are the ones
    /// `mesh.pb.h:2308-2316` gives). This is the nodeinfo-shaped frame the
    /// viewer is graded on.
    #[test]
    fn a_nodeinfo_built_by_firmwares_own_layout_decodes() {
        let wire = user_payload(
            "!f00d1a2b",
            &crate::identity::UserProfile {
                long_name: "rustrepeater bench",
                short_name: "BCH",
                role: 2,
                hw_model: 50,
            },
            &[7u8; 32],
        );
        let u = decode_user(&wire).expect("a User message");
        assert_eq!(u.id.as_deref(), Some("!f00d1a2b"));
        assert_eq!(u.long_name.as_deref(), Some("rustrepeater bench"));
        assert_eq!(u.short_name.as_deref(), Some("BCH"));
        assert_eq!(u.hw_model, Some(50));
        assert_eq!(hw_model_name(50), Some("T_DECK"));
        assert_eq!(u.role, Some(2));
        assert_eq!(enum_name(Msg::User, 7, 2), Some("ROUTER"));
        assert!(u.has_public_key);
        // A model outside the table stays a number, not a board name.
        assert_eq!(hw_model_name(211), None);
    }

    /// A `Position` written the way firmware writes it: `sfixed32` lat/lon,
    /// `int32` altitude, `fixed32` time.
    #[test]
    fn a_position_reads_in_the_units_the_proto_defines() {
        let mut wire = Vec::new();
        wire.extend([0x0d]); // field 1, wire 5
        wire.extend((407_793_700i32).to_le_bytes());
        wire.extend([0x15]); // field 2, wire 5
        wire.extend((-1_221_234_560i32).to_le_bytes());
        wire.extend([0x18]); // field 3, wire 0
        wire.push(120); // altitude 120 m
        wire.extend([0x25]); // field 4, wire 5
        wire.extend(1_764_000_000u32.to_le_bytes());
        wire.extend([0x28]); // field 5, wire 0
        wire.push(2); // LOC_INTERNAL
        let p = decode_position(&wire).expect("a Position");
        assert_eq!(p.latitude_i, Some(407_793_700));
        assert_eq!(p.longitude_i, Some(-1_221_234_560));
        assert!((degrees(p.latitude_i.unwrap()) - 40.77937).abs() < 1e-9);
        assert!((degrees(p.longitude_i.unwrap()) + 122.123456).abs() < 1e-9);
        assert_eq!(p.altitude_m, Some(120));
        assert_eq!(p.time, Some(1_764_000_000));
        assert_eq!(p.location_source, Some(2));
        assert_eq!(enum_name(Msg::Position, 5, 2), Some("LOC_INTERNAL"));
        assert_eq!(p.precision_bits, None, "absent is absent, not zero");
    }

    /// An empty `Routing` is a successful ACK, and proto3 elides the zero
    /// `error_reason` — so `None` here must not be read as "no information".
    #[test]
    fn an_empty_routing_message_is_an_acknowledgement_not_a_blank() {
        let r = decode_routing(&[]).expect("an empty message parses");
        assert_eq!(r.error_reason, None);
        assert_eq!(r.route_reply, None);
        assert_eq!(enum_name(Msg::Routing, 3, 0), Some("NONE"));
        let r = decode_routing(&[0x18, 0x03]).expect("error_reason = TIMEOUT");
        assert_eq!(r.error_reason, Some(3));
        assert_eq!(enum_name(Msg::Routing, 3, 3), Some("TIMEOUT"));
    }

    /// A `RouteDiscovery` inside a `Routing`, in both legal shapes for a
    /// `repeated fixed32`: nanopb's one-at-a-time, and a packed run.
    #[test]
    fn a_route_discovery_reads_packed_and_unpacked() {
        let mut unpacked = vec![0x0a, 0x04];
        unpacked.extend(0x1234_5678u32.to_le_bytes());
        unpacked.extend([0x0a, 0x04]);
        unpacked.extend(0x9abc_def0u32.to_le_bytes());
        let mut packed = vec![0x0a, 0x08];
        packed.extend(0x1234_5678u32.to_le_bytes());
        packed.extend(0x9abc_def0u32.to_le_bytes());
        for wire in [unpacked.clone(), packed] {
            let r = decode_route_discovery(&wire).expect("a RouteDiscovery");
            assert_eq!(r.route, vec![0x1234_5678, 0x9abc_def0]);
            assert!(r.snr_towards.is_empty());
        }
        let mut routing = vec![0x12]; // field 2 (route_reply), wire 2
        routing.push(unpacked.len() as u8);
        routing.extend(unpacked);
        let r = decode_routing(&routing).expect("a Routing");
        assert_eq!(
            r.route_reply.as_ref().map(|d| d.route.len()),
            Some(2),
            "a route reply's node list must reach the viewer"
        );
        assert_eq!(r.route_request, None);
    }

    /// `decode` is the one place that maps a port to a message, so the two
    /// answers an operator must never confuse are pinned here.
    #[test]
    fn decode_names_the_port_it_did_not_parse() {
        assert_eq!(
            decode(1, b"cad scan alpha"),
            Decoded::Text {
                text: "cad scan alpha".into(),
                lossy: false
            }
        );
        // A telemetry payload is not decoded by this daemon: the answer is
        // `Undecoded`, and the viewer turns that into the sentence.
        assert_eq!(
            decode(67, &[0x08, 0x01, 0x12, 0x02, 0x03, 0x04]),
            Decoded::Undecoded
        );
        assert_eq!(decode(400, &[0xff]), Decoded::Undecoded);
        // A POSITION payload that is not a Position is undecoded, not a
        // Position with zeros in it.
        assert_eq!(decode(3, b"not a position at all"), Decoded::Undecoded);
        // Lossy is said, not hidden: firmware would show the replacement
        // characters too, but the viewer must not imply the bytes were UTF-8.
        let d = decode(1, &[0xff, b'a']);
        assert!(matches!(d, Decoded::Text { lossy: true, .. }));
    }

    /// A `Data` envelope carrying a `User` — the exact shape a NODEINFO frame
    /// decrypts to — walks end to end: envelope, port, payload message.
    #[test]
    fn a_nodeinfo_data_envelope_walks_end_to_end() {
        let user = user_payload(
            "!40893fb6",
            &crate::identity::UserProfile {
                long_name: "dmb bot",
                short_name: "BOT",
                role: 0,
                hw_model: 0,
            },
            &[9u8; 32],
        );
        let data = data_packet(4, &user);
        let f = read_message(&data).expect("a Data message");
        assert_eq!(field(&f, 1).unwrap().value.as_u64(), Some(4));
        let payload = field(&f, 2).unwrap().value.bytes().unwrap();
        assert_eq!(payload, user.as_slice());
        assert_eq!(payload_message(4), Some(Msg::User));
        let u = decode_user(payload).expect("the User inside it");
        assert_eq!(u.long_name.as_deref(), Some("dmb bot"));
        assert_eq!(u.hw_model, None, "proto3 elides UNSET, so it is absent");
    }
}
