//! Reading `meshtastic.User` off the wire — the payload of a `NODEINFO_APP`
//! packet, which is the only place a Meshtastic node ever says its name.
//!
//! The reader is hand-rolled, like [`crate::envelope`]'s writer and
//! [`crate::identity::parse_data`]: proto3 on the wire is a tag/value stream and
//! this crate already writes `User` with it, so adding a protobuf dependency to
//! read one message back would cost more than it saves. Being hand-rolled is
//! only defensible if the field numbers are read out of firmware rather than
//! remembered, so every number in this file carries a `file:line`.
//!
//! Two independent copies of the schema agree on all of them, which is the check
//! that matters — a single generated header can be stale against the firmware
//! that emitted the frame:
//!
//! * `references/firmware/src/mesh/generated/meshtastic/mesh.pb.h:2308-2316` —
//!   `meshtastic_User_id_tag` … `_is_unmessagable_tag`, and the same numbers in
//!   the `meshtastic_User_FIELDLIST` X-macro at `:2590-2599`.
//! * `corruptedmesh/protobufs/meshtastic/mesh.proto:1003-1032` — the `.proto`
//!   meshmonitor actually compiles against.
//!
//! The portnum is **4**, not 6: `portnums.pb.h:47` is
//! `meshtastic_PortNum_NODEINFO_APP = 4` (`portnums.proto:61`), and 6 is
//! `ADMIN_APP` (`portnums.pb.h:55`). The module that sends it is bound to it by
//! name — `references/firmware/src/modules/NodeInfoModule.cpp:236` constructs
//! `ProtobufModule("nodeinfo", meshtastic_PortNum_NODEINFO_APP,
//! &meshtastic_User_msg)` — so the payload of a portnum-4 `Data` *is* a `User`.
//! (The brief that started this work said "portnum 6"; that is `ADMIN_APP`, and
//! `AdminMessage` in this firmware tree has no `node_info` field at all.)
//!
//! A name is a **claim** (AGENTS fact 19): nothing here verifies
//! `User.public_key` against the packet's X25519 signature, so a decoded name is
//! "what this node announced", not "who sent this frame". [`User::node_num`] is
//! what lets a caller notice when the announcement and the header disagree.

use crate::identity::truncate_utf8;

/// `meshtastic_PortNum_NODEINFO_APP` (`portnums.pb.h:47`). Re-exported from
/// [`crate::identity`], where the signing side already needed it, so the encoder
/// and this decoder cannot drift to two different portnums.
pub use crate::identity::PORTNUM_NODEINFO_APP;

/// `char id[16]` (`mesh.pb.h:1014`): a `!<8 hex>` node id, or `^all`/`^local`.
/// The cap is generous because the field is a peer's to fill; the point of a cap
/// at all is that these bytes come off the air unauthenticated.
const ID_MAX: usize = 40;
/// `long_name`'s budget. The C buffer is 40 bytes (`mesh.pb.h:1019`) and the
/// proto comment tells clients to enforce 24 (`mesh.proto:1006-1011`); we keep
/// the buffer's limit, because dropping the tail of a name a peer really sent
/// is worse than showing one the firmware would have truncated.
const LONG_NAME_MAX: usize = 39;
/// `char short_name[5]` minus the terminator (`mesh.pb.h:1022`).
const SHORT_NAME_MAX: usize = 4;

/// A decoded `meshtastic.User`.
///
/// Every field is `Option` because proto3 absence is a real answer: `hw_model`
/// and `role` are elided when they are the enum's zero (`identity::user_payload`
/// relies on exactly that), and a node that announces only a long name is
/// saying something a caller should be able to see. Turning "absent" into `0`
/// would report a node as `UNSET`/`CLIENT` when it never said either.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct User {
    /// Field 1: `!<8 hex>` node id.
    pub id: Option<String>,
    /// Field 2: the full name, e.g. `"Corruptedstack Rep"`.
    pub long_name: Option<String>,
    /// Field 3: the two-or-three-character OLED name.
    pub short_name: Option<String>,
    /// Field 5: `meshtastic_HardwareModel`.
    pub hw_model: Option<u32>,
    /// Field 7: `meshtastic_Config_DeviceConfig_Role` — see [`role_name`].
    pub role: Option<u32>,
    /// Field 8: the 32-byte public key a PKC or `secure_channel` node sends.
    /// Kept as bytes: verifying it is [`crate::identity`]'s job, not this
    /// reader's, and a name we could not verify is still the claim it was.
    pub public_key: Option<Vec<u8>>,
}

