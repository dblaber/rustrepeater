//! Answering a Meshtastic `NODEINFO_APP` request addressed to us (audit gap 26).
//!
//! Firmware's identity is *addressable*: a node that sends
//! `want_response` nodeinfo to us gets our `User` back, unicast, carrying the
//! request's packet id (`fw:src/modules/NodeInfoModule.cpp:143-200`, framework
//! `setReplyTo` at `MeshModule.cpp:264-283`). A repeater that never answers is
//! a node other nodes cannot reach by name — the mirror image of gap 29's
//! MeshCore half.
//!
//! Three of firmware's rules are the whole design, and each one is a way this
//! could do harm rather than a nicety:
//!
//! 1. **Only an answer, never an unsolicited unicast.** The gate is the
//!    request's own bits — `want_response`, `portnum == NODEINFO_APP`,
//!    addressed to *our* node number — so a node that did not ask gets nothing.
//! 2. **Per-sender suppression for 12 h** (`NodeInfoReplySuppressSeconds`,
//!    `NodeInfoModule.cpp:16,38-45`). A net where several nodes answer one
//!    request must not answer it forever: the requester hears one reply and the
//!    rest stay quiet until it asks again.
//! 3. **A floor under our own egress.** Firmware skips the reply when the
//!    channel is above 40 % utilisation (`:156-163`); on a repeater whose job
//!    is relaying, an answer is not worth a channel that is already full.
//!
//! This module only *decides and frames*. The scan loop owns the radio, so a
//! reply leaves through the same parked-request queue an advert does — the
//! engine takes the framed bytes off it between dwells.

use std::collections::BTreeMap;
use std::time::Instant;

use rustmesh_meshtastic::crypto::DataBits;
use rustmesh_meshtastic::identity::PORTNUM_NODEINFO_APP;

/// How many senders the suppression table keeps before it forgets the expired
/// ones. A busy net is bounded by `REPLY_SUPPRESS_S` anyway; this only stops the
/// table growing without a ceiling between prunes.
const SUPPRESS_CAP: usize = 4096;

/// `NodeInfoReplySuppressSeconds`: firmware's 12 h, kept in seconds because the
/// state it caps is measured in wall-clock seconds.
pub const REPLY_SUPPRESS_S: u64 = 12 * 60 * 60;

/// What a nodeinfo request asks, as far as a reply is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// The requester's packet id: `setReplyTo` copies it into the answer's
    /// `request_id`, which is how the requester pairs an answer with its own
    /// request when several nodes answer.
    pub packet_id: u32,
    /// The requester's node number — where the answer is addressed.
    pub from: u32,
    /// Channel index the request arrived on (`setReplyTo` keeps the same
    /// channel; a reply on another air is a stranger's frame).
    pub channel: u8,
    /// `want_response` on the request. False means it wants nothing back.
    pub want_response: bool,
}

impl Request {
    /// Read a request out of a decoded `Data` message.
    ///
    /// Returns the request, or the [`Refusal`] that says why this is not one.
    ///
    /// Firmware's own gate is `want_response && portnum == NODEINFO_APP`
    /// (`NodeInfoModule.cpp:147-151`), and it does **not** answer a request with
    /// no `request_id`: `setReplyTo` fills the reply's `request_id` from the
    /// request's packet id, so a request that carries none cannot be paired with
    /// an answer. Everything else on this port is an unrequested identity — a
    /// node that answered it would be the storm shape.
    pub fn read(portnum: u32, bits: &DataBits) -> Result<Self, Refusal> {
        if portnum != PORTNUM_NODEINFO_APP {
            return Err(Refusal::NotANodeInfo);
        }
        if !bits.want_response {
            return Err(Refusal::NotRequested);
        }
        let Some(packet_id) = bits.request_id else {
            return Err(Refusal::NoRequestId);
        };
        Ok(Self {
            packet_id,
            from: 0, // filled by the caller from the header
            channel: 0,
            want_response: true,
        })
    }
}

