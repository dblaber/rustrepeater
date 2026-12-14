//! A hand-rolled MQTT 3.1.1 packet codec: enough of the wire protocol to put
//! telemetry on a broker and read what comes back, and deliberately no more.
//!
//! This exists because the alternative is a client framework, and a framework
//! buys things this daemon does not use — an event loop, a session store, a
//! plugin chain — while hiding the one part we have to be exact about: the
//! fixed header. Everything here is `std` only, and every byte it writes is
//! pinned by a test.
//!
//! **What it is.** The packets an outbound-only telemetry publisher actually
//! sends — CONNECT, PUBLISH, PINGREQ, DISCONNECT, PUBACK — and the packets a
//! broker can answer with, decoded into [`Packet`]. QoS 0 is the outbound path
//! (fire, no acknowledgement, never blocked by a broker that is not there);
//! QoS 1 encodes correctly for the case the operator wants the broker to retry.
//! The reader is blocking and incremental: [`decode`] takes any `BufRead`, so
//! it works over a `TcpStream`, over a `Cursor` in a test, and over a socket the
//! caller has already wrapped in a read timeout.
//!
//! **What it deliberately does NOT implement.**
//!
//! * **SUBSCRIBE / SUBACK.** We publish. A subscribe would mean a message-id
//!   table, per-subscription QoS grants, and a reason to keep a session alive
//!   across restarts. A SUBACK or UNSUBACK that arrives anyway decodes as
//!   [`Packet::Other`] with its type number, so an unexpected packet is
//!   *reported* rather than fatal — a broker we did not design for may send
//!   anything, and killing the telemetry feed over a packet type we ignore is
//!   the wrong trade.
//! * **The QoS 2 four-way handshake** (PUBREC / PUBREL / PUBCOMP). All three
//!   decode, so a peer's QoS 2 traffic stays framed and visible, but
//!   [`Publish::encode`] refuses QoS 2 rather than emitting a PUBLISH nobody
//!   will ever complete: a half-implemented QoS 2 is a message that is neither
//!   delivered nor known-lost, which is worse than refusing to send it.
//! * **TLS.** Not ours, and not cheaply ours. Run a sidecar (`stunnel`, or the
//!   broker's own loopback listener) and connect `tcp://`. A codec that quietly
//!   spoke plaintext to a host the operator configured as `mqtts://` would be
//!   the bug, so we do not pretend to have an opinion about transport at all.
//! * **Retained-message administration, `$SYS` polling, will *delivery*.** We
//!   declare a will in CONNECT because that costs three fields in a packet we
//!   are already writing, and nothing here depends on the broker firing it.
//!
//! Spec sections, OASIS MQTT v3.1.1: §2.2 (control packet types and the flag
//! nibble each one reserves), §2.2.3 and §3.1 (CONNECT), §3.1.2 (the connect
//! flags byte), §1.5.5 and §3.1.2.2 (the variable-length integer), §3.3.2 and
//! §4.7 (what makes a topic legal to publish to), §3.8.4 (PUBLISH and its
//! packet identifier).
//!
//! Three API notes for whoever wires this in. First, `encode` returns
//! `io::Result<Vec<u8>>` rather than `Vec<u8>`: an empty client id, a wildcard
//! topic and a QoS-2 publish are all things a caller can get wrong, and a
//! broker's only feedback for those is a closed socket some time later. Second,
//! [`Publish::pid`] is a field the *caller* owns — a packet identifier is a
//! property of the connection's in-flight window, not of one packet, so a codec
//! that invented one could hand the same id to two live QoS 1 publishes. Third,
//! the connect flags byte follows Figure 3.4 and not intuition: **clean session
//! is bit 1 and bit 0 is reserved**, so a plain anonymous CONNECT is `0x02`.
//! Every flag in it is pinned to its own bit by a test, because a layout that
//! is one place off still works against the lenient brokers and fails against
//! the one that enforces §3.1.2-3.

use std::io::{self, BufRead};

/// §3.1.2.2 protocol level for "MQTT 3.1.1". A broker that does not speak 4
/// says so in the CONNACK ([`ConnCode::UnacceptableProtocolVersion`]) rather
/// than pretending, so this byte is worth pinning.
pub const PROTOCOL_LEVEL: u8 = 4;
/// §3.1.2.1 protocol name: exactly these four ASCII bytes. `MQIsdp` (level 3)
/// is the other legal pairing and the two must not be mixed.
pub const PROTOCOL_NAME: &str = "MQTT";

/// §1.5.5: the remaining-length field is at most four bytes of seven data bits,
/// so `268 435 455` is the largest value that can be encoded at all.
pub const MAX_REMAINING: usize = 268_435_455;

/// The largest packet [`decode`] will allocate for. The spec's own ceiling is
/// [`MAX_REMAINING`], and honouring only that means a single desynchronised
/// byte — ours or the broker's — becomes a 256 MB allocation before it becomes
/// an error. A telemetry payload is tens to hundreds of bytes; if this ever
/// needs raising, raise it deliberately rather than removing the check.
pub const MAX_PACKET_LEN: usize = 1 << 20;

// §2.2.1: the control packet type is the high nibble of the first byte. Only
// the types this module writes or names are bound here; 8 (SUBSCRIBE), 9
// (SUBACK), 10 (UNSUBSCRIBE) and 11 (UNSUBACK) arrive as [`Packet::Other`].
const PKT_CONNECT: u8 = 1;
const PKT_CONNACK: u8 = 2;
const PKT_PUBLISH: u8 = 3;
const PKT_PUBACK: u8 = 4;
const PKT_PUBREC: u8 = 5;
const PKT_PUBREL: u8 = 6;
const PKT_PUBCOMP: u8 = 7;
const PKT_PINGREQ: u8 = 12;
const PKT_PINGRESP: u8 = 13;
const PKT_DISCONNECT: u8 = 14;