impl User {
    /// Whether this announcement carries anything a neighbour table could show.
    /// A `User` with no names is a valid message and a useless row.
    pub fn has_name(&self) -> bool {
        self.long_name.is_some() || self.short_name.is_some()
    }

    /// The node number this announcement claims for itself, from `!<8 hex>`.
    ///
    /// `^all` and `^local` are firmware's broadcast/local pseudo-ids
    /// (`mesh.proto:999-1001`) and have no number, so they are `None` rather
    /// than a number invented from their text.
    pub fn node_num(&self) -> Option<u32> {
        let id = self.id.as_deref()?.trim().trim_start_matches('!');
        if id.is_empty() || id.len() > 8 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(id, 16).ok()
    }

    /// Whether this node describes itself as infrastructure — a router, a
    /// repeater or a late router.
    ///
    /// This is the tie-break ramble's `RelayLabeling.infraFirstComparator`
    /// applies when two nodes share a relay byte
    /// (`ramble/androidApp/.../ui/util/RelayLabeling.kt:29-33`): a byte is one
    /// byte, and when both a client and a repeater collide on it the repeater is
    /// the one that plausibly repeated the frame. Ideas taken from that file,
    /// not its code (GPL-free, and this is a different data model anyway).
    ///
    /// It is a *claim*: `User.role` is what the node chose to publish.
    pub fn is_infrastructure(&self) -> bool {
        matches!(
            self.role,
            Some(ROLE_ROUTER) | Some(ROLE_REPEATER) | Some(ROLE_ROUTER_LATE)
        )
    }
}

/// `DeviceConfig.Role` numbers this reader treats as infrastructure.
/// `references/firmware/src/mesh/generated/meshtastic/config.pb.h:26` (ROUTER),
/// `:32` (REPEATER, deprecated but still sent by older firmware), `:69`
/// (ROUTER_LATE). Note the enum is not contiguous and `4` is *not*
/// `ROUTER_LATE` — the same near-miss [`crate::identity::role_number`] warns
/// about on the encoding side.
pub const ROLE_ROUTER: u32 = 2;
/// See [`ROLE_ROUTER`].
pub const ROLE_REPEATER: u32 = 4;
/// See [`ROLE_ROUTER`].
pub const ROLE_ROUTER_LATE: u32 = 11;

/// The `DeviceConfig_Role` name for a `User.role` number
/// (`config.pb.h:19-74`). Unknown numbers say `role-<n>` rather than falling
/// back to `CLIENT`: a firmware newer than this tree can add a role, and a
/// reader that quietly relabels it "client" has invented an answer.
pub fn role_name(role: u32) -> String {
    match role {
        0 => "CLIENT".to_string(),
        1 => "CLIENT_MUTE".to_string(),
        ROLE_ROUTER => "ROUTER".to_string(),
        3 => "ROUTER_CLIENT".to_string(),
        ROLE_REPEATER => "REPEATER".to_string(),
        5 => "TRACKER".to_string(),
        6 => "SENSOR".to_string(),
        7 => "TAK".to_string(),
        8 => "CLIENT_HIDDEN".to_string(),
        9 => "LOST_AND_FOUND".to_string(),
        10 => "TAK_TRACKER".to_string(),
        ROLE_ROUTER_LATE => "ROUTER_LATE".to_string(),
        12 => "CLIENT_BASE".to_string(),
        other => format!("role-{other}"),
    }
}