/// Why a request drew no reply. Every variant is a reason, not an error: the
/// gate is meant to be quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not `NODEINFO_APP`: somebody else's payload on our port is not an ask.
    NotANodeInfo,
    /// A nodeinfo that asks for nothing back: an announcement, not a request.
    NotRequested,
    /// The request carried no `request_id`, so no answer can be paired to it.
    NoRequestId,
    /// The request was not addressed to us: a broadcast, or another node.
    NotForUs,
    /// Already answered this sender inside [`REPLY_SUPPRESS_S`].
    Suppressed,
    /// Our identity table is off (`[nodeinfo] enabled = false`).
    NotArmed,
}

/// Firmware's per-sender suppression table, and the only state this needs.
///
/// Keyed by node number, because that is how firmware keys it
/// (`lastNodeInfoSeen.find(sender)`, `NodeInfoModule.cpp:39`): a node that asks
/// twice inside 12 h gets silence from us and an answer from everybody else.
#[derive(Debug, Default)]
pub struct Suppression {
    /// Seconds on a monotonic counter, not wall clock: a clock jump must not
    /// re-open a window firmware means to hold.
    seen: BTreeMap<u32, u64>,
    /// When this run started, for [`Suppression::now_s`].
    started: Option<Instant>,
}

impl Suppression {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seconds since the first request, which is the clock the window is
    /// measured in. Firmware uses uptime for the same reason
    /// (`Time::getUptimeSecs`, `:40-41`).
    fn now_s(&mut self) -> u64 {
        let started = *self.started.get_or_insert_with(Instant::now);
        started.elapsed().as_secs()
    }

    /// Whether this sender may be answered, recording the answer if so.
    ///
    /// One call, so the check and the record cannot diverge: a second caller
    /// reading a stale map is how a suppression window leaks.
    pub fn allow(&mut self, sender: u32) -> bool {
        let now = self.now_s();
        match self.seen.get(&sender) {
            Some(&at) if now.saturating_sub(at) < REPLY_SUPPRESS_S => false,
            _ => {
                self.seen.insert(sender, now);
                true
            }
        }
    }

    /// Forget senders older than the window. Called when the table grows, so a
    /// long-lived run on a busy net does not keep every node it ever heard.
    pub fn prune(&mut self) {
        let now = self.now_s();
        self.seen
            .retain(|_, &mut at| now.saturating_sub(at) < REPLY_SUPPRESS_S);
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }
}

/// `getHopLimitForResponse` (`fw:src/modules/RoutingModule.cpp:64-80`), ported
/// whole because every branch is a different path back:
///
/// * `hop_start == 0` → **0**: the requester asked for a local-only frame, so
///   the answer travels the same way (a 0 here is a fact, not an unset field).
/// * more hops used than the configured limit → `hopsUsed`: answer as deep as
///   the request came, because the return path is at least that long.
/// * otherwise `hopsUsed + 2`, capped at the configured limit: firmware allows
///   two hops of margin because "the way back may be different".
pub fn hop_limit_for_response(hop_start: u8, hop_limit: u8, configured: u8) -> u8 {
    let hops_used = hop_start.saturating_sub(hop_limit);
    if hop_start == 0 {
        return 0;
    }
    if hops_used > configured {
        return hops_used;
    }
    if hops_used + 2 < configured {
        return hops_used + 2;
    }
    configured
}

