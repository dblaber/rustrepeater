//! MeshCore unicast requests: the answers a repeater owes a client.
//!
//! A stock MeshCore repeater is *addressable*, not just a forwarder: a client
//! that knows our public key can ask for our clock, our stats and our
//! neighbour list, and a client that has never met us can still ping us
//! anonymously (`mc:src/Mesh.cpp` `onRecvPacket`, and the answer handlers in
//! `mc:examples/simple_repeater/MyMesh.cpp`). This module is the daemon's
//! half of that: it **decides and frames**, and the reply leaves through the
//! same parked TX queue an advert does — the scan loop owns the radio, and a
//! reply queued from inside the RX path goes out on its next dwell, exactly
//! like [`crate::responder`] does for Meshtastic.
//!
//! ## What is answered
//!
//! - **ANON_REQ 0x03, clock + status** — direct-routed only, the one request
//!   a node that does not know us yet can make (`MyMesh.cpp:591`: the three
//!   data sub-types all sit behind `packet->isRouteDirect()`). The reply is
//!   firmware's 9 bytes: the sender's timestamp echoed as a tag, our clock
//!   for sync, one features byte (0 = no bridge, not disabled — the two bits
//!   firmware sets there are a UART/ESP-NOW bridge and the forward-disabled
//!   flag, neither of which exists here). Rate limited with firmware's own
//!   `anon_limiter(4, 180)` (`MyMesh.cpp:869`).
//! - **REQ 0x01, get status** — guests may ask this ("guests can also access
//!   this now", `MyMesh.cpp:213`). The 56-byte `RepeaterStats` reply carries
//!   the values this daemon actually has and zeros for the ones it does not
//!   measure — the mapping is written down at [`status_body`], because a
//!   number a client reads as a measurement should not be a guess.
//! - **REQ 0x03, get telemetry** — the sender's timestamp and an **empty** LPP
//!   buffer: this node measures no sensors and reads no battery, and an entry
//!   it cannot source is an entry it does not send (firmware's repeater would
//!   at least add a battery voltage and an MCU temperature; neither exists on
//!   a CH341 board).
//! - **REQ 0x06, get neighbours v0** — the rows this radio has heard
//!   **directly**, sorted by the `order_by` the request asked for, sliced by
//!   its `count`/`offset`, entries packed into firmware's 130-byte results
//!   buffer (`MyMesh.cpp:342`). Firmware's own list is narrower — it keeps
//!   only zero-hop *repeater* adverts (`MyMesh::onAdvertRecv`) — while ours
//!   is every MeshCore node heard at zero relays at least once whose full key
//!   the table holds: "nodes this antenna has heard itself" is the honest
//!   answer from a store that counts hearings, not advert types, and the
//!   deviation is the deviation.
//!
//! ## What is skipped, and why
//!
//! - **Login, ACL (0x05), owner info (0x07), regions, CLI commands, DM ACKs**
//!   — the admin family. Every one of them is gated on `sender->isAdmin()` in
//!   firmware (the operator's decision: "no admin for now"), and a repeater
//!   that answers an admin query it cannot authenticate is not being careful,
//!   it is being loud.
//! - **Keepalive (0x02)** — deprecated in firmware and answered with silence
//!   there too. **Min/max/avg (0x04)** — a sensor node's time-series query;
//!   this node has no sensors.
//! - **ANON_REQ flood-routed** — the data sub-types are direct-only in
//!   firmware; a flood ANON_REQ that opens is marked do-not-retransmit and
//!   not answered.
//! - **A bare PATH packet's reciprocal return path** (`Mesh.cpp:176-177`) —
//!   that exchange exists so two *clients* can learn each other's paths; a
//!   repeater answering one is a client behaviour, and this daemon never
//!   originates a bare path return (the crate's builder refuses the empty
//!   extra for exactly that reason).
//! - **TRACE to destination** — a stock repeater's `onTraceRecv` is a no-op;
//!   the mid-path SNR reforward already exists (`mc_trace_relay`, gap 28).
//!
//! ## The rules that make it safe
//!
//! 1. **Addressed to us, and only us.** The request's `dest_hash` must equal
//!    our identity's key prefix (`Identity::isHashMatch`); a request aimed at
//!    another node is not ours however reachable we are. A frame whose `src`
//!    is also ours is our own echo coming home — firmware cannot hear itself,
//!    we can, so it is refused before any crypto.
//! 2. **The MAC is the authentication.** A REQ carries only a 1-byte
//!    `src_hash`; the sender resolves to full keys from the neighbour table
//!    (`Store::mc_pubkey_candidates`) and each candidate's ECDH secret is
//!    tried until the truncated HMAC-SHA256 verifies — firmware's own
//!    "max 4 matches supported ATM" (`Mesh.cpp:141`). No candidate means no
//!    answer *and no suppression*: the frame is still relayed if it is
//!    forwardable, because firmware's `found` flag (and its
//!    `markDoNotRetransmit`) is set by a successful decrypt, not by an
//!    answer. ANON_REQ carries the full 32-byte sender key, so its ECDH is
//!    direct.
//! 3. **Opened means not relayed.** A REQ/ANON_REQ addressed to us that
//!    decrypts is marked do-not-retransmit whether or not we end up answering
//!    — replay, rate limit, unknown subtype and duty budget all still suppress
//!    the relay, exactly like firmware's mark after `onPeerDataRecv`.
//! 4. **Replay.** A REQ is answered only when its timestamp is strictly newer
//!    than the last one from that sender (`MyMesh.cpp:678`: `timestamp >
//!    client->last_timestamp`). Firmware persists the watermark in its ACL;
//!    ours is run-local and capped (a restart forgets it — a client replaying
//!    an old request after our restart gets one more answer, which is the
//!    benign direction, and the direction a state file full of per-peer
//!    watermarks would not be).
//! 5. **No credential, no secret on the wire.** The shared secret is an
//!    ECDH exchange over the advertising identity
//!    (`Keys::shared_secret`, graded against firmware's C arithmetic by
//!    `tools/mc-ecdh-oracle`); nothing here writes a key to disk, a log or a
//!    view.
//!
//! ## How the reply leaves
//!
//! Firmware's `chooseReplyRoute`, with the one input we never have — a stored
//! `out_path` (that is an ACL client's, and we keep no ACL):
//!
//! - a **flood REQ** gets a **PATH return** (`createPathReturn`): the request's
//!   path bundled, encrypted, with the response inside it, flooded back with
//!   the request's hash size — the client's `onContactPathRecv` reads the
//!   bundled `PT_RESPONSE` and answers it, and the bundle also teaches the
//!   client the path to use for `sendDirect()` later;
//! - a **direct REQ** gets a flooded **datagram** (`sendFloodReply` with no
//!   scope map — our region-less discipline, gap 11's rule);
//! - a **direct ANON clock** with a supplied reply path goes **direct** along
//!   that path (`0xFF` means "flood instead"), and without one floods like the
//!   REQ case.
//!
//! All of them leave with firmware's fixed `SERVER_RESPONSE_DELAY`
//! (`MyMesh.cpp:37`: 300 ms), through the duty-budgeted queue, on the air the
//! request arrived on — the same egress rule the discover reply follows, and
//! for the same reason: answering across a slot switch would put our answer on
//! an air the requester is not listening to. The reply is marked seen when it
//! is queued, the way `sendFlood` does "in case it is rebroadcast back to us"
//! (`Mesh.cpp:651`) — without that mark a peer's copy of our own flood reply
//! would read as fresh traffic and get stamped and forwarded by us.
//!
//! Survey runs never call `handle_rx`, so nothing here fires during one; a
//! monitor run never arms advertisers, so `run.mc_keys` is `None` and the
//! module self-silences before any crypto.

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use rustmesh_meshcore::unicast::{self, ReplyRoute};
use rustmesh_meshcore::Frame;