/// Decode a `meshtastic.User` from a portnum payload.
///
/// `None` means "this buffer is not a `User` message" — a truncated tag, a
/// length that runs past the end, a wire type proto3 has no encoding for. That
/// is the same line [`crate::crypto::data_decode`] draws, and it matters for the
/// same reason: a wrong channel key produces random bytes, and a reader that
/// accepts anything will name a node after its own decryption noise.
///
/// A buffer that parses but names nothing is `Some(User::default())`: the
/// message was well-formed, it simply carried no name, and the caller has to be
/// able to tell those two apart.
///
/// Unknown fields are skipped, which is what proto3 requires of a forward
/// compatible reader — a firmware that adds `User.field 10` must not make us
/// deaf to the names in fields 1..3.
pub fn decode_user(buf: &[u8]) -> Option<User> {
    let mut out = User::default();
    let mut i = 0usize;
    while i < buf.len() {
        let (key, used) = read_varint(buf, i)?;
        i += used;
        let field = key >> 3;
        match key & 7 {
            // varint: the two enums.
            0 => {
                let (value, used) = read_varint(buf, i)?;
                i += used;
                match field {
                    5 => out.hw_model = Some(value as u32),
                    7 => out.role = Some(value as u32),
                    _ => {}
                }
            }
            // length-delimited: the strings and the key.
            2 => {
                let (len, used) = read_varint(buf, i)?;
                i += used;
                let end = i.checked_add(len as usize)?;
                let chunk = buf.get(i..end)?;
                match field {
                    1 => out.id = text(chunk, ID_MAX),
                    2 => out.long_name = text(chunk, LONG_NAME_MAX),
                    3 => out.short_name = text(chunk, SHORT_NAME_MAX),
                    // Field 4 `macaddr` is deprecated (`mesh.proto:1024`) and is
                    // not a thing we would ever show, so it is skipped, not kept.
                    8 => out.public_key = Some(chunk.to_vec()),
                    _ => {}
                }
                i = end;
            }
            // No `User` field is fixed32/fixed64 today; skipping them keeps this
            // reader alive if one is ever added.
            5 => i = i.saturating_add(4),
            1 => i = i.saturating_add(8),
            _ => return None,
        }
    }
    Some(out)
}

/// Decode the `User` a `Data` message carries, gated on its portnum.
///
/// The gate is the whole reason this is a function rather than a call: the
/// engine decrypts every frame it can and hands us the `Data` payload, so
/// "was this a nodeinfo" has to be answered here, from `Data.portnum`
/// (`mesh.proto` field 1), or every position report becomes a name change.
pub fn nodeinfo_user(portnum: u32, payload: &[u8]) -> Option<User> {
    if portnum != PORTNUM_NODEINFO_APP {
        return None;
    }
    decode_user(payload)
}

/// A proto3 `string`: valid UTF-8 or nothing.
///
/// Strict on purpose. A `string` field that is not UTF-8 means the buffer was
/// never this message (the usual cause being a wrong key), and rendering it
/// lossily would turn decryption noise into a plausible-looking node name —
/// which then persists in `[state]` and is shown to an operator as a neighbour.
fn text(chunk: &[u8], max: usize) -> Option<String> {
    let s = std::str::from_utf8(chunk).ok()?;
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    Some(truncate_utf8(s, max))
}