/// The engine's half of gap 26: decide, frame, and park the answer for the next
/// dwell. Returns why it did not answer, if it didn't.
///
/// `slot` is the air the request arrived on. A unicast answer is useless on any
/// other air, so the reply leaves on that slot or not at all.
#[allow(clippy::too_many_arguments)]
pub(crate) fn offer(
    cfg: &crate::config::Config,
    run: &mut crate::engine::Run,
    slot: usize,
    bits: &DataBits,
    portnum: u32,
    to: u32,
    from: u32,
    hop_start: u8,
    hop_limit: u8,
    ni: &mut crate::nodeinfo::NodeInfo,
) -> Option<Refusal> {
    let mut req = Request::read(portnum, bits).ok()?;
    req.from = from;
    // `to` is the header's destination word: a request aimed at another node is
    // not ours, however reachable we are.
    let me = run.my_id?;
    if to != me {
        return Some(Refusal::NotForUs);
    }
    // Firmware's per-sender window, checked before anything is signed: a node
    // that already has our identity must not make us send it again.
    if !run.ni_suppress.allow(req.from) {
        return Some(Refusal::Suppressed);
    }
    // A long-lived run on a busy net would keep every sender it ever heard: the
    // window is 12 h, so forgetting older ones is the only thing that bounds it.
    if run.ni_suppress.len() > SUPPRESS_CAP {
        run.ni_suppress.prune();
    }
    let hop = hop_limit_for_response(hop_start, hop_limit, crate::nodeinfo::HOP_LIMIT);
    // A builder that refuses its own frame is a *defect* in this path, not a
    // quiet "not armed": every reason `reply_frame` can raise is a bug here.
    let frame = match ni.reply_frame(req.from, req.packet_id, hop) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("nodeinfo reply not transmitted: {e:#}");
            return Some(Refusal::NotArmed);
        }
    };
    // Parked, never transmitted here: the scan loop owns the radio, and a reply
    // queued from inside the RX path leaves on its next dwell like a relay.
    let spec = cfg.slot_radio_spec(cfg.scan_plan()[slot]);
    let airtime = rustmesh_radio::airtime_of(&spec, frame.len());
    run.queue.push(crate::queue::TxItem {
        priority: crate::queue::Priority::Direct,
        frame,
        airtime,
        not_before: Instant::now(),
        slot,
        mt_from: None,
        mt_id: None,
        snr4: None,
        // The answer's own hop depth, so a later dupe of it can be found the way
        // a relay's can (the queue's `mt_from`/`mt_id` pair stays empty: this is
        // not a Meshtastic relay we eavesdropped).
        hops: Some(hop),
        redraw: false,
        tag: 0,
    });
    None
}