use crate::config::Config;
use crate::engine::Run;
use crate::queue::{Priority, TxItem};
use crate::state::unix_now;

/// `SERVER_RESPONSE_DELAY` (`MyMesh.cpp:36-38`): firmware's repeater waits a
/// fixed 300 ms before a server reply, so several repeaters answering one
/// request spread instead of colliding at the same instant.
pub(crate) const SERVER_RESPONSE_DELAY_MS: u64 = 300;

/// `anon_limiter(4, 180)` (`MyMesh.cpp:869`): at most four anonymous answers
/// per three minutes. The discover reply has its own `RateLimiter(4, 120)`
/// (`run.discover`); this is the ANON family's, and it is global — firmware's
/// is one member, not a per-sender table.
pub(crate) const ANON_LIMIT_MAX: u16 = 4;
pub(crate) const ANON_LIMIT_WINDOW_S: u64 = 180;

/// Firmware's "max 4 matches supported ATM" (`Mesh.cpp:141`): how many
/// contacts a 1-byte `src_hash` may resolve to before the scan gives up.
const MAX_SENDER_CANDIDATES: usize = 4;

/// How many sender watermarks [`ReplayGuard`] keeps before it evicts the
/// oldest-inserted. A busy net is bounded by the watermark rule anyway (a
/// sender that stops advancing is never answered again); this only stops the
/// table growing without a ceiling.
const REPLAY_CAP: usize = 1024;