/// Read a protobuf varint at `at`; returns `(value, bytes consumed)`.
///
/// The same shape as the private one in [`crate::identity`]; kept local so this
/// module stays readable on its own, and both are ten lines of the standard
/// 7-bit loop with a shift bound so a 10-byte-plus varint is a parse failure
/// rather than a silent wrap.
fn read_varint(buf: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    let mut used = 0usize;
    loop {
        let byte = *buf.get(at + used)?;
        value |= u64::from(byte & 0x7f) << shift;
        used += 1;
        if byte & 0x80 == 0 {
            return Some((value, used));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{Identity, UserProfile, PUBLIC_LEN, SECRET_LEN};

    /// The wire bytes of a `User`, written out byte by byte from the cited field
    /// numbers rather than produced by this module. This is the vector that
    /// grades the reader against the schema: if a field number in this file is
    /// wrong, the assertion below fails on the first line.
    ///
    /// ```text
    /// 0a 09 21 66 30 30 64 31 61 32 62   field 1 (id)        = "!f00d1a2b"
    /// 12 0b 42 69 67 20 41 6e 74 65 6e 6e 61   field 2 (long_name) = "Big Antenna"
    /// 1a 03 42 41 37   field 3 (short_name)    = "BA7"
    /// 28 04   field 5 (hw_model)    = 4  (TBEAM, mesh.pb.h:35)
    /// 30 01   field 6 (is_licensed) = true, skipped
    /// 38 02   field 7 (role)        = 2  (ROUTER, config.pb.h:26)
    /// ```
    const WIRE: &[u8] = &[
        0x0a, 0x09, b'!', b'f', b'0', b'0', b'd', b'1', b'a', b'2', b'b', 0x12, 0x0b, b'B', b'i',
        b'g', b' ', b'A', b'n', b't', b'e', b'n', b'n', b'a', 0x1a, 0x03, b'B', b'A', b'7', 0x28,
        0x04, 0x30, 0x01, 0x38, 0x02,
    ];

    #[test]
    fn reads_every_field_at_the_number_firmware_uses() {
        let u = decode_user(WIRE).expect("the vector above is a User");
        assert_eq!(u.id.as_deref(), Some("!f00d1a2b"));
        assert_eq!(u.long_name.as_deref(), Some("Big Antenna"));
        assert_eq!(u.short_name.as_deref(), Some("BA7"));
        assert_eq!(u.hw_model, Some(4));
        assert_eq!(u.role, Some(ROLE_ROUTER));
        assert!(u.is_infrastructure(), "role 2 is ROUTER, not REPEATER");
        assert_eq!(u.node_num(), Some(0xF00D_1A2B));
        assert_eq!(u.public_key, None, "field 8 was not in the buffer");
    }

    /// The reader and this crate's own writer are the two independent halves, and
    /// the writer is already graded against firmware's byte order
    /// (`identity::a_user_payload_is_the_protobuf_firmware_parses`). Round-tripping
    /// through both means a field number cannot move in one half without a test
    /// failing — which is the same "two implementations against each other" rule
    /// that found fact 28's length mismatch.
    #[test]
    fn reads_back_what_our_own_nodeinfo_encoder_writes() {
        let me = Identity::from_secret([0x07; SECRET_LEN]);
        let profile = UserProfile {
            long_name: "rustrepeater bench",
            short_name: "rb",
            role: crate::identity::role_number(crate::Role::RouterLate),
            hw_model: 0,
        };
        let wire = crate::identity::user_payload(&me.node_id(), &profile, &me.public_key());
        let u = decode_user(&wire).expect("our own payload parses");
        assert_eq!(u.id.as_deref(), Some(me.node_id().as_str()));
        assert_eq!(u.long_name.as_deref(), Some("rustrepeater bench"));
        assert_eq!(u.short_name.as_deref(), Some("rb"));
        // hw_model was UNSET, so proto3 elided it: absent, not Some(0).
        assert_eq!(u.hw_model, None);
        assert_eq!(u.role, Some(11), "ROUTER_LATE is 11, not 4");
        assert_eq!(u.public_key.as_deref(), Some(me.public_key().as_slice()));
        assert_eq!(u.node_num(), Some(me.node_num()));
        assert_eq!(u.public_key.as_ref().map(Vec::len), Some(PUBLIC_LEN));
    }

    #[test]
    fn the_portnum_gate_is_what_separates_a_name_from_a_position() {
        // Same bytes, two portnums: only NODEINFO_APP yields a User.
        assert!(nodeinfo_user(PORTNUM_NODEINFO_APP, WIRE).is_some());
        assert_eq!(PORTNUM_NODEINFO_APP, 4);
        // 6 is ADMIN_APP (portnums.pb.h:55) — the number the brief named. A
        // reader that trusted it would rename nodes on admin traffic.
        assert!(nodeinfo_user(6, WIRE).is_none());
        assert!(nodeinfo_user(1, WIRE).is_none(), "TEXT_MESSAGE_APP");
        assert!(nodeinfo_user(3, WIRE).is_none(), "POSITION_APP");
    }

    /// A name is a claim, and an empty one is not a claim worth keeping: firmware
    /// sends `long_name` only when it has one, and proto3 elides an empty string,
    /// so "absent" is the normal case for a node that announces only a short name.
    #[test]
    fn an_empty_or_whitespace_name_is_absent_not_empty() {
        let mut buf = vec![0x12, 0x00, 0x1a, 0x01, b' '];
        let u = decode_user(&buf).expect("well formed");
        assert_eq!(u.long_name, None, "zero length is absent");
        assert_eq!(u.short_name, None, "a space is not a name");
        assert!(!u.has_name());
        buf = vec![0x12, 0x03, b'a', b'b', b'c'];
        assert!(decode_user(&buf).expect("parses").has_name());
    }

    /// Garbage must be a parse failure, not an empty `User`: the caller cannot
    /// distinguish "no name" from "not a User" if a wrong key's plaintext reads
    /// as a well-formed message with nothing in it.
    #[test]
    fn refuses_buffers_that_are_not_a_user_message() {
        // A tag with no room for its value.
        assert_eq!(decode_user(&[0x0a]), None);
        // A length that runs past the end of the buffer.
        assert_eq!(decode_user(&[0x12, 0x7f, b'a']), None);
        // Wire type 3 (start group) is not something proto3 emits.
        assert_eq!(decode_user(&[0x0b, 0x01]), None);
        // A varint that never ends.
        assert_eq!(
            decode_user(&[0x28, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]),
            None
        );
        // Empty buffer: a well-formed empty message, not a failure.
        assert_eq!(decode_user(&[]), Some(User::default()));
    }

    /// A peer may add a field; that must not cost us the names we already read.
    #[test]
    fn skips_fields_a_newer_firmware_added() {
        // field 9 (is_unmessagable, varint) and field 10 (bytes) after a name.
        let mut buf = vec![0x12, 0x04, b'n', b'a', b'm', b'e'];
        buf.extend_from_slice(&[0x48, 0x01, 0x52, 0x02, 0xaa, 0xbb]);
        let u = decode_user(&buf).expect("unknown fields are skipped");
        assert_eq!(u.long_name.as_deref(), Some("name"));
    }

    /// A `string` field that is not UTF-8 is not this message. Lossy decoding
    /// here is how a mis-decryption becomes a node name that persists in
    /// `[state]` and is shown to an operator as a neighbour.
    #[test]
    fn a_non_utf8_name_is_not_a_name() {
        let buf = vec![0x12, 0x03, 0xff, 0xfe, 0x00];
        let u = decode_user(&buf).expect("the tag parses");
        assert_eq!(u.long_name, None);
    }

    /// Firmware's pseudo-ids have no node number, and inventing one from their
    /// text would put a fake node in the table.
    #[test]
    fn node_num_only_reads_a_bang_hex_id() {
        let num = |id: &str| {
            User {
                id: Some(id.to_string()),
                ..Default::default()
            }
            .node_num()
        };
        assert_eq!(num("!f00d1a2b"), Some(0xF00D_1A2B));
        assert_eq!(num("f00d1a2b"), Some(0xF00D_1A2B), "the bang is optional");
        assert_eq!(num("!F00D1A2B"), Some(0xF00D_1A2B));
        assert_eq!(num("^all"), None);
        assert_eq!(num("^local"), None);
        assert_eq!(num("!123456789"), None, "nine digits is not a node number");
        assert_eq!(num("!zzzzzzzz"), None);
        assert_eq!(num(""), None);
    }

    /// The names are for a human reading a candidate list; an unknown role must
    /// not be relabelled `CLIENT`, which is the one role every node can guess.
    #[test]
    fn role_names_are_firmwares_and_unknown_ones_say_so() {
        assert_eq!(role_name(0), "CLIENT");
        assert_eq!(role_name(ROLE_ROUTER), "ROUTER");
        assert_eq!(role_name(ROLE_REPEATER), "REPEATER");
        assert_eq!(role_name(ROLE_ROUTER_LATE), "ROUTER_LATE");
        assert_eq!(role_name(13), "role-13");
        assert!(
            !User {
                role: Some(13),
                ..Default::default()
            }
            .is_infrastructure(),
            "an unknown role is not infrastructure either"
        );
    }

    /// Firmware's own budget is 24 UTF-8 bytes (`mesh.proto:1006-1011`) and this
    /// crate's writer uses it (`identity::LONG_NAME_MAX`), so a name that long
    /// must survive the round trip. The cap here is the C buffer's 39, and the
    /// thing being graded is that truncation lands on a character boundary: a
    /// split `é` is invalid UTF-8, and every later `&str` use is a panic waiting
    /// to happen.
    #[test]
    fn names_are_capped_without_splitting_a_character() {
        // 60 two-byte characters: past both this reader's cap and firmware's.
        let long = "é".repeat(60);
        let bytes = long.as_bytes();
        assert_eq!(bytes.len(), 120);
        let mut buf = vec![0x12, bytes.len() as u8];
        buf.extend_from_slice(bytes);

        let u = decode_user(&buf).expect("parses");
        let name = u.long_name.expect("a name");
        assert!(name.len() <= LONG_NAME_MAX, "{} bytes", name.len());
        assert!(std::str::from_utf8(name.as_bytes()).is_ok());
        assert_eq!(
            name.chars().count() * 2,
            name.len(),
            "whole characters only"
        );

        // And firmware's own budget round-trips untouched.
        let ours = "rustrepeater bench".to_string();
        assert!(ours.len() <= crate::identity::LONG_NAME_MAX);
        let mut buf = vec![0x12, ours.len() as u8];
        buf.extend_from_slice(ours.as_bytes());
        assert_eq!(
            decode_user(&buf).expect("parses").long_name.as_deref(),
            Some(ours.as_str())
        );
    }
}