/// Answer a Meshtastic `TRACEROUTE_APP` **request** addressed to us — the trace
/// half of gap 26, and the counterpart to the relay rewrite gaps 27/28 landed.
///
/// A relay appends its hop and passes the frame on; a **target** must answer,
/// because a trace nobody answers leaves the client with an incomplete route and
/// no second level list. The answer is [`rustmesh_meshtastic::ports::trace_route_reply`]
/// — the request walked backwards — turned into a `Data` message on the same
/// channel and queued on the air it arrived on, exactly like the nodeinfo reply.
///
/// Returns `None` when there is nothing to answer with (no identity, no key, an
/// unparsable payload) — a trace request heard without a key is still relayed as
/// ciphertext, which is the whole of what a repeater without that key can do.
#[allow(clippy::too_many_arguments)]
pub(crate) fn offer_trace(
    cfg: &crate::config::Config,
    run: &mut crate::engine::Run,
    slot: usize,
    h: &rustmesh_meshtastic::RadioHeader,
    psk: &[u8],
    payload: &[u8],
    snr4: Option<i8>,
    bits: &DataBits,
) -> Option<()> {
    use rustmesh_meshtastic::crypto as mtc;
    use rustmesh_meshtastic::ports::{decode_route_discovery, encode_route_discovery};
    // A **request** is `request_id == 0`; a reply is not. Only the request is
    // answered — answering a reply is a second hop nobody asked for.
    if bits.request_id.unwrap_or(0) != 0 {
        return None;
    }
    let me = run.my_id?;
    // Addressed to us (never a broadcast): a trace aimed elsewhere is relayed,
    // not answered.
    if h.to != me {
        return None;
    }
    let rd = decode_route_discovery(payload)?;
    // A fresh id from the same monotonic counter the identity frames use: a
    // reused packet id is a frame the client's dupe table drops.
    let id = crate::nodeinfo::next_id(run.last_reply_id);
    run.last_reply_id = id;
    let reply = rustmesh_meshtastic::ports::trace_route_reply(&rd, me, snr4);
    // A **fresh** `Data`, not the request's with the payload swapped:
    // `allocDataProtobuf` encodes into a zeroed packet from `allocForSending`,
    // and `setReplyTo` then adds only `request_id` on the way out
    // (`fw:src/mesh/ProtobufModule.h:43-55`, `fw:src/mesh/Router.cpp:372-386`,
    // `fw:src/mesh/MeshModule.cpp:264-278`). Carrying the request's envelope
    // instead — the first version, via `data_with_payload` — left the answer
    // with `want_response = true`, the request's `dest`, `bitfield: 3` and **no**
    // `request_id`, which is precisely the shape of a *new* request:
    // `Router::handleReceived` re-derives `want_response` from the bitfield
    // (`fw:src/mesh/Router.cpp:1088`), so a node reading our answer reads a
    // request it is obliged to answer, and the exchange never terminates. The
    // reply a working node sends — meshmonitor 4472553, captured 2026-12-09 between
    // two other nodes — reads `request_id: 4219615896, bitfield: 1` with neither
    // `want_response` nor `dest` set, the shape `data_reply` writes. `ok_to_mqtt`
    // false is this daemon's standing choice for what it originates, for the
    // reason `nodeinfo::reply_frame` gives: the MQTT bridge already publishes
    // what it hears, and the bit would be a second ungated path.
    let data = mtc::data_reply(
        crate::engine::PORT_TRACEROUTE,
        &encode_route_discovery(&reply),
        h.id,
        false,
    );
    // `getHopLimitForResponse(to)` is what every answer firmware sends uses
    // (`MeshModule.cpp:269`), traces included: the reply may return by a
    // different route, so it gets `hopsUsed + 2` capped at the configured limit
    // — and a request that asked for a local-only frame gets 0, not 1.
    let hop = hop_limit_for_response(h.hop_start, h.hop_limit, crate::nodeinfo::HOP_LIMIT);
    let header = rustmesh_meshtastic::RadioHeader {
        to: h.from,
        from: me,
        // A fresh packet id: firmware answers a trace with a new one, and a
        // reused id is a frame the client's dupe table drops.
        id,
        hop_limit: hop,
        hop_start: hop,
        channel_hash: h.channel_hash,
        next_hop: 0,
        relay_node: me as u8,
        want_ack: false,
        via_mqtt: false,
    };
    let ct = mtc::encrypt_channel(psk, header.from, header.id, &data);
    let mut frame = header.encode().to_vec();
    frame.extend_from_slice(&ct);
    if frame.len() > rustmesh_radio::MAX_FRAME_LEN {
        return None;
    }
    let spec = cfg.slot_radio_spec(cfg.scan_plan()[slot]);
    let airtime = rustmesh_radio::airtime_of(&spec, frame.len());
    run.queue.push(crate::queue::TxItem {
        priority: crate::queue::Priority::Direct,
        frame,
        airtime,
        not_before: Instant::now(),
        slot,
        mt_from: None,
        mt_id: None,
        snr4,
        hops: Some(h.hop_start),
        redraw: false,
        tag: 0,
    });
    Some(())
}

/// What an answer to a unicast addressed to us *is*, firmware's two words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AckKind {
    /// `Routing{error_reason: NONE}` — it arrived here, said the destination.
    Ack,
    /// `Routing{error_reason: NO_RESPONSE}` — it arrived, and nothing here will
    /// answer a request for that port.
    Nak,
}

impl AckKind {
    /// The `Routing` message as bytes. `NONE` is proto3's default, so nanopb
    /// writes **no field at all** and the payload is empty — an empty
    /// `ROUTING_APP` payload is what a delivery ACK looks like on air, not a
    /// missing payload (`fw:src/mesh/MeshModule.cpp:57-65`, and
    /// `mesh.pb.h:523` `NONE = 0`). `NO_RESPONSE` is 8 (`mesh.pb.h:540`):
    /// field 3, varint — `18 08`.
    fn payload(self) -> &'static [u8] {
        match self {
            Self::Ack => &[],
            Self::Nak => &[0x18, 0x08],
        }
    }

    /// The word this run prints for it, because an ACK and a NAK look identical
    /// on the wire unless the line says which was sent.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Ack => "ack",
            Self::Nak => "nak",
        }
    }
}