/// What happened to one request — the engine turns it into log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Not addressed to us, not a unicast request type, or no candidate key
    /// opened it: not our frame, and the normal relay path continues. This is
    /// firmware's "recv matches no peers" (`Mesh.cpp:186`) — silence there is
    /// correct, and the frame may still be forwardable.
    NotOurs,
    /// Addressed to us and opened, and a reply was queued. The label names the
    /// request for the log ("REQ get stats").
    Replied(&'static str),
    /// Addressed to us and opened, and no reply was sent, because `why` says.
    /// The frame is not relayed either way (rule 3 above).
    Skipped(&'static str),
}

/// Per-sender strictly-increasing REQ timestamps, firmware's replay gate
/// (`MyMesh.cpp:678`) with a ceiling. Run-local by design: firmware persists
/// the watermark in its ACL client table, and a state file of per-peer
/// timestamps is a state file this daemon does not need to survive a restart —
/// the cost of forgetting is one extra answer to a replayed request, which is
/// the benign direction (module header, rule 4).
#[derive(Debug, Default)]
pub(crate) struct ReplayGuard {
    last: HashMap<[u8; 32], u32>,
    /// Insertion order, for eviction at the cap. A watermark that moves does
    /// not re-order this queue, so eviction is oldest-inserted rather than
    /// oldest-asked — an approximation firmware does not have to make, and a
    /// harmless one: evicted senders start again from zero.
    order: VecDeque<[u8; 32]>,
}

impl ReplayGuard {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The watermark test: answer only when `ts` is **strictly newer** than
    /// the last accepted one from this sender, and record it. Firmware starts
    /// every client's watermark at 0, so a zero timestamp is not answered
    /// there either — this matches that exactly, including the first request
    /// from a sender whose clock reads 0.
    pub(crate) fn accept(&mut self, sender: &[u8; 32], ts: u32) -> bool {
        let stored = self.last.get(sender).copied().unwrap_or(0);
        if ts <= stored {
            return false;
        }
        if self.last.insert(*sender, ts).is_none() {
            // A *new* sender joins the eviction queue; an update to a known
            // one must not (a sender asking every second would otherwise
            // grow `order` without bound — the very thing the cap is for).
            if self.last.len() > REPLAY_CAP {
                while self.last.len() > REPLAY_CAP {
                    if let Some(old) = self.order.pop_front() {
                        self.last.remove(&old);
                    }
                }
            }
            self.order.push_back(*sender);
        }
        true
    }
}

/// One MeshCore unicast request, addressed (or not) to us. Called from both
/// of `handle_mc`'s branches — the direct one and the flood one, after the
/// `[mc_relay]` gate — because a flood REQ and a direct REQ are answered by
/// different machinery but opened by the same one.
///
/// `true`-shaped outcomes ([`Outcome::Replied`] / [`Outcome::Skipped`]) mean
/// the caller must **return**: the frame is ours and decrypted, so it is never
/// relayed, answered or not. [`Outcome::NotOurs`] means the caller continues
/// into its normal path.
pub(crate) fn unicast_request(cfg: &Config, run: &mut Run, slot: usize, f: &Frame<'_>) -> Outcome {
    // The identity is the answer to "are we addressed?": `dest_hash` is
    // matched against our key prefix (`Identity::isHashMatch`), and every
    // secret here is derived from *this* identity's private key — the one the
    // requester learned from our advert. No advertiser, no answers, and the
    // frame takes the relay path it would have taken anyway.
    let Some(our) = run.adv_pubkey else {
        return Outcome::NotOurs;
    };
    match f.payload_type() {
        rustmesh_meshcore::PT_REQ => req_frame(cfg, run, slot, f, our),
        rustmesh_meshcore::PT_ANON_REQ => anon_frame(cfg, run, slot, f, our),
        _ => Outcome::NotOurs,
    }
}

/// A REQ: `dest_hash(1) || src_hash(1) || mac || ciphertext`, the sender a
/// 1-byte hash to resolve (`Mesh.cpp:133-136`).
fn req_frame(cfg: &Config, run: &mut Run, slot: usize, f: &Frame<'_>, our: [u8; 32]) -> Outcome {
    let Some((dest, src)) = f.unicast_hashes() else {
        return Outcome::NotOurs;
    };
    if dest != our[0] {
        return Outcome::NotOurs;
    }
    // Our own echo coming home. The dedup ring would not catch a *modified*
    // copy, and a reply to ourselves is at best a loop and at worst the one
    // frame shape a repeater must never originate.
    if src == our[0] {
        return Outcome::Skipped("own echo");
    }
    let Some(keys) = run.mc_keys.as_ref() else {
        return Outcome::NotOurs;
    };
    let Some(tail) = f.payload.get(2..) else {
        return Outcome::NotOurs;
    };
    // The candidate scan: up to four full keys whose prefix matches `src`,
    // each one's ECDH secret tried until the MAC verifies. The MAC *is* the
    // authentication — a wrong candidate fails here and moves on, and a
    // right one cannot be forged without the key.
    let candidates = run
        .neighbours
        .mc_pubkey_candidates(src, MAX_SENDER_CANDIDATES);
    let mut opened: Option<([u8; 32], [u8; 32], Vec<u8>)> = None;
    for pk in &candidates {
        let Some(secret) = keys.shared_secret(pk) else {
            continue;
        };
        if let Some(plain) = unicast::mac_then_decrypt(&secret, tail) {
            opened = Some((*pk, secret, plain));
            break;
        }
    }
    let Some((sender, secret, plain)) = opened else {
        // "recv matches no peers" — a sender we hold no key for. Not our
        // frame: the relay path continues, which is also firmware's behaviour
        // (its `found` flag stays false, so `markDoNotRetransmit` never runs).
        return Outcome::NotOurs;
    };
    // From here the frame is ours and decrypted: whatever happens next, the
    // caller returns and the frame is not relayed (rule 3).
    let Some(req) = unicast::parse_request(&plain) else {
        return Outcome::Skipped("REQ opened but unreadable");
    };
    if !run.mc_replay.accept(&sender, req.timestamp) {
        return Outcome::Skipped("replay (timestamp not newer than this sender's last)");
    }
    let body: Vec<u8> = match req.req_type {
        unicast::REQ_GET_STATUS => status_body(run, req.timestamp),
        unicast::REQ_GET_TELEMETRY => unicast::telemetry_reply(req.timestamp),
        unicast::REQ_GET_NEIGHBOURS => match neighbours_body(run, req.timestamp, req.body) {
            Some(b) => b,
            None => return Outcome::Skipped("neighbours query version is not 0"),
        },
        // The admin family (0x05, 0x07), the deprecated keepalive (0x02) and
        // the sensor query (0x04): all skipped by design (module header). A
        // *silent* skip is firmware's own answer to them for a non-admin
        // sender.
        _ => return Outcome::Skipped("subtype not answered (admin, sensor or deprecated)"),
    };
    let label = match req.req_type {
        unicast::REQ_GET_STATUS => "REQ get stats",
        unicast::REQ_GET_TELEMETRY => "REQ telemetry",
        _ => "REQ neighbours",
    };
    // A datagram route: `queue_reply` turns a *flood* REQ into the PATH return
    // itself (it needs the request's path), so this is the shape both legs
    // start from.
    queue_reply(
        cfg,
        run,
        slot,
        f,
        &our,
        &sender,
        &secret,
        body,
        ReplyRoute::Flood {
            hash_size: f.path_hash_size,
        },
        label,
    )
}

/// An ANON_REQ: `dest_hash(1) || sender_pubkey(32) || mac || ciphertext` —
/// the one MeshCore payload that carries a full identity in the clear
/// (`Mesh.cpp:199-201`), so the ECDH needs no candidate scan.
fn anon_frame(cfg: &Config, run: &mut Run, slot: usize, f: &Frame<'_>, our: [u8; 32]) -> Outcome {
    let Some(dest) = f.payload.first().copied() else {
        return Outcome::NotOurs;
    };
    if dest != our[0] {
        return Outcome::NotOurs;
    }
    let Some(sender) = f.payload.get(1..33) else {
        return Outcome::NotOurs; // too short to carry the identity field
    };
    let sender: [u8; 32] = sender.try_into().expect("1..33 is 32 bytes");
    if sender == our {
        return Outcome::Skipped("own echo");
    }
    let Some(keys) = run.mc_keys.as_ref() else {
        return Outcome::NotOurs;
    };
    let Some(secret) = keys.shared_secret(&sender) else {
        return Outcome::NotOurs; // not a point on the curve: no real node sends one
    };
    let Some(tail) = f.payload.get(33..) else {
        return Outcome::NotOurs;
    };
    let Some(plain) = unicast::mac_then_decrypt(&secret, tail) else {
        return Outcome::NotOurs;
    };
    // Opened: ours, and never relayed (rule 3 — firmware's mark sits in
    // `Mesh.cpp` right after `onAnonDataRecv`, outside the handler). The three
    // data sub-types are answered only when direct-routed
    // (`MyMesh.cpp:585-591`); a flood ANON_REQ is marked and dropped.
    if f.is_flood() {
        return Outcome::Skipped("ANON_REQ flood-routed (answered only direct)");
    }
    let Some(req) = unicast::parse_request(&plain) else {
        return Outcome::Skipped("ANON_REQ opened but unreadable");
    };
    if req.req_type != unicast::ANON_REQ_BASIC {
        // 0 or >= ' ' is a login password (admin by definition); 0x01/0x02 are
        // the regions and owner queries this daemon does not answer.
        return Outcome::Skipped("ANON subtype not answered (login, regions or owner)");
    }
    if !run.mc_anon.allow(unix_now()) {
        return Outcome::Skipped("anon rate limit (4 per 180 s)");
    }
    // The body is `{reply-path-len}{reply-path}` (`MyMesh.cpp:186-190`); the
    // length byte is what chooses the reply route, and `0xFF` means "flood
    // instead" (`chooseReplyRoute`'s supplied-path leg).
    let Some(&rpl_len) = req.body.first() else {
        return Outcome::Skipped("ANON clock request carried no reply-path byte");
    };
    // The clock field is the on-air u32 (`MyMesh.cpp:193` copies a
    // `uint32_t`); our clock is u64 unix seconds, so it saturates into the
    // field's width rather than wrapping to a stranger's 1970.
    let now32 = unix_now().min(u32::MAX as u64) as u32;
    let body = unicast::clock_reply(req.timestamp, now32, 0);
    let (route, label) = if rpl_len == 0xFF {
        (
            ReplyRoute::Flood {
                hash_size: f.path_hash_size,
            },
            "ANON clock",
        )
    } else {
        // The path rides the body verbatim; the crate's builder re-validates
        // the encoding (`isValidPathLen`: the reserved size-4 is refused, and
        // the path must fit the buffer) and answers `None` if it does not.
        let size = ((rpl_len >> 6) + 1) as usize;
        let count = (rpl_len & 63) as usize;
        match req.body.get(1..1 + count * size) {
            Some(path) => (
                ReplyRoute::Direct {
                    path_len: rpl_len,
                    path,
                },
                "ANON clock (direct, supplied path)",
            ),
            None => return Outcome::Skipped("ANON reply path is shorter than its length byte"),
        }
    };
    queue_reply(
        cfg, run, slot, f, &our, &sender, &secret, body, route, label,
    )
}

/// The `RepeaterStats` reply body (`MyMesh.h:44-62`), mapped onto what this
/// daemon actually measures. The honest zeros are as much a part of the answer
/// as the real numbers: a client reads this struct at fixed offsets, and a
/// field filled with a guess would be read as a measurement.
///
/// Real: the TX queue length, packets heard (`stats.rx` — every frame the PHY
/// reported, both airframes, the same total the overview prints), packets
/// transmitted (the per-slot counters summed), total air time, this run's
/// uptime, flood sends (**approximation**: `stats.mc_fwd` counts every
/// MeshCore frame this run queued — forwards *and* the discover/unicast
/// answers, which firmware counts separately as `n_sent_direct`), receive
/// errors (`stats.crc_err`), and the radio's last RSSI/SNR measurement.
/// Zero: battery (no sensor), noise floor (this daemon measures no floor for
/// the reply to quote — `/api/noise` is a per-slot view, not a radio register),
/// error events, the four dup/route counters and receive air time (no
/// per-route split exists here), and direct sends (answers leave flooded).
///
/// `timestamp` is the *request's* stamp, echoed back as the reply's tag
/// (`MyMesh.cpp:212`: "kind of like a 'tag'") — the one field that pairs an
/// answer with the question it answers.
fn status_body(run: &Run, timestamp: u32) -> Vec<u8> {
    let sent: u64 = run.counts.iter().map(|c| c.tx).sum();
    let air_ms: u64 = run.counts.iter().map(|c| c.tx_ms).sum();
    let stats = unicast::StatusStats {
        curr_tx_queue_len: run.queue.len().min(u16::MAX as usize) as u16,
        n_packets_recv: run.stats.rx.min(u32::MAX as u64) as u32,
        n_packets_sent: sent.min(u32::MAX as u64) as u32,
        total_air_time_secs: (air_ms / 1000).min(u32::MAX as u64) as u32,
        total_up_time_secs: run.started.elapsed().as_secs().min(u32::MAX as u64) as u32,
        n_sent_flood: run.stats.mc_fwd.min(u32::MAX as u64) as u32,
        last_rssi: run.last_rssi.unwrap_or(0) as i16,
        last_snr: run.last_snr4.unwrap_or(0) as i16,
        n_recv_errors: run.stats.crc_err.min(u32::MAX as u64) as u32,
        ..unicast::StatusStats::default()
    };
    unicast::status_reply(timestamp, &stats)
}

/// The GET_NEIGHBOURS v0 body: sort by the request's `order_by`, slice by
/// `offset`/`count`, pack into firmware's 130-byte buffer. `None` is a version
/// the firmware itself would not answer (`MyMesh.cpp:277`: only version 0 has
/// a defined reply).
fn neighbours_body(run: &Run, timestamp: u32, body: &[u8]) -> Option<Vec<u8>> {
    let q = unicast::parse_neighbours_query(body)?;
    if q.version != 0 {
        return None;
    }
    let mut rows = run.neighbours.mc_direct_rows();
    match q.order_by {
        0 => rows.sort_by_key(|r| Reverse(r.last_seen)),
        1 => rows.sort_by_key(|r| r.last_seen),
        2 => rows.sort_by_key(|r| Reverse(r.snr4.unwrap_or(0))),
        3 => rows.sort_by_key(|r| r.snr4.unwrap_or(0)),
        // Firmware sorts only for 0..=3 and keeps its table order for anything
        // else; ours is the store's order (as held), and saying so beats
        // inventing a sort the request did not ask for.
        _ => {}
    }
    let total = rows.len().min(u16::MAX as usize) as u16;
    let entries: Vec<unicast::NeighbourEntry> = rows
        .iter()
        .skip(q.offset as usize)
        .take(q.count as usize)
        .map(|r| unicast::NeighbourEntry {
            pubkey: r.pubkey,
            // `heard_seconds_ago` in firmware's wrapping RTC arithmetic; ours
            // saturates, which differs only when a peer's clock puts `last_seen`
            // in our future — and then "just heard" is the kinder true answer.
            heard_secs_ago: unix_now().saturating_sub(r.last_seen) as u32,
            // The reply's SNR byte has no "unknown", and a row with no readable
            // level answers 0 (0 dB×4) rather than being dropped: firmware's
            // neighbour rows always carry one.
            snr4: r.snr4.unwrap_or(0),
        })
        .collect();
    Some(unicast::neighbours_reply(
        timestamp,
        total,
        q.prefix_len,
        &entries,
    ))
}

/// Frame the reply and park it: duty budget first, then the queue, then the
/// seen mark — in that order, because a reply that cannot pay for its airtime
/// must not occupy a queue slot or a seen-ring entry either.
#[allow(clippy::too_many_arguments)]
fn queue_reply(
    cfg: &Config,
    run: &mut Run,
    slot: usize,
    f: &Frame<'_>,
    our: &[u8; 32],
    peer: &[u8; 32],
    secret: &[u8; 32],
    body: Vec<u8>,
    route: ReplyRoute<'_>,
    label: &'static str,
) -> Outcome {
    // A flood request's answer is bundled into a PATH return (the request's
    // path plus the response, encrypted); every other shape is a plain
    // datagram. `createPathReturn` (`Mesh.cpp:448`), `createDatagram`
    // (`:487`) — both refuse what cannot fit, and a refusal here is a
    // malformed request's problem, not ours to paper over.
    let frame = if f.is_flood() && f.payload_type() == rustmesh_meshcore::PT_REQ {
        match unicast::build_path_return_frame(
            peer[0],
            our[0],
            secret,
            f.path_len_byte(),
            f.path,
            rustmesh_meshcore::PT_RESPONSE,
            &body,
            ReplyRoute::Flood {
                hash_size: f.path_hash_size,
            },
        ) {
            Some(frame) => frame,
            None => return Outcome::Skipped("PATH return refused (path or body too long)"),
        }
    } else {
        match unicast::build_unicast_frame(
            rustmesh_meshcore::PT_RESPONSE,
            peer[0],
            our[0],
            secret,
            &body,
            route,
        ) {
            Some(frame) => frame,
            None => return Outcome::Skipped("reply frame refused (too long or bad path)"),
        }
    };
    // The reply's own dedup key, recorded *before* it leaves so a peer's copy
    // coming home reads as `mc dup` instead of fresh traffic we would stamp
    // and forward (`Mesh.cpp:651`'s markSeen on send, and the same reason
    // `emit_frame` marks originated adverts).
    let seen = Frame::parse(&frame).map(|p| p.dedup_hash());
    let spec = cfg.slot_radio_spec(cfg.scan_plan()[slot]);
    let airtime = rustmesh_radio::airtime_of(&spec, frame.len());
    let now = Instant::now();
    if !run.budgets.try_consume(slot, airtime, now) {
        run.stats.budget_drops += 1;
        return Outcome::Skipped("duty budget");
    }
    let item = TxItem {
        priority: Priority::Direct,
        frame,
        airtime,
        not_before: now + Duration::from_millis(SERVER_RESPONSE_DELAY_MS),
        slot,
        mt_from: None,
        mt_id: None,
        snr4: None,
        hops: None,
        redraw: false,
        tag: 0,
    };
    if !run.queue.push(item) {
        return Outcome::Skipped("tx queue full");
    }
    if let Some(h) = seen {
        run.mc_seen.check_and_record(h, unix_now());
    }
    run.stats.mc_fwd += 1;
    Outcome::Replied(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strictly_newer_timestamp_passes_and_an_older_one_is_a_replay() {
        let mut g = ReplayGuard::new();
        let a = [1u8; 32];
        let b = [2u8; 32];
        // Firmware starts every watermark at 0, so ts=0 is not answered
        // there either — matched exactly.
        assert!(!g.accept(&a, 0));
        assert!(g.accept(&a, 1));
        assert!(!g.accept(&a, 1), "equal is a replay");
        assert!(!g.accept(&a, 0), "older is a replay");
        assert!(g.accept(&a, 2));
        // The watermark is per sender: another node's newer stamp does not
        // move this one's, and the same stamp from another sender is fresh.
        assert!(g.accept(&b, 1));
        assert!(!g.accept(&a, 1));
    }

    #[test]
    fn the_replay_table_is_bounded_and_evicts_oldest_inserted() {
        // Distinct senders for the whole range — `i as u8` would wrap at 256
        // and hand the test duplicate keys it did not ask for.
        let sender = |i: usize| {
            let mut s = [0u8; 32];
            s[..4].copy_from_slice(&(i as u32).to_le_bytes());
            s
        };
        let mut g = ReplayGuard::new();
        for i in 0..(REPLAY_CAP + 10) {
            assert!(g.accept(&sender(i), 1));
        }
        assert_eq!(g.last.len(), REPLAY_CAP);
        assert_eq!(
            g.order.len(),
            REPLAY_CAP,
            "the eviction queue stays in step"
        );
        // The first senders were evicted; a recent one keeps its watermark.
        assert!(
            g.accept(&sender(0), 1),
            "evicted senders start again from zero"
        );
        assert!(
            !g.accept(&sender(REPLAY_CAP + 5), 1),
            "recent watermarks survive"
        );
        // Re-accepting a known sender updates its watermark without growing
        // the eviction queue — the bound has to survive a busy sender.
        assert!(g.accept(&sender(REPLAY_CAP + 6), 2));
        let before = g.order.len();
        assert!(g.accept(&sender(REPLAY_CAP + 6), 3));
        assert_eq!(g.order.len(), before, "an update does not re-queue");
    }
}