/// A caller-side mistake — we were asked to write something illegal. Distinct
/// from [`malformed`] so the daemon can log "our config is wrong" separately
/// from "this broker is strange" instead of one undifferentiated I/O error.
fn invalid(msg: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// The counterpart to [`invalid`]: the bytes on the stream are not a packet.
fn malformed(msg: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Quality of service (§1.5.1). `AtMostOnce` is the only one this daemon sends.
///
/// The three names are the spec's own terms (`MQTT-3.3.1-4` names the values
/// exactly this), so they are kept whole rather than shortened to satisfy
/// clippy's repeated-suffix lint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[allow(clippy::enum_variant_names, reason = "these are §1.5.1's terms")]
pub enum Qos {
    /// Fire and forget: no identifier, no acknowledgement, no retransmit.
    #[default]
    AtMostOnce = 0,
    /// At least once: a packet identifier and a PUBACK, retransmitted with DUP
    /// set until the broker answers.
    AtLeastOnce = 1,
    /// Exactly once. Decodable, never encodable here — see the module docs.
    ExactlyOnce = 2,
}

impl Qos {
    /// The two-bit value that goes into a flag byte.
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

/// §1.5.1 reserves `0b11`, so a QoS of 3 is a malformed packet rather than a
/// third service level. `Error = io::Error` keeps this module to one error type
/// for callers instead of a bespoke one plus an I/O one.
impl TryFrom<u8> for Qos {
    type Error = io::Error;

    fn try_from(value: u8) -> io::Result<Self> {
        match value {
            0 => Ok(Qos::AtMostOnce),
            1 => Ok(Qos::AtLeastOnce),
            2 => Ok(Qos::ExactlyOnce),
            other => Err(invalid(format!("reserved QoS value {other}"))),
        }
    }
}

/// §3.1.2.5 / §3.2.2: the last will and testament the broker publishes on our
/// behalf if our TCP connection dies without a DISCONNECT.
///
/// The payload is bytes, not a string: a will is a PUBLISH by another name, and
/// PUBLISH payloads are opaque.
#[derive(Debug, Clone, Copy)]
pub struct Will<'a> {
    pub topic: &'a str,
    pub payload: &'a [u8],
    pub qos: Qos,
    pub retain: bool,
}

/// §3.1 CONNECT: the one packet with a variable header *and* a payload, and the
/// one place where a flag bit that disagrees with a field is a protocol
/// violation rather than a cosmetic one.
#[derive(Debug, Clone, Copy)]
pub struct Connect<'a> {
    /// §3.1.3.1. Non-empty here, always: MQTT 3.1.1 permits a zero-length id
    /// *only* with clean session, and the broker then assigns one — an id that
    /// changes on every reconnect, which is exactly what an operator watching
    /// "who is publishing this?" cannot use.
    pub client_id: &'a str,
    /// §3.1.2.10, in seconds. The broker drops us after 1.5× this without a
    /// packet, so the caller has to PINGREQ at roughly half it.
    pub keep_alive_s: u16,
    /// §3.1.2.2. True means the broker keeps no session for us: no queued QoS 1
    /// messages, no subscriptions, nothing to resume.
    pub clean_session: bool,
    pub username: Option<&'a str>,
    pub password: Option<&'a str>,
    pub will: Option<Will<'a>>,
}

impl<'a> Connect<'a> {
    /// §3.1.2.3 / Figure 3.4, the flags byte: bit 7 user name, bit 6 password,
    /// bit 5 will retain, bits 4-3 will QoS, bit 2 will flag, bit 1 clean
    /// session, **bit 0 reserved and zero**.
    ///
    /// The positions are not intuitive and the spec's own §3.1.2.4 has to state
    /// "Position: bit 1" for clean session, because the natural guess — bit 0 —
    /// is the reserved one. §3.1.2-3 makes that guess fatal: the server MUST
    /// validate bit 0 as zero and disconnect a client that sets it. So a plain
    /// anonymous CONNECT with clean session is `0x02`, not `0x01`.
    ///
    /// Derived from the fields rather than stored beside them, because a flags
    /// byte that claims a will the payload does not carry is how a broker ends
    /// up reading the client id's length prefix as a topic length.
    pub fn flags(&self) -> u8 {
        let mut flags = u8::from(self.clean_session) << 1;
        if let Some(will) = &self.will {
            flags |= will.qos.as_u8() << 3;
            flags |= u8::from(will.retain) << 5;
            flags |= 1 << 2;
        }
        if self.password.is_some() {
            flags |= 1 << 6;
        }
        if self.username.is_some() {
            flags |= 1 << 7;
        }
        flags
    }

    /// The whole CONNECT packet, fixed header included.
    ///
    /// Three refusals, all of them a broker's "hang up and say nothing" case:
    /// an empty client id (see [`Connect::client_id`]), a password with no
    /// username (§3.1.2.9: the password flag MUST be zero when the user name
    /// flag is zero, so this is a flags byte that lies), and a will topic that
    /// could not be published to if the broker ever fired it.
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        if self.client_id.is_empty() {
            return Err(invalid(
                "empty client id: a broker-assigned id changes on every reconnect",
            ));
        }
        check_no_nul("client id", self.client_id)?;
        if self.password.is_some() && self.username.is_none() {
            return Err(invalid(
                "password without username: §3.1.2.9 requires the password flag to be 0 \
                 when the user name flag is 0",
            ));
        }
        if let Some(will) = &self.will {
            check_publish_topic(will.topic)?;
        }

        let mut body = Vec::with_capacity(10 + self.client_id.len() + 16);
        // Variable header: name, level, flags, keep alive.
        put_length_prefixed(&mut body, PROTOCOL_NAME.as_bytes())?;
        body.push(PROTOCOL_LEVEL);
        body.push(self.flags());
        body.extend_from_slice(&self.keep_alive_s.to_be_bytes());
        // Payload, in the order §3.2 fixes: id, will topic, will message,
        // user name, password. Reordering these is not a cosmetic bug — the
        // receiver has no field names, only the flags byte and this order.
        put_length_prefixed(&mut body, self.client_id.as_bytes())?;
        if let Some(will) = &self.will {
            put_length_prefixed(&mut body, will.topic.as_bytes())?;
            put_length_prefixed(&mut body, will.payload)?;
        }
        if let Some(name) = self.username {
            put_length_prefixed(&mut body, name.as_bytes())?;
        }
        if let Some(pass) = self.password {
            put_length_prefixed(&mut body, pass.as_bytes())?;
        }

        wrap(PKT_CONNECT << 4, &body)
    }
}

/// §3.8 PUBLISH we are sending.
///
/// `pid` is the caller's, for the reason in the module docs: identifiers have to
/// be unique among the *unacknowledged* publishes on this connection, and only
/// the caller can see that set. QoS 0 ignores it entirely.
#[derive(Debug, Clone, Copy, Default)]
pub struct Publish<'a> {
    pub topic: &'a str,
    pub payload: &'a [u8],
    pub qos: Qos,
    pub retain: bool,
    /// §2.2.1: "duplicate delivery", set only on a retransmission of a QoS 1
    /// publish the broker never acknowledged.
    pub dup: bool,
    /// Packet identifier (§2.3.1). Must be non-zero when `qos` is not
    /// [`Qos::AtMostOnce`]; ignored otherwise.
    pub pid: u16,
}

impl<'a> Publish<'a> {
    /// The fixed header byte: `0x30 | retain<<0 | qos<<1 | dup<<3` (§2.2.1).
    ///
    /// Retain, QoS and DUP all live *here*, not in the variable header, which
    /// is the single most common way a hand-written MQTT encoder ends up with a
    /// packet the broker parses as something else.
    pub fn fixed_header(&self) -> u8 {
        PKT_PUBLISH << 4
            | u8::from(self.retain)
            | (self.qos.as_u8() << 1)
            | (u8::from(self.dup) << 3)
    }

    /// The whole PUBLISH packet.
    ///
    /// Refuses QoS 2 rather than encoding a packet whose handshake nobody will
    /// run, and refuses a zero identifier at QoS 1 because §2.3.1 reserves zero
    /// — a broker that treats it as "no identifier" and one that treats it as
    /// "identifier 0, already in use" are both possible and neither is debugable
    /// from the outside.
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        check_publish_topic(self.topic)?;
        if self.qos == Qos::ExactlyOnce {
            return Err(invalid(
                "QoS 2 is not implemented: this codec never runs the PUBREC/PUBREL/PUBCOMP \
                 handshake, so a QoS 2 publish would be neither delivered nor known-lost",
            ));
        }
        if self.qos != Qos::AtMostOnce && self.pid == 0 {
            return Err(invalid(
                "QoS 1 publish with packet identifier 0: §2.3.1 reserves zero",
            ));
        }

        let mut body = Vec::with_capacity(2 + self.topic.len() + self.payload.len() + 2);
        put_length_prefixed(&mut body, self.topic.as_bytes())?;
        // The identifier sits between the topic and the payload, and only
        // exists above QoS 0. Emitting one at QoS 0 would shift the payload by
        // two bytes and deliver two bytes of pid as the start of the message.
        if self.qos != Qos::AtMostOnce {
            body.extend_from_slice(&self.pid.to_be_bytes());
        }
        body.extend_from_slice(self.payload);

        wrap(self.fixed_header(), &body)
    }
}

/// §3.12 PINGREQ: keep the broker's 1.5×keep-alive timer from expiring.
#[derive(Debug, Clone, Copy)]
pub struct PingReq;

impl PingReq {
    /// `C0 00` — no variable header, no payload, reserved flags zero.
    pub fn encode(&self) -> Vec<u8> {
        vec![PKT_PINGREQ << 4, 0]
    }
}

/// §3.14 DISCONNECT: the graceful goodbye.
#[derive(Debug, Clone, Copy)]
pub struct Disconnect;

impl Disconnect {
    /// `E0 00`. Sending this is what tells the broker *not* to publish our will
    /// — closing the socket without it is indistinguishable from a crash.
    pub fn encode(&self) -> Vec<u8> {
        vec![PKT_DISCONNECT << 4, 0]
    }
}

/// §3.4 PUBACK: "I have this one, stop retransmitting it". We answer a broker's
/// QoS 1 PUBLISH with this, echoing the identifier back unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PubAck(pub u16);

impl PubAck {
    /// `40 02 <pid be16>`; the reserved low nibble is zero (§2.2.1).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4);
        out.push(PKT_PUBACK << 4);
        out.push(2);
        out.extend_from_slice(&self.0.to_be_bytes());
        out
    }
}