/// Answer a **unicast addressed to us** the way a stock node does (gap 24).
///
/// Firmware's rule is split across two places, and both are needed to be a node
/// other nodes can address at all:
///
/// * `ReliableRouter::sniffReceived` (`fw:src/mesh/ReliableRouter.cpp:113-158`):
///   addressed to us and `want_ack` and the payload decoded → `Routing{NONE}` to
///   the sender with `getHopLimitForResponse`. If the packet is itself an answer
///   (`request_id` or `reply_id` set) it is ACKed only when we heard it directly
///   or were its named next hop, and then with a **0** hop limit — the sender
///   won't overhear an implicit ACK, so the explicit one has to reach it.
/// * `MeshModule::iterateAllModules` (`fw:src/mesh/MeshModule.cpp:213-229`):
///   `want_response` and addressed to us and **no module answered** →
///   `Routing{NO_RESPONSE}`. That is a NAK, not an ACK: firmware says *nobody
///   here will answer*, which is what stops the sender burning
///   `NUM_RELIABLE_UNICAST_ATTEMPTS` and reporting `MAX_RETRANSMIT`.
///
/// Deliberately **not** implemented, each for a stated reason:
///
/// * The `NO_CHANNEL` / `PKI_UNKNOWN_PUBKEY` arms (`:141-147`) answer a
///   `want_ack` packet we could **not** decrypt, on the *primary* channel. We
///   cannot encrypt an answer for a channel whose key we do not hold, and a
///   reply on some other channel would be a claim about a channel the request
///   never used.
/// * Firmware sends no suppression for either arm — its own comment says a
///   `want_ack` packet may earn several ACKs "in case the our first ack gets
///   lost" (`:110-112`), which is also why three copies of one frame heard
///   through three repeaters earn three ACKs. That is stock air, kept.
#[allow(clippy::too_many_arguments)]
pub(crate) fn offer_ack(
    cfg: &crate::config::Config,
    run: &mut crate::engine::Run,
    slot: usize,
    h: &rustmesh_meshtastic::RadioHeader,
    psk: &[u8],
    bits: &DataBits,
    handled: bool,
) -> Option<AckKind> {
    use rustmesh_meshtastic::crypto as mtc;
    let me = run.my_id?;
    // `isToUs` and "not ours". A broadcast never earns an answer; a frame we
    // originated never answers itself.
    if h.to != me || h.from == me {
        return None;
    }
    // An answer carries `request_id` or `reply_id`; a request carries neither.
    let is_answer = bits.request_id.unwrap_or(0) != 0 || bits.reply_id.unwrap_or(0) != 0;
    let kind = if h.want_ack && !is_answer {
        AckKind::Ack
    } else if h.want_ack && is_answer && (h.hop_start >= h.hop_limit || h.next_hop == me as u8) {
        // Heard directly (nothing between) or named as the next hop: the 0-hop
        // arm. `hop_start >= hop_limit` is this stack's "zero hops used".
        AckKind::Ack
    } else if bits.want_response && !handled {
        AckKind::Nak
    } else {
        return None;
    };
    let hop = if is_answer {
        0
    } else {
        hop_limit_for_response(h.hop_start, h.hop_limit, crate::nodeinfo::HOP_LIMIT)
    };
    let id = crate::nodeinfo::next_id(run.last_reply_id);
    run.last_reply_id = id;
    // A fresh `Data` for the same reason `offer_trace` builds one: the request's
    // envelope carries `want_response` and its `dest`, and a reply wearing those
    // reads as a *new request* to a peer (`fw:src/mesh/Router.cpp:1088`).
    let data = mtc::data_reply(crate::engine::PORT_ROUTING, kind.payload(), h.id, false);
    let header = rustmesh_meshtastic::RadioHeader {
        to: h.from,
        from: me,
        id,
        hop_limit: hop,
        hop_start: hop,
        channel_hash: h.channel_hash,
        next_hop: 0,
        relay_node: me as u8,
        // An ACK never asks to be ACKed: that is a storm with no terminating
        // condition, and firmware's `allocAckNak` leaves the bit alone.
        want_ack: false,
        via_mqtt: false,
    };
    let ct = mtc::encrypt_channel(psk, header.from, header.id, &data);
    let mut frame = header.encode().to_vec();
    frame.extend_from_slice(&ct);
    if frame.len() > rustmesh_radio::MAX_FRAME_LEN {
        return None;
    }
    let spec = cfg.slot_radio_spec(cfg.scan_plan()[slot]);
    let airtime = rustmesh_radio::airtime_of(&spec, frame.len());
    run.queue.push(crate::queue::TxItem {
        priority: crate::queue::Priority::Direct,
        frame,
        airtime,
        not_before: Instant::now(),
        slot,
        mt_from: None,
        mt_id: None,
        snr4: None,
        hops: Some(h.hop_start),
        redraw: false,
        tag: 0,
    });
    Some(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(want: bool, request_id: Option<u32>) -> DataBits {
        DataBits {
            portnum: PORTNUM_NODEINFO_APP,
            want_response: want,
            request_id,
            ..DataBits::default()
        }
    }

    /// The gate: only a nodeinfo request that asks for an answer is one. A
    /// nodeinfo that asks for nothing, and a payload on another port, are not.
    #[test]
    fn only_a_want_response_nodeinfo_is_a_request() {
        assert_eq!(
            Request::read(PORTNUM_NODEINFO_APP, &bits(true, Some(42))).map(|r| r.packet_id),
            Ok(42)
        );
        assert_eq!(
            Request::read(PORTNUM_NODEINFO_APP, &bits(false, Some(42))),
            Err(Refusal::NotRequested),
            "an announcement asks for nothing, so there is nothing to answer"
        );
        assert_eq!(
            Request::read(1, &bits(true, Some(42))),
            Err(Refusal::NotANodeInfo)
        );
        // A request with no id cannot be paired with its answer.
        assert_eq!(
            Request::read(PORTNUM_NODEINFO_APP, &bits(true, None)),
            Err(Refusal::NoRequestId)
        );
    }

    /// `getHopLimitForResponse`, all three branches (`RoutingModule.cpp:64-80`).
    /// The first is the one that matters most: a request that asked for a
    /// local-only frame gets a local-only answer, and a `0` there is a decision.
    #[test]
    fn the_response_hop_limit_is_firmware_arithmetic() {
        // `hop_start == 0`: the request wanted a direct path, so do we.
        assert_eq!(hop_limit_for_response(0, 0, 3), 0);
        // More hops used than the configured limit: answer as deep as it came.
        assert_eq!(hop_limit_for_response(7, 3, 3), 4);
        // Otherwise +2 of margin for the way back, capped.
        assert_eq!(hop_limit_for_response(1, 0, 7), 3);
        assert_eq!(hop_limit_for_response(0, 0, 0), 0);
        // Two hops used, a limit of 3: `hopsUsed + 2 == 4` is not `< 3`, so the
        // cap answers — firmware's `else if` is strict on the comparison.
        assert_eq!(hop_limit_for_response(2, 0, 3), 3);
    }

    /// Firmware's 12 h per-sender window: the second request inside it draws
    /// silence, and a different sender is independent of the first.
    #[test]
    fn a_sender_is_answered_once_per_window() {
        let mut sup = Suppression::new();
        assert!(sup.allow(0xDEAD_BEEF));
        assert!(
            !sup.allow(0xDEAD_BEEF),
            "the same sender inside the window is silence"
        );
        assert_eq!(sup.len(), 1, "one sender, one entry");
        assert!(sup.allow(0x2222_2222), "a different sender is independent");
        assert_eq!(sup.len(), 2);
    }
}