/// §3.2.2 CONNACK: the broker's verdict, and the only packet whose *body* is
/// two bytes. Decoding it is the difference between "the broker is slow" and
/// "the broker refused us and here is why".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnAck {
    /// §3.2.2.3: true means the broker resumed a session we did not ask it to
    /// forget, so any QoS 1 messages it had queued for us are still there.
    pub session_present: bool,
    pub code: ConnCode,
}

/// §3.2.2.3 connect return codes, 0..=5.
///
/// Values above 5 are reserved by the spec. A broker sending one is not
/// something we can name, so [`decode`] reports it as malformed rather than
/// inventing a variant — the operator needs to see "code 7" in the log, not
/// "NotAuthorized" for a reason that has nothing to do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnCode {
    Accepted = 0,
    UnacceptableProtocolVersion = 1,
    IdentifierRejected = 2,
    ServerUnavailable = 3,
    BadUsernameOrPassword = 4,
    NotAuthorized = 5,
}

impl ConnCode {
    /// One line an operator can act on, in the terms they configured the broker
    /// in. This is the whole reason the enum exists as six named variants rather
    /// than a `u8`: a bare `connack 5` tells nobody that the fix is on the
    /// broker, not in our config.
    pub fn explain(self) -> &'static str {
        match self {
            ConnCode::Accepted => "connected",
            ConnCode::UnacceptableProtocolVersion => {
                "broker does not speak MQTT 3.1.1 (protocol level 4)"
            }
            ConnCode::IdentifierRejected => {
                "broker rejected the client id: change [mqtt] client_id"
            }
            ConnCode::ServerUnavailable => "broker is not accepting connections",
            ConnCode::BadUsernameOrPassword => "username or password is wrong",
            ConnCode::NotAuthorized => "credentials are valid but not allowed to connect",
        }
    }

    /// The wire value, for tests and for a log line that quotes the byte.
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    fn from_u8(value: u8) -> io::Result<Self> {
        let code = match value {
            0 => ConnCode::Accepted,
            1 => ConnCode::UnacceptableProtocolVersion,
            2 => ConnCode::IdentifierRejected,
            3 => ConnCode::ServerUnavailable,
            4 => ConnCode::BadUsernameOrPassword,
            5 => ConnCode::NotAuthorized,
            other => {
                return Err(malformed(format!(
                    "CONNACK return code {other} is reserved by §3.2.2.3"
                )))
            }
        };
        Ok(code)
    }
}

/// A PUBLISH as it arrived. The inbound counterpart to [`Publish`], and a
/// different type rather than the same one with owned fields because the two
/// carry different facts: inbound keeps the identifier as `Option` (a QoS 0
/// publish has none, and `None` is the truth rather than a `0` that means
/// "reserved"), and inbound has to own its topic and payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishIn {
    pub topic: String,
    pub payload: Vec<u8>,
    pub qos: Qos,
    pub retain: bool,
    pub dup: bool,
    /// Present exactly when `qos` is not [`Qos::AtMostOnce`] (§3.8.4).
    pub pid: Option<u16>,
}

/// One packet off the wire, as far as this module understands it.
///
/// Every kind a broker may send is either named or reported: the six we care
/// about plus [`Packet::Other`] for the rest, which carries the type number so
/// the caller can log it. Nothing here is silently dropped, because the failure
/// mode being designed against is a daemon that stops making sense and says
/// nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    ConnAck(ConnAck),
    Publish(PublishIn),
    PubAck(u16),
    PubRec(u16),
    PubRel(u16),
    PubComp(u16),
    /// §3.11: some brokers do send PINGREQ to a client. Harmless, and the answer
    /// is a PINGRESP; it is named rather than `Other` so the caller can tell a
    /// keepalive question from an unknown packet type.
    PingReq,
    PingResp,
    /// A type we do not implement — 8 SUBSCRIBE, 9 SUBACK, 10 UNSUBSCRIBE,
    /// 11 UNSUBACK, or a number the spec has not assigned. Its body has still
    /// been consumed, so the stream stays framed.
    Other {
        kind: u8,
    },
}

impl Packet {
    /// The §2.2.1 type number, for a log line. For [`Packet::Other`] this is the
    /// number as it arrived, which is the whole point of that variant.
    pub fn kind(&self) -> u8 {
        match self {
            Packet::ConnAck(_) => PKT_CONNACK,
            Packet::Publish(_) => PKT_PUBLISH,
            Packet::PubAck(_) => PKT_PUBACK,
            Packet::PubRec(_) => PKT_PUBREC,
            Packet::PubRel(_) => PKT_PUBREL,
            Packet::PubComp(_) => PKT_PUBCOMP,
            Packet::PingReq => PKT_PINGREQ,
            Packet::PingResp => PKT_PINGRESP,
            Packet::Other { kind } => *kind,
        }
    }
}

/// Read one packet.
///
/// Blocking, and it consumes exactly one packet's bytes: safe to call in a loop
/// over a `BufReader<TcpStream>`, and safe to interleave with writes. A clean
/// EOF between packets is `ErrorKind::UnexpectedEof` from the first byte read,
/// which is how the caller distinguishes "the broker closed the connection" from
/// "the broker sent half a packet and then closed it" — both are `UnexpectedEof`
/// here, and both mean reconnect; what it must never be is a panic.
///
/// Errors are `ErrorKind::InvalidData` for anything malformed. Reserved flag
/// nibbles are enforced (§2.2.1) rather than ignored: a PUBACK whose reserved
/// bits are non-zero is a peer that is not speaking 3.1.1, and accepting it
/// means trusting the two bytes we are about to treat as an identifier.
pub fn decode(stream: &mut impl BufRead) -> io::Result<Packet> {
    let first = read_byte(stream)?;
    let kind = first >> 4;
    let flags = first & 0x0f;
    let remaining = read_dpi(stream)?;
    if remaining > MAX_PACKET_LEN {
        return Err(malformed(format!(
            "{kind} claims a {remaining}-byte body, over the {}-byte limit",
            MAX_PACKET_LEN
        )));
    }
    // Read the body before deciding anything: an unknown kind still has to be
    // consumed or every packet after it is mis-framed.
    let mut body = vec![0u8; remaining];
    stream.read_exact(&mut body)?;
    dispatch(kind, flags, &body)
}

/// Split a fixed header's kind and flags from an already-read body.
fn dispatch(kind: u8, flags: u8, body: &[u8]) -> io::Result<Packet> {
    match kind {
        PKT_CONNACK => {
            // §2.2.1: the whole low nibble of a CONNACK's first byte is reserved
            // and must be zero. Non-zero means we are not reading what we think.
            require_flags(PKT_CONNACK, flags, 0)?;
            if body.len() != 2 {
                return Err(malformed(format!(
                    "CONNACK body is {} bytes, §3.2.2 says 2",
                    body.len()
                )));
            }
            Ok(Packet::ConnAck(ConnAck {
                // Bit 0 of the acknowledge flags; bits 1-7 are reserved and
                // deliberately not inspected — a future revision may use them.
                session_present: body[0] & 0x01 != 0,
                code: ConnCode::from_u8(body[1])?,
            }))
        }
        PKT_PUBLISH => Ok(Packet::Publish(decode_publish(flags, body)?)),
        PKT_PUBACK => Ok(Packet::PubAck(decode_ack(PKT_PUBACK, flags, body, 0)?)),
        PKT_PUBREC => Ok(Packet::PubRec(decode_ack(PKT_PUBREC, flags, body, 0)?)),
        // §2.2.1: PUBREL is the one acknowledgement whose reserved bits MUST be
        // `0010`, so it is the one that cannot share the zero check.
        PKT_PUBREL => Ok(Packet::PubRel(decode_ack(PKT_PUBREL, flags, body, 0b0010)?)),
        PKT_PUBCOMP => Ok(Packet::PubComp(decode_ack(PKT_PUBCOMP, flags, body, 0)?)),
        PKT_PINGREQ => {
            require_flags(PKT_PINGREQ, flags, 0)?;
            require_empty(PKT_PINGREQ, body)?;
            Ok(Packet::PingReq)
        }
        PKT_PINGRESP => {
            require_flags(PKT_PINGRESP, flags, 0)?;
            require_empty(PKT_PINGRESP, body)?;
            Ok(Packet::PingResp)
        }
        _ => Ok(Packet::Other { kind }),
    }
}

/// §3.8.4. QoS 2 arrives as a *value* here even though [`Publish::encode`]
/// refuses to send one: a peer's QoS 2 is that peer's business, and the choice
/// is between surfacing it and dropping the stream.
fn decode_publish(flags: u8, body: &[u8]) -> io::Result<PublishIn> {
    let dup = (flags >> 3) & 1 != 0;
    let qos = Qos::try_from((flags >> 1) & 0x03).map_err(|_| {
        malformed(format!(
            "PUBLISH with reserved QoS bits {:02b}",
            (flags >> 1) & 0x03
        ))
    })?;
    let retain = flags & 1 != 0;

    if body.len() < 2 {
        return Err(malformed(format!(
            "PUBLISH body is {} bytes, too short for a topic length prefix",
            body.len()
        )));
    }
    let topic_len = u16::from_be_bytes([body[0], body[1]]) as usize;
    let end = 2 + topic_len;
    let raw = body.get(2..end).ok_or_else(|| {
        malformed(format!(
            "PUBLISH declares a {topic_len}-byte topic in a {}-byte body",
            body.len()
        ))
    })?;
    // §1.5.3 says the topic is UTF-8; a broker that sends otherwise is broken,
    // and lossy-decoding it would silently rename the topic we route on.
    let topic = std::str::from_utf8(raw)
        .map_err(|e| malformed(format!("PUBLISH topic is not valid UTF-8: {e}")))?;
    if topic.is_empty() {
        return Err(malformed("PUBLISH with an empty topic (§4.7)"));
    }

    let mut at = end;
    let pid = if qos == Qos::AtMostOnce {
        None
    } else {
        let bytes = body.get(at..at + 2).ok_or_else(|| {
            malformed(format!(
                "QoS {} PUBLISH without its packet identifier",
                qos.as_u8()
            ))
        })?;
        at += 2;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    };

    Ok(PublishIn {
        // Wildcards in a *received* publish topic are a broker bug (§4.7), but
        // one we can carry: refusing here would drop a payload we can read, and
        // the encoder is where refusing actually prevents anything.
        topic: topic.to_string(),
        payload: body[at..].to_vec(),
        qos,
        retain,
        dup,
        pid,
    })
}

/// The two-byte packet identifier that is the whole body of PUBACK / PUBREC /
/// PUBREL / PUBCOMP (§3.4, §3.5, §3.6, §3.7), checked against the reserved-flag
/// value that particular packet type is required to carry.
fn decode_ack(kind: u8, flags: u8, body: &[u8], required: u8) -> io::Result<u16> {
    require_flags(kind, flags, required)?;
    if body.len() != 2 {
        return Err(malformed(format!(
            "{} body is {} bytes, the packet identifier is 2",
            kind_name(kind),
            body.len()
        )));
    }
    Ok(u16::from_be_bytes([body[0], body[1]]))
}

fn require_flags(kind: u8, flags: u8, required: u8) -> io::Result<()> {
    if flags != required {
        return Err(malformed(format!(
            "{} reserved flag bits are {flags:04b}, §2.2.1 requires {required:04b}",
            kind_name(kind)
        )));
    }
    Ok(())
}

fn require_empty(kind: u8, body: &[u8]) -> io::Result<()> {
    if !body.is_empty() {
        return Err(malformed(format!(
            "{} has a {}-byte body and no variable header",
            kind_name(kind),
            body.len()
        )));
    }
    Ok(())
}

/// For error messages only. A number is not something an operator greps for.
fn kind_name(kind: u8) -> &'static str {
    match kind {
        PKT_CONNECT => "CONNECT",
        PKT_CONNACK => "CONNACK",
        PKT_PUBLISH => "PUBLISH",
        PKT_PUBACK => "PUBACK",
        PKT_PUBREC => "PUBREC",
        PKT_PUBREL => "PUBREL",
        PKT_PUBCOMP => "PUBCOMP",
        8 => "SUBSCRIBE",
        9 => "SUBACK",
        10 => "UNSUBSCRIBE",
        11 => "UNSUBACK",
        PKT_PINGREQ => "PINGREQ",
        PKT_PINGRESP => "PINGRESP",
        PKT_DISCONNECT => "DISCONNECT",
        _ => "an unknown packet",
    }
}

/// One byte, taken from whatever buffer the caller already has.
///
/// Written against `fill_buf`/`consume` rather than `Read::read_u8` for two
/// reasons: `read_u8` is not in this toolchain's stable `Read`, and a
/// byte-at-a-time `read()` on a `TcpStream` would issue one syscall per byte of
/// the fixed header — exactly the bytes we read on every single packet.
///
/// An empty buffer is EOF, and the error says so as `UnexpectedEof`: the caller
/// treats that as "reconnect", not as "this broker is broken".
fn read_byte(stream: &mut impl BufRead) -> io::Result<u8> {
    match stream.fill_buf()?.first() {
        Some(&byte) => {
            stream.consume(1);
            Ok(byte)
        }
        None => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "stream closed between packets",
        )),
    }
}

/// Assemble a packet: fixed header byte, remaining length, body.
fn wrap(header: u8, body: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(2 + body.len());
    out.push(header);
    write_dpi(&mut out, body.len())?;
    out.extend_from_slice(body);
    Ok(out)
}

/// §1.5.5 variable-byte integer, the encoder half.
///
/// Seven data bits per byte, high bit meaning "another byte follows", least
/// significant group first — so 128 is `80 01` and *not* `01 80`. Byte order
/// here is the classic MQTT bug and it is why the four boundary values are
/// pinned in a test rather than trusted.
fn write_dpi(out: &mut Vec<u8>, mut value: usize) -> io::Result<()> {
    if value > MAX_REMAINING {
        return Err(invalid(format!(
            "{value} needs more than the four bytes §1.5.5 allows (max {MAX_REMAINING})"
        )));
    }
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            return Ok(());
        }
    }
}

/// §1.5.5 variable-byte integer, the decoder half.
///
/// A fifth continuation byte is refused rather than wrapped: four bytes are the
/// format's limit, so a stream that keeps setting the high bit is either not
/// MQTT or has already lost its framing, and continuing would desynchronise
/// every read after this one.
fn read_dpi(stream: &mut impl BufRead) -> io::Result<usize> {
    let mut value: usize = 0;
    let mut shift = 0u32;
    for _ in 0..4 {
        let byte = read_byte(stream)?;
        value |= usize::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
    Err(malformed(
        "remaining length needs a fifth continuation byte; §1.5.5 stops at four",
    ))
}

/// A u16-length-prefixed field (§1.5.3 strings, §3.2.2.5 the will payload,
/// §3.2.3 the password — all three are the same two bytes and a blob).
///
/// Refuses to truncate: writing `0xFFFF` over a longer field would produce a
/// packet that parses, and the bytes past the declared length would be read by
/// the broker as the *next packet's* header. That is the failure that eats a
/// whole session, so it is an error at the call site instead.
fn put_length_prefixed(out: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
    let Ok(len) = u16::try_from(bytes.len()) else {
        return Err(invalid(format!(
            "{} bytes will not fit the u16 length prefix",
            bytes.len()
        )));
    };
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

/// §3.3.2 / §4.7: what a topic we *publish to* must look like.
///
/// UTF-8 validity is free — it is a `&str`. The spec's other restrictions
/// (control characters and `>` are "SHOULD NOT" appear) are deliberately not
/// enforced: they cannot break framing, and a check that rejects a topic the
/// operator configured is a worse outcome than a broker that rejects it loudly.
/// The four checks below are the ones that produce a packet a broker mis-parses,
/// mis-routes, or is required by §1.5.3-2 to close the connection over.
fn check_publish_topic(topic: &str) -> io::Result<()> {
    if topic.is_empty() {
        return Err(invalid("PUBLISH topic must not be empty (§4.7)"));
    }
    if topic.contains('#') || topic.contains('+') {
        return Err(invalid(
            "PUBLISH topic must not contain a wildcard (`#` or `+`): those are subscription \
             filters only (§4.7)",
        ));
    }
    if topic.len() > u16::MAX as usize {
        return Err(invalid(format!(
            "PUBLISH topic is {} bytes, over the 65535 a u16 length prefix can carry",
            topic.len()
        )));
    }
    check_no_nul("PUBLISH topic", topic)?;
    Ok(())
}

/// §1.5.3-2: a UTF-8 encoded string MUST NOT contain U+0000, and a receiver that
/// sees one MUST close the Network Connection. So a NUL that slipped in from a
/// formatted string is not a cosmetic wart — it costs the whole session, on a
/// broker side we do not get to read the reason from.
fn check_no_nul(what: &str, value: &str) -> io::Result<()> {
    if value.contains('\0') {
        return Err(invalid(format!(
            "{what} contains U+0000, which §1.5.3 forbids"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};

    /// Encode a remaining length on its own.
    fn dpi(value: usize) -> Vec<u8> {
        let mut out = Vec::new();
        write_dpi(&mut out, value).unwrap();
        out
    }

    /// Split a packet the way [`decode`] does, through the module's own private
    /// readers. A test that inspects a CONNECT should be reading it the way a
    /// broker does, not with its own arithmetic that can be wrong in a way the
    /// encoder is not.
    fn split(bytes: &[u8]) -> (u8, Vec<u8>) {
        let mut cur = Cursor::new(bytes.to_vec());
        let first = read_byte(&mut cur).unwrap();
        let len = read_dpi(&mut cur).unwrap();
        let mut body = vec![0u8; len];
        io::Read::read_exact(&mut cur, &mut body).unwrap();
        (first, body)
    }

    /// A length-prefixed field, advancing `at` past it.
    fn take_prefixed(body: &[u8], at: &mut usize) -> Vec<u8> {
        let len = u16::from_be_bytes([body[*at], body[*at + 1]]) as usize;
        *at += 2;
        let out = body[*at..*at + len].to_vec();
        *at += len;
        out
    }

    /// A CONNECT read back out of its own bytes.
    ///
    /// [`decode`] has no CONNECT arm — we never *receive* one — so this is what
    /// makes "encode it, then decode it" an honest round trip for the packet
    /// that carries the most flags.
    #[derive(Debug, PartialEq)]
    struct ConnectView {
        name: String,
        level: u8,
        flags: u8,
        keep_alive: u16,
        /// The payload's length-prefixed fields, in wire order: id, [will
        /// topic, will payload], [user name], [password].
        fields: Vec<Vec<u8>>,
    }

    fn connect_view(bytes: &[u8]) -> ConnectView {
        let (first, body) = split(bytes);
        assert_eq!(first >> 4, PKT_CONNECT);
        assert_eq!(first & 0x0f, 0, "§2.2.1: CONNECT's reserved nibble is 0");
        let mut at = 0;
        let name = String::from_utf8(take_prefixed(&body, &mut at)).unwrap();
        let level = body[at];
        let flags = body[at + 1];
        let keep_alive = u16::from_be_bytes([body[at + 2], body[at + 3]]);
        at += 4;
        let mut fields = Vec::new();
        while at < body.len() {
            fields.push(take_prefixed(&body, &mut at));
        }
        assert_eq!(
            at,
            body.len(),
            "every payload byte is part of a length-prefixed field"
        );
        ConnectView {
            name,
            level,
            flags,
            keep_alive,
            fields,
        }
    }

    fn plain<'a>(id: &'a str) -> Connect<'a> {
        Connect {
            client_id: id,
            keep_alive_s: 60,
            clean_session: true,
            username: None,
            password: None,
            will: None,
        }
    }

    fn publish<'a>(topic: &'a str, payload: &'a [u8]) -> Publish<'a> {
        Publish {
            topic,
            payload,
            ..Default::default()
        }
    }

    // ---------------------------------------------------------------- DPI ----

    /// §1.5.5's four boundary values, pinned as bytes rather than as a round
    /// trip: a most-significant-group-first encoder round-trips against its own
    /// decoder perfectly and still produces a packet no broker can read.
    #[test]
    fn a_remaining_length_of_127_is_one_byte_and_128_is_two() {
        assert_eq!(dpi(0), [0x00]);
        assert_eq!(dpi(127), [0x7F]);
        assert_eq!(dpi(128), [0x80, 0x01]);
        assert_eq!(dpi(16_383), [0xFF, 0x7F]);
        assert_eq!(dpi(16_384), [0x80, 0x80, 0x01]);
        assert_eq!(dpi(2_097_151), [0xFF, 0xFF, 0x7F]);
        assert_eq!(dpi(MAX_REMAINING), [0xFF, 0xFF, 0xFF, 0x7F]);
    }

    #[test]
    fn a_two_byte_remaining_length_round_trips() {
        for value in [
            0,
            1,
            127,
            128,
            255,
            256,
            16_383,
            16_384,
            2_097_151,
            2_097_152,
            MAX_REMAINING,
        ] {
            let bytes = dpi(value);
            let mut cur = Cursor::new(bytes.clone());
            assert_eq!(
                read_dpi(&mut cur).unwrap(),
                value,
                "{value} encoded as {bytes:?}"
            );
            assert_eq!(
                cur.position() as usize,
                bytes.len(),
                "{value}: the reader stopped inside the integer"
            );
        }
    }

    #[test]
    fn the_encoder_refuses_a_length_needing_a_fifth_byte() {
        let err = write_dpi(&mut Vec::new(), MAX_REMAINING + 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        // The limit itself is still encodable — the check is "more than four",
        // not "four".
        assert_eq!(dpi(MAX_REMAINING).len(), 4);
    }

    /// A fifth continuation byte is refused rather than masked into a value:
    /// four bytes is the format's limit, so a stream that keeps setting the
    /// high bit has already lost its framing, and continuing would mis-parse
    /// every packet after this one.
    #[test]
    fn the_decoder_refuses_a_fifth_continuation_byte() {
        let mut cur = Cursor::new(vec![0x80, 0x80, 0x80, 0x80, 0x01]);
        let err = read_dpi(&mut cur).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_truncated_remaining_length_is_an_eof_not_a_panic() {
        // `80` promises another byte and the stream has none.
        let mut cur = Cursor::new(vec![0x80]);
        let err = read_dpi(&mut cur).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    // ------------------------------------------------------------- CONNECT ----

    /// The first twelve bytes, computed rather than copied from a spec table:
    /// the remaining length is **13**, not the 10 a variable-header-only count
    /// gives, because the payload's client id (two length bytes plus the
    /// character) is inside it. Pinning the whole packet is what keeps that
    /// arithmetic honest.
    #[test]
    fn a_plain_connect_is_the_exact_bytes_a_broker_expects() {
        let bytes = plain("a").encode().unwrap();
        assert_eq!(plain("a").flags(), 0x02, "clean session and nothing else");
        assert_eq!(
            bytes,
            [
                0x10, 0x0D, // CONNECT, remaining length 13
                0x00, 0x04, b'M', b'Q', b'T', b'T', // name
                0x04, // level 4 = 3.1.1
                0x02, // flags
                0x00, 0x3C, // keep alive 60
                0x00, 0x01, b'a', // client id
            ]
        );
        assert_eq!(
            &bytes[..12],
            &[0x10, 0x0D, 0x00, 0x04, b'M', b'Q', b'T', b'T', 0x04, 0x02, 0x00, 0x3C]
        );
    }

    /// Each flag on its own, pinned to the byte the spec's Figure 3.4 gives it.
    /// A single shifted constant — clean session at bit 0 instead of bit 1 —
    /// would still produce a packet that most brokers accept, which is the worst
    /// kind of bug: it works until it meets a server that enforces §3.1.2-3
    /// ("the server MUST validate the reserved flag is zero and disconnect").
    #[test]
    fn each_connect_flag_sits_on_the_bit_the_spec_puts_it_on() {
        let will = |qos: Qos, retain: bool| Will {
            topic: "t",
            payload: b"p",
            qos,
            retain,
        };
        assert_eq!(plain("c").flags(), 0x02, "clean session is bit 1");
        assert_eq!(
            Connect {
                clean_session: false,
                ..plain("c")
            }
            .flags(),
            0x00,
            "and bit 0 stays zero either way"
        );
        assert_eq!(
            Connect {
                will: Some(will(Qos::AtMostOnce, false)),
                ..plain("c")
            }
            .flags(),
            0x06,
            "will flag is bit 2, QoS 0 adds nothing"
        );
        assert_eq!(
            Connect {
                will: Some(will(Qos::AtLeastOnce, false)),
                ..plain("c")
            }
            .flags(),
            0x0E,
            "will QoS 1 is bit 3"
        );
        assert_eq!(
            Connect {
                will: Some(will(Qos::ExactlyOnce, false)),
                ..plain("c")
            }
            .flags(),
            0x16,
            "will QoS 2 is bits 4 and 3"
        );
        assert_eq!(
            Connect {
                will: Some(will(Qos::AtMostOnce, true)),
                ..plain("c")
            }
            .flags(),
            0x26,
            "will retain is bit 5"
        );
        assert_eq!(
            Connect {
                username: Some("u"),
                password: Some("p"),
                ..plain("c")
            }
            .flags(),
            0xC2,
            "password is bit 6, user name is bit 7"
        );
    }

    #[test]
    fn a_zero_length_client_id_is_refused_locally() {
        let err = plain("").encode().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        // Not "clean session makes it legal": we refuse it either way, because
        // the broker-assigned id it would earn us changes on every reconnect.
        let err = Connect {
            client_id: "",
            clean_session: false,
            ..plain("")
        }
        .encode()
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// §3.1.2.9: the password flag MUST be zero when the user name flag is
    /// zero. A broker is free to read the two flags as one broken field and
    /// reject the connection for a reason that points at the wrong config key.
    #[test]
    fn a_password_without_a_username_is_refused() {
        let err = Connect {
            password: Some("hunter2"),
            ..plain("bench")
        }
        .encode()
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_will_with_an_unpublishable_topic_is_refused() {
        // The will is a PUBLISH the broker makes later, on our behalf. A topic
        // we could not publish to now is a will that can never fire.
        for topic in ["", "a/#", "a/+/b"] {
            let err = Connect {
                will: Some(Will {
                    topic,
                    payload: b"gone",
                    qos: Qos::AtLeastOnce,
                    retain: false,
                }),
                ..plain("bench")
            }
            .encode()
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "topic {topic:?}");
        }
    }

    #[test]
    fn a_connect_with_will_and_auth_sets_every_flag_it_claims() {
        let c = Connect {
            client_id: "bench",
            keep_alive_s: 30,
            clean_session: true,
            username: Some("rr"),
            password: Some("s3cret"),
            will: Some(Will {
                topic: "rr/status",
                payload: b"offline",
                qos: Qos::AtLeastOnce,
                retain: true,
            }),
        };
        // clean(1<<1) | will flag(1<<2) | will QoS 1(1<<3) | will retain(1<<5)
        // | password(1<<6) | user name(1<<7), and bit 0 left zero.
        assert_eq!(c.flags(), 0b1110_1110);
        let bytes = c.encode().unwrap();
        let view = connect_view(&bytes);
        assert_eq!(
            view,
            ConnectView {
                name: "MQTT".into(),
                level: PROTOCOL_LEVEL,
                flags: 0b1110_1110,
                keep_alive: 30,
                fields: vec![
                    b"bench".to_vec(),
                    b"rr/status".to_vec(),
                    b"offline".to_vec(),
                    b"rr".to_vec(),
                    b"s3cret".to_vec(),
                ],
            }
        );
        // The remaining length covers the payload, not just the variable header:
        // 10 header + id(2+5) + will topic(2+9) + will payload(2+7) +
        // user name(2+2) + password(2+6).
        let (first, body) = split(&bytes);
        assert_eq!(first, PKT_CONNECT << 4);
        assert_eq!(body.len(), 10 + 7 + 11 + 9 + 4 + 8);
    }

    #[test]
    fn a_connect_round_trips_with_and_without_will_and_auth() {
        let anonymous = plain("rustrepeater-bench");
        let view = connect_view(&anonymous.encode().unwrap());
        assert_eq!(
            view,
            ConnectView {
                name: PROTOCOL_NAME.into(),
                level: 4,
                flags: 0x02,
                keep_alive: 60,
                fields: vec![b"rustrepeater-bench".to_vec()],
            }
        );

        let authenticated = Connect {
            client_id: "bench",
            keep_alive_s: 120,
            clean_session: false,
            username: Some("user"),
            password: Some("pass"),
            will: None,
        };
        let view = connect_view(&authenticated.encode().unwrap());
        assert_eq!(view.flags, 0b1100_0000, "clean session clear, auth set");
        assert_eq!(view.keep_alive, 120);
        assert_eq!(
            view.fields,
            vec![b"bench".to_vec(), b"user".to_vec(), b"pass".to_vec()]
        );
    }

    // ------------------------------------------------------------- PUBLISH ----

    /// Decode a whole packet from bytes in one call, so each test reads as an
    /// assertion about the wire rather than about `Cursor` plumbing.
    fn decoded(bytes: &[u8]) -> io::Result<Packet> {
        decode(&mut Cursor::new(bytes.to_vec()))
    }

    fn got(bytes: &[u8]) -> Packet {
        decoded(bytes).expect("the fixture is a valid packet")
    }

    #[test]
    fn a_qos_zero_publish_carries_no_packet_identifier() {
        let bytes = publish("a/b", b"hi").encode().unwrap();
        assert_eq!(
            bytes,
            [
                0x30, 0x07, // PUBLISH, no flags, 7 bytes
                0x00, 0x03, b'a', b'/', b'b', // topic
                b'h', b'i', // payload starts here, not two bytes later
            ]
        );
    }

    /// The identifier goes *between* the topic and the payload (§3.8.4). Put it
    /// before the topic and the broker reads the pid as the topic's length; put
    /// it after the payload and it is simply lost.
    #[test]
    fn a_qos_one_publish_puts_a_nonzero_packet_identifier_after_the_topic() {
        let p = Publish {
            qos: Qos::AtLeastOnce,
            pid: 0x1234,
            ..publish("a/b", b"hi")
        };
        let bytes = p.encode().unwrap();
        assert_eq!(
            bytes,
            [
                0x32, 0x09, // PUBLISH, QoS 1, 9 bytes
                0x00, 0x03, b'a', b'/', b'b', // topic
                0x12, 0x34, // packet identifier, big endian
                b'h', b'i',
            ]
        );
    }

    #[test]
    fn a_retained_qos_zero_publish_sets_only_the_retain_bit() {
        let p = Publish {
            retain: true,
            ..publish("a/b", b"hi")
        };
        assert_eq!(p.fixed_header(), 0x31);
        let bytes = p.encode().unwrap();
        assert_eq!(&bytes[..2], &[0x31, 0x07]);
    }

    #[test]
    fn dup_and_retain_and_qos_all_live_in_the_same_flag_byte() {
        // 0x30 | dup<<3 | qos<<1 | retain: the three bits are neighbours, and a
        // shift that is off by one turns "retained" into "QoS 2".
        assert_eq!(
            Publish {
                qos: Qos::AtLeastOnce,
                dup: true,
                ..publish("t", b"x")
            }
            .fixed_header(),
            0x3A
        );
        assert_eq!(
            Publish {
                qos: Qos::ExactlyOnce,
                retain: true,
                ..publish("t", b"x")
            }
            .fixed_header(),
            0x35
        );
        assert_eq!(publish("t", b"x").fixed_header(), 0x30);
    }

    #[test]
    fn a_qos_zero_publish_ignores_the_packet_identifier_it_is_handed() {
        // A stale pid on a QoS 0 publish must not leak into the packet: two
        // extra bytes would arrive as the first two bytes of the payload.
        let p = Publish {
            pid: 7,
            ..publish("a/b", b"hi")
        };
        assert_eq!(p.encode().unwrap(), publish("a/b", b"hi").encode().unwrap());
    }

    /// QoS 2 is refused, not downgraded and not encoded. A QoS 2 PUBLISH whose
    /// handshake nobody runs is a message that is neither delivered nor known
    /// to have failed, and the daemon has no way to report that to the operator.
    #[test]
    fn a_qos_two_publish_is_refused_rather_than_mis_encoded() {
        let p = Publish {
            qos: Qos::ExactlyOnce,
            pid: 1,
            ..publish("a/b", b"hi")
        };
        let err = p.encode().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_qos_one_publish_with_a_zero_packet_identifier_is_refused() {
        let err = Publish {
            qos: Qos::AtLeastOnce,
            pid: 0,
            ..publish("a/b", b"hi")
        }
        .encode()
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// §4.7: the wildcards are subscription filters, and a broker is entitled
    /// to reject — or route strangely — a publish that contains one. Catching
    /// it here means the operator sees "your topic is wrong" instead of silence.
    #[test]
    fn a_wildcard_topic_is_refused_in_a_publish() {
        for topic in ["a/#", "#", "+", "a/+/b", "a/+"] {
            let err = publish(topic, b"x").encode().unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "topic {topic:?}");
        }
    }

    #[test]
    fn an_empty_topic_is_refused_in_a_publish() {
        let err = publish("", b"x").encode().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// §1.5.3-2 makes a NUL in any string field a connection-killer rather than
    /// a cosmetic problem — the receiver MUST close the Network Connection. So
    /// the local error is the only place anyone can still learn *which* field
    /// had it; the broker's contribution is a dropped session and no reason.
    #[test]
    fn a_nul_in_a_topic_or_a_client_id_is_refused() {
        let err = publish("rr/\0/status", b"x").encode().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let err = plain("bench\0").encode().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// The length prefix is a u16. Truncating it would produce a packet that
    /// parses, whose surplus bytes the broker reads as the *next* packet's
    /// header — a desynchronised session, blamed on the broker.
    #[test]
    fn a_topic_longer_than_65535_bytes_is_refused() {
        let topic = "a".repeat(u16::MAX as usize + 1);
        let err = publish(&topic, b"x").encode().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        // The largest legal topic is exactly one byte less.
        let ok = "a".repeat(u16::MAX as usize);
        let bytes = publish(&ok, b"x").encode().unwrap();
        // 2 + 65535 + 1 = 65538 bytes of body, which is three DPI bytes:
        // 65538 = 0x02 + 0x00·128 + 0x04·16384, continuation bits on the first two.
        assert_eq!(&bytes[..4], &[0x30, 0x82, 0x80, 0x04]);
        assert_eq!(&bytes[4..6], &[0xFF, 0xFF]);
        assert_eq!(bytes.len(), 1 + 3 + 2 + 65535 + 1);
    }

    #[test]
    fn a_qos_zero_publish_round_trips_through_the_decoder() {
        let p = publish("rustrepeater/metrics", b"tx=42");
        let bytes = p.encode().unwrap();
        assert_eq!(
            got(&bytes),
            Packet::Publish(PublishIn {
                topic: "rustrepeater/metrics".into(),
                payload: b"tx=42".to_vec(),
                qos: Qos::AtMostOnce,
                retain: false,
                dup: false,
                pid: None,
            })
        );
    }

    #[test]
    fn a_qos_one_retained_publish_round_trips_through_the_decoder() {
        let p = Publish {
            qos: Qos::AtLeastOnce,
            retain: true,
            dup: true,
            pid: 0xF00D,
            ..publish("rr/status", b"[1,2,3]")
        };
        let bytes = p.encode().unwrap();
        assert_eq!(
            got(&bytes),
            Packet::Publish(PublishIn {
                topic: "rr/status".into(),
                payload: b"[1,2,3]".to_vec(),
                qos: Qos::AtLeastOnce,
                retain: true,
                dup: true,
                pid: Some(0xF00D),
            })
        );
    }

    /// A payload past 127 bytes pushes the remaining length into two DPI bytes,
    /// which is the case a fixed one-byte length would get wrong — and get
    /// wrong by *desynchronising the stream*, not by corrupting this packet.
    #[test]
    fn a_publish_long_enough_to_need_two_length_bytes_round_trips() {
        let payload = vec![0xA5u8; 200];
        let p = Publish {
            payload: &payload,
            ..publish("a/b", b"")
        };
        let bytes = p.encode().unwrap();
        // 1 fixed header + 2 DPI + 2 topic length + 3 topic + 200 payload.
        assert_eq!(bytes.len(), 1 + 2 + 2 + 3 + 200);
        // 205 = 0x4D + 1·128, so the DPI is `CD 01` — least significant group
        // first, which is the half of §1.5.5 an encoder gets backwards.
        assert_eq!(&bytes[..3], &[0x30, 0xCD, 0x01]);
        let Packet::Publish(back) = got(&bytes) else {
            panic!("expected a PUBLISH");
        };
        assert_eq!(back.payload, payload);
        assert_eq!(back.topic, "a/b");
    }

    // ------------------------------------------- the small, flagless packets ----

    #[test]
    fn a_pingreq_is_the_two_byte_packet_it_must_be() {
        let bytes = PingReq.encode();
        assert_eq!(bytes, [0xC0, 0x00]);
        // A broker answers with PINGRESP, and the two must not be confused:
        // answering our own keepalive would leave the timer unheld.
        assert_eq!(got(&bytes), Packet::PingReq);
        assert_eq!(got(&[0xD0, 0x00]), Packet::PingResp);
        assert_eq!(Packet::PingReq.kind(), 12);
        assert_eq!(Packet::PingResp.kind(), 13);
    }

    #[test]
    fn a_disconnect_is_the_two_byte_packet_it_must_be() {
        assert_eq!(Disconnect.encode(), [0xE0, 0x00]);
        // A broker never sends DISCONNECT (§3.14 is client-to-server), so we
        // report the type rather than pretend to understand it. Asserting that
        // keeps the reader honest about which directions it actually implements.
        assert_eq!(got(&[0xE0, 0x00]), Packet::Other { kind: 14 });
    }

    #[test]
    fn a_puback_echoes_the_identifier_big_endian_in_two_bytes() {
        let bytes = PubAck(0x1234).encode();
        assert_eq!(bytes, [0x40, 0x02, 0x12, 0x34]);
        assert_eq!(got(&bytes), Packet::PubAck(0x1234));
        assert_eq!(Packet::PubAck(0x1234).kind(), 4);
    }

    // -------------------------------------------------------------- CONNACK ----

    #[test]
    fn a_connack_reports_the_verdict_and_the_session() {
        assert_eq!(
            got(&[0x20, 0x02, 0x00, 0x00]),
            Packet::ConnAck(ConnAck {
                session_present: false,
                code: ConnCode::Accepted,
            })
        );
        // Bit 0 is the only defined flag; the rest of the byte is reserved and
        // deliberately ignored rather than treated as an error.
        assert_eq!(
            got(&[0x20, 0x02, 0x01, 0x00]),
            Packet::ConnAck(ConnAck {
                session_present: true,
                code: ConnCode::Accepted,
            })
        );
    }

    /// Every refusal a broker can send, decoded and explained. The point of the
    /// six named variants is the sentence: a log line that says `connack 5`
    /// leaves the operator guessing whether the fix is in our config or on the
    /// broker.
    #[test]
    fn every_connack_refusal_explains_itself_to_an_operator() {
        let cases = [
            (0u8, ConnCode::Accepted, "connected"),
            (
                1,
                ConnCode::UnacceptableProtocolVersion,
                "broker does not speak MQTT 3.1.1 (protocol level 4)",
            ),
            (
                2,
                ConnCode::IdentifierRejected,
                "broker rejected the client id: change [mqtt] client_id",
            ),
            (
                3,
                ConnCode::ServerUnavailable,
                "broker is not accepting connections",
            ),
            (
                4,
                ConnCode::BadUsernameOrPassword,
                "username or password is wrong",
            ),
            (
                5,
                ConnCode::NotAuthorized,
                "credentials are valid but not allowed to connect",
            ),
        ];
        for (byte, code, explanation) in cases {
            let Packet::ConnAck(ack) = got(&[0x20, 0x02, 0x00, byte]) else {
                panic!("expected a CONNACK for code {byte}");
            };
            assert_eq!(ack.code, code);
            assert_eq!(ack.code.explain(), explanation);
            assert_eq!(ack.code.as_u8(), byte);
            assert!(!explanation.is_empty());
        }
    }

    /// §2.2.1 reserves the whole low nibble of a CONNACK's first byte. Non-zero
    /// means the stream is not where we think it is, and reading two more bytes
    /// as a verdict would be inventing one.
    #[test]
    fn a_connack_with_reserved_flag_bits_is_rejected() {
        let err = decoded(&[0x2F, 0x02, 0x00, 0x00]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_connack_of_the_wrong_length_is_rejected() {
        for bytes in [&[0x20, 0x01, 0x00][..], &[0x20, 0x03, 0x00, 0x00, 0x00][..]] {
            let err = decoded(bytes).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "fixture {bytes:?}");
        }
    }

    #[test]
    fn an_unknown_connack_code_is_an_error_not_a_silent_accept() {
        // 6..=255 are reserved. Mapping one onto the nearest known code would
        // turn a broker we do not understand into a broker that accepted us.
        let err = decoded(&[0x20, 0x02, 0x00, 0x07]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    // ------------------------------------------------- the reader's discipline ----

    /// An unimplemented kind is reported *and consumed*: the body has to come
    /// off the stream or every packet after it is mis-framed, which is the kind
    /// of bug that looks like a flaky broker for hours.
    #[test]
    fn an_unknown_packet_kind_is_reported_and_the_stream_stays_framed() {
        // A SUBACK (9) followed by a PINGRESP (13), on one stream.
        let mut cur = Cursor::new(vec![0x90, 0x03, 0x00, 0x01, 0x01, 0xD0, 0x00]);
        assert_eq!(decode(&mut cur).unwrap(), Packet::Other { kind: 9 });
        assert_eq!(decode(&mut cur).unwrap(), Packet::PingResp);
        // And the stream is now at a clean EOF, not mid-packet.
        assert_eq!(
            decode(&mut cur).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn a_publish_with_reserved_qos_bits_is_rejected() {
        // QoS `0b11` in the flag byte (§1.5.1) is not a service level.
        let err = decoded(&[0x36, 0x04, 0x00, 0x01, b'a', b'x']).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            Qos::try_from(3u8).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(Qos::try_from(0u8).unwrap(), Qos::AtMostOnce);
        assert_eq!(Qos::try_from(1u8).unwrap(), Qos::AtLeastOnce);
        assert_eq!(Qos::try_from(2u8).unwrap(), Qos::ExactlyOnce);
    }

    /// QoS 2 arriving from a peer is a *value*, not an error, even though
    /// [`Publish::encode`] refuses to send one — see §2.2.3's note in the
    /// module docs. Refusing a peer's traffic we can parse is not our call.
    #[test]
    fn a_qos_two_publish_from_a_peer_decodes_as_a_value() {
        // 0x34 = PUBLISH with QoS bits `10`; body is topic `a`, pid 9, `x`.
        let Packet::Publish(back) = got(&[0x34, 0x06, 0x00, 0x01, b'a', 0x00, 0x09, b'x']) else {
            panic!("expected a PUBLISH");
        };
        assert_eq!(back.qos, Qos::ExactlyOnce);
        assert_eq!(back.pid, Some(9));
        assert_eq!(back.payload, b"x");
        assert_eq!(back.topic, "a");
    }

    #[test]
    fn a_puback_with_nonzero_reserved_flags_is_rejected() {
        let err = decoded(&[0x41, 0x02, 0x00, 0x09]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        // And the same identifier with the correct flags is fine.
        assert_eq!(got(&[0x40, 0x02, 0x00, 0x09]), Packet::PubAck(9));
    }

    /// PUBREL is the one acknowledgement whose reserved bits MUST be `0010`
    /// (§2.2.1), so it cannot share the others' zero check.
    #[test]
    fn a_pubrel_requires_its_reserved_bits_to_be_0010() {
        assert_eq!(got(&[0x62, 0x02, 0x00, 0x09]), Packet::PubRel(9));
        assert_eq!(got(&[0x50, 0x02, 0x00, 0x09]), Packet::PubRec(9));
        assert_eq!(got(&[0x70, 0x02, 0x00, 0x09]), Packet::PubComp(9));
        for bad in [0x60u8, 0x61, 0x63, 0x66] {
            let err = decoded(&[bad, 0x02, 0x00, 0x09]).unwrap_err();
            assert_eq!(
                err.kind(),
                io::ErrorKind::InvalidData,
                "first byte {bad:#04x}"
            );
        }
    }

    #[test]
    fn a_truncated_packet_is_an_eof_error_rather_than_a_panic() {
        // Header and length promise 16 body bytes; two arrived.
        let err = decoded(&[0x30, 0x10, 0x00, 0x03]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        // Nothing at all is also an EOF, and the same error kind: the caller
        // reconnects in both cases.
        assert_eq!(
            decoded(&[]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        // A header whose length integer is cut short.
        assert_eq!(
            decoded(&[0x30]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn a_publish_whose_topic_outruns_its_body_is_rejected() {
        let err = decoded(&[0x30, 0x04, 0x00, 0xFF, b'a', b'b']).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_qos_publish_that_claims_only_a_topic_is_rejected() {
        // QoS 1 with a topic and no identifier: the two bytes are not optional.
        let err = decoded(&[0x32, 0x03, 0x00, 0x01, b'a']).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_qos_zero_publish_never_reports_a_packet_identifier() {
        // Its two-byte payload must not be mistaken for an identifier.
        let Packet::Publish(back) = got(&[0x30, 0x05, 0x00, 0x01, b'a', 0x12, 0x34]) else {
            panic!("expected a PUBLISH");
        };
        assert_eq!(back.pid, None);
        assert_eq!(back.payload, vec![0x12, 0x34]);
    }

    #[test]
    fn a_publish_with_an_empty_or_non_utf8_topic_is_rejected() {
        let err = decoded(&[0x30, 0x02, 0x00, 0x00]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let err = decoded(&[0x30, 0x04, 0x00, 0x01, 0xFF, 0xFE]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    /// A single desynchronised byte can read as a length of 256 MB. Refusing it
    /// before allocating is the difference between a reconnect and an OOM kill
    /// of the process that is also holding the radio.
    #[test]
    fn a_broker_claiming_a_huge_packet_is_refused_before_allocating() {
        let err = decoded(&[0x30, 0xFF, 0xFF, 0xFF, 0x7F]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        // Checked at compile time: if someone raises the read guard past the
        // spec's own ceiling, the guard has stopped being a guard.
        const _: () = assert!(MAX_PACKET_LEN < MAX_REMAINING);
    }

    #[test]
    fn a_pingreq_with_a_body_is_rejected() {
        // §3.12: no variable header, no payload. A non-empty body means the
        // framing is already wrong, and trusting it would hide that.
        let err = decoded(&[0xC0, 0x01, 0x00]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn several_packets_come_off_one_stream_in_order() {
        // What the reader has to do in a live loop: CONNECT ack, a QoS 1
        // publish to acknowledge, then the keepalive answer.
        let mut stream = Cursor::new(
            [
                &[0x20, 0x02, 0x00, 0x00][..],
                &[0x32, 0x06, 0x00, 0x01, b'a', 0x00, 0x07, b'!'][..],
                &[0xD0, 0x00][..],
            ]
            .concat(),
        );
        assert_eq!(
            decode(&mut stream).unwrap(),
            Packet::ConnAck(ConnAck {
                session_present: false,
                code: ConnCode::Accepted,
            })
        );
        let Packet::Publish(back) = decode(&mut stream).unwrap() else {
            panic!("expected a PUBLISH");
        };
        assert_eq!(back.pid, Some(7));
        // The answer we owe it, round-tripped through our own encoder.
        assert_eq!(
            decode(&mut Cursor::new(PubAck(back.pid.unwrap()).encode())).unwrap(),
            Packet::PubAck(7)
        );
        assert_eq!(decode(&mut stream).unwrap(), Packet::PingResp);
    }
}
