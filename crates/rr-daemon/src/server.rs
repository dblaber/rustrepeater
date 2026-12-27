//! Companion socket: newline-JSON request/response over TCP (localhost).
//!
//! PLAN §4 Phase 2 "yayrf CLI over local socket": the daemon serves
//! `status`/`packets` and queues one-shot `send` requests that the scan
//! loop executes between dwells (the radio is owned by the engine).
//! Line-JSON keeps it debuggable with netcat and trivially testable.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Gap 13's framing as the API serves it: a tagged object per payload type,
/// built by [`From<rustmesh_meshcore::McFraming>`] so the codec stays free of serde
/// and the wire shape is decided in exactly one place.
///
/// Every field is public air — the header `Mesh::onRecvPacket` reads before any
/// secret — which is why this is served rather than held back.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McFramingView {
    /// `ACK`: the CRC it confirms.
    Ack { crc: u32 },
    /// `MULTIPART`: packed nibbles, and the CRC of a sub-typed ACK.
    Multipart {
        remaining: u8,
        inner: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        ack_crc: Option<u32>,
    },
    /// `CONTROL`: its sub-type byte, and whether the high bit asks for release.
    Control { sub: u8, wants_release: bool },
    /// `TRACE`: tag, auth code, path-size code, one hop entry's width, how many
    /// hops the originator listed, how many level bytes the header path holds,
    /// and whether the hop list runs out here (= this trace was aimed at us).
    Trace {
        trace_tag: u32,
        auth_code: u32,
        path_sz: usize,
        entry_bytes: usize,
        targets: usize,
        levels: usize,
        terminates: bool,
    },
    /// `GRP_DATA`: the channel byte, and the sealed length this build cannot open.
    GroupData { channel_hash: u8, sealed_len: usize },
    /// A payload too short for its own type's header.
    TooShort { needs: usize },
}

impl McFramingView {
    /// `None` for a payload type this module frames nothing of — the row's field
    /// is an `Option` for exactly that, rather than an invented variant.
    pub fn of(f: rustmesh_meshcore::McFraming) -> Option<Self> {
        use rustmesh_meshcore::McFraming as F;
        Some(match f {
            F::Ack { crc } => McFramingView::Ack { crc },
            F::Multipart {
                remaining,
                inner,
                ack_crc,
            } => McFramingView::Multipart {
                remaining,
                inner,
                ack_crc,
            },
            F::Control { sub, wants_release } => McFramingView::Control { sub, wants_release },
            F::Trace {
                trace_tag,
                auth_code,
                path_sz,
                entry_bytes,
                targets,
                levels,
                terminates,
            } => McFramingView::Trace {
                trace_tag,
                auth_code,
                path_sz,
                entry_bytes,
                targets,
                levels,
                terminates,
            },
            F::GroupData {
                channel_hash,
                sealed_len,
            } => McFramingView::GroupData {
                channel_hash,
                sealed_len,
            },
            F::TooShort { needs } => McFramingView::TooShort { needs },
            F::NotFramed => return None,
        })
    }
}

pub const LOG_CAP: usize = 200;

/// How many heard frames the snoop ring keeps for a reconnecting reader.
/// Deliberately much larger than [`LOG_CAP`]: the event log is a diagnostic
/// tail, while snoop is the thing an operator watches. The dashboard's own
/// retention setting can keep less (or, live, grow past this), but a fresh
/// page load never sees more than the ring holds.
pub const SNOOP_CAP: usize = 5000;

/// One-minute buckets the metrics view keeps. Twelve hours by default; a
/// restart starts a new history (the engine's counters are since-start, and a
/// bucket of numbers from a previous run would be a lie about this one).
pub const METRIC_CAP: usize = 720;

/// One captured event (RX line, TX line, state change).
///
/// `seq` is a monotonic cursor (1-based, never reused), which is what lets a
/// poller ask for "everything after what I already have" across a ring wrap —
/// the WebUI's `/api/packets?since=` and its live stream both key off it. It is
/// `serde(default)` so a state file written before it existed still loads.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LogEvent {
    #[serde(default)]
    pub seq: u64,
    pub ts: u64,
    pub kind: String,
    pub line: String,
}

/// One queued one-shot TX from the socket.
#[derive(Debug, Clone)]
pub struct TxRequest {
    pub protocol: String,
    pub text: String,
    /// The egress channel the caller asked for, **by name**: the value that
    /// decides the on-air channel hash (Meshtastic) or the group secret
    /// (MeshCore). `None` means "whatever this protocol signs with by default".
    ///
    /// A name and never a hash or a key: the hash is derived (name XOR the PSK
    /// on Meshtastic, MeshCore's own hash of the secret), so accepting a hash
    /// here would let a caller ask for a frame the daemon cannot produce, and a
    /// key does not belong in a request body. `dispatch` checks the name against
    /// `Shared::armed_channels` — the rows the scan loop reported, not the file
    /// on disk — so an unknown or keyless name is refused *there* instead of
    /// falling back to a default the caller never chose.
    pub channel: Option<String>,
}

/// One parked on-demand identity advert. `which` is `meshcore`, `meshtastic`
/// or `both` (the pre-existing spelling), and `local` asks for the
/// **zero-hop** form — firmware's `advert.zerohop`, not the flood advert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvertRequest {
    pub which: String,
    pub local: bool,
}

/// One TX-capable channel row, as the scan loop reports it for the TX form's
/// channel picker. Deliberately **no key and no PSK material**: a name, the
/// on-air hash the name and the armed key produce together (public — it is in
/// every header), and whether a usable key is actually loaded.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ArmedChannel {
    pub protocol: &'static str,
    pub name: String,
    /// The hash a send on this row puts on air, or `None` when no key is armed
    /// to derive it from.
    pub hash: Option<u8>,
    /// Whether the configured key decodes and is the right length: a row whose
    /// key is unusable is listed but refused at send time, because the
    /// alternative is a form that silently sends on another channel.
    pub key_ok: bool,
    /// True for the row a send with no `channel` picks.
    pub is_default: bool,
    /// True when this row is a key that **ships in firmware**, not a row of the
    /// config file: the built-in Meshtastic `LongFast` public egress. Such a row
    /// is never edited, has no `[channel]`/`[[mc_channels]]` entry, and is
    /// listed only while `[relay] default_channel` is on. `false` for every row
    /// the file owns.
    pub builtin: bool,
}

/// What a slot's air has sounded like since the run started: how many frames
/// carried a measured RSSI/SNR, the spread, and a coarse histogram.
///
/// This is the dashboard's chart data, and it is deliberately *passive*: a
/// dedicated noise sweep would need the radio, and the radio belongs to the
/// scan loop (which is why `tx` requests are parked rather than executed here).
/// The numbers are therefore "what arriving frames measured", not "what the
/// channel floor is when nothing is transmitting" — a distinction worth keeping
/// in the type, because the two answer different questions.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct SignalView {
    /// Frames that came with a readable `GetPacketStatus` (AGENTS §1.3-16: that
    /// read does fail on this bridge, and a failed read is not a 0 dBm sample).
    pub samples: u32,
    pub rssi_last: Option<i8>,
    pub rssi_min: Option<i8>,
    pub rssi_max: Option<i8>,
    /// SNR in dB. The chip reports quarter-dB; this is already divided.
    pub snr_last: Option<f32>,
    pub snr_min: Option<f32>,
    pub snr_max: Option<f32>,
    /// RSSI histogram in 4 dB buckets from −124 dBm: `rssi_hist[i]` counts samples in
    /// `[-124 + 4i, -120 + 4i)`, clamped, so `rssi_hist[15]` is "−64 dBm or louder".
    pub rssi_hist: [u32; HIST_BUCKETS],
}

/// RSSI histogram resolution, dB per bucket, and its floor.
pub const HIST_DB: i16 = 4;
pub const HIST_FLOOR_DBM: i16 = -124;
pub const HIST_BUCKETS: usize = 16;

impl SignalView {
    /// Record one frame's measurements. A `None` (failed status read) is
    /// skipped rather than recorded as zero — the same rule as the log lines,
    /// which print `?` for it.
    pub fn note(&mut self, rssi: Option<i8>, snr4: Option<i8>) {
        if let Some(r) = rssi {
            self.samples += 1;
            self.rssi_last = Some(r);
            self.rssi_min = Some(self.rssi_min.map_or(r, |m| m.min(r)));
            self.rssi_max = Some(self.rssi_max.map_or(r, |m| m.max(r)));
            let i = (i16::from(r) - HIST_FLOOR_DBM) / HIST_DB;
            let i = i.clamp(0, HIST_BUCKETS as i16 - 1) as usize;
            self.rssi_hist[i] += 1;
        }
        if let Some(s) = snr4 {
            let db = f32::from(s) / 4.0;
            self.snr_last = Some(db);
            self.snr_min = Some(self.snr_min.map_or(db, |m| m.min(db)));
            self.snr_max = Some(self.snr_max.map_or(db, |m| m.max(db)));
        }
    }
}

/// Slot view for `status` (serde-free snapshot; rendered as JSON). Counters
/// are refreshed by the engine after every RX/TX event and on its 30 s
/// report, so `ctl status` shows what each slot has actually been doing.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SlotRow {
    pub name: String,
    pub protocol: String,
    pub freq_hz: u32,
    pub sf: u8,
    pub bw_khz: u32,
    pub cr: u8,
    pub ldro: String,
    /// The sync word actually written to 0x0740, so `status` states what the slot
    /// can receive. A slot on a foreign sync word reports rx=0 with no error at
    /// all, which is why "heard nothing" is only evidence once the armed sync
    /// word is on the same line as the counter (AGENTS fact 30).
    pub sync_word: u16,
    /// Preamble symbols in use (derived from the airframe/SF when unset).
    pub preamble: u16,
    pub dwell_ms: u64,
    pub rx: u64,
    pub tx: u64,
    pub tx_ms: u64,
    /// Currently dwelling in this slot's RX (multi-slot scan only).
    pub active: bool,
    pub duty_used_ms: u64,
    pub duty_budget_ms: u64,
    /// The Meshtastic rebroadcast role this slot's air plays — its own `role`
    /// when it names one, else `[relay] role`. `None` for a MeshCore slot:
    /// MeshCore has no roles, so printing one there would be a claim the daemon
    /// cannot support. Together with [`SlotRow::role_source`] this is what
    /// `/api/status`, `/api/metrics` and the overview card state as the slot's
    /// part, because two airs on one radio can genuinely play different ones.
    pub role: Option<String>,
    /// Where that role came from: `"slot"` (this slot's `role` key) or `"relay"`
    /// (`[relay] role`). `None` exactly when `role` is.
    pub role_source: Option<String>,
    /// RSSI/SNR of what this slot has heard (chart data; see [`SignalView`]).
    pub signal: SignalView,
    /// The adaptive CAD detection-peak offset this run has learned for the
    /// slot (0 = the base `sf + 13`). `None` when the run does not scan with
    /// CAD (`[relay] scan = "dwell"`, or a single-slot plan): there is no
    /// adaptation to report, and a 0 there would claim a threshold the loop
    /// never programmed. Run-local — never persisted, re-learned from the
    /// base after every restart or plan change.
    pub peak_adj: Option<u8>,
}

/// Stats mirror for `status` (engine's `Stats` counters).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StatsView {
    pub rx: u64,
    pub mc_raw: u64,
    pub mc_dup: u64,
    pub mc_fwd: u64,
    pub dup: u64,
    pub skip: u64,
    /// Relays this run queued and then pulled back out of the queue because
    /// another node put the packet on air first (`role = client`). The term that
    /// makes `relayed` reconcilable with what was heard: `relayed +
    /// relay_cancelled` is every relay decision, while `dup` on its own explains
    /// none of the gap between hearing a packet and transmitting it.
    pub relay_cancelled: u64,
    pub relayed: u64,
    pub tx_err: u64,
    /// Total LoRa PHY failures (CRC or header), retained under the historical
    /// `crc_err` name for API compatibility.
    pub crc_err: u64,
    /// Of those PHY failures, the header-only cases (`HEADER_ERROR` without
    /// `CRC_ERROR`). `crc_err - hdr_err` is the CRC-only/combined population.
    pub hdr_err: u64,
    pub budget_drops: u64,
    pub slot_switches: u64,
    pub neighbours: u64,
    /// `[retry]`: relay retry attempts queued after a send. Every retry is a
    /// transmit **attempt** waiting for a copy further along to prove the
    /// first one was heard — never a delivery, and never counted as one.
    pub retry_queued: u64,
    /// `[retry]`: retry sends that reached the air (attempts after the
    /// first).
    pub retry_sent: u64,
    /// `[retry]`: queued retry copies pulled out of the queue because a copy
    /// further along (or a named relay's) was heard.
    pub retry_cancelled: u64,
    /// `[retry]`: tracked frames the stop rule ended — an echo or a named
    /// relay's copy heard. `retry_cancelled` counts the subset that also
    /// pulled a queued copy; the rest stopped before one was queued, or the
    /// attempts ran out unheard (`exhausted` is inside the tracker).
    pub retry_stopped: u64,
    /// `[retry] overhear`: directed packets heard that we could stand in
    /// for.
    pub overhear_candidates: u64,
    /// Of those, with no way known — a valid, counted outcome: a stand-in
    /// is routed by a hash further down the path, a proven link or a learned
    /// route, and the daemon does not invent one.
    pub overhear_no_route: u64,
    /// Stand-in sends queued.
    pub overhear_queued: u64,
    /// Stand-in sends that reached the air (attempts, never deliveries).
    pub overhear_sent: u64,
    /// Cancelled before sending: a copy further along was heard.
    pub overhear_cancelled: u64,
    /// Sent, and then a copy further along was heard: the packet may not
    /// have needed us.
    pub overhear_late: u64,
    /// Multi-radio fabric only: frames offered to the bridge, and shifts from
    /// another radio that this radio transmitted (or dropped for duty budget).
    pub bridge_offer: u64,
    pub bridge_tx: u64,
    pub bridge_drop: u64,
}

/// Which rows a `nodes` read kept, in the reader's words.
///
/// Named per rule because the three answers are different questions (see
/// [`crate::neighbours::Direct`]) and a page that has to guess which one it got
/// will eventually label a relayed node "direct".
fn direct_rule(d: &crate::neighbours::Direct) -> &'static str {
    match d {
        crate::neighbours::Direct::All => "every node this run has heard",
        crate::neighbours::Direct::LastFrameZeroRelays => {
            "the last packet from each node was heard directly, with no relay"
        }
        crate::neighbours::Direct::EverHeard => {
            "each node has been heard with no relay at least once this run"
        }
    }
}

/// Which airframe's rows a `nodes` read kept, in the reader's words — the
/// companion of [`direct_rule`] on the protocol axis.
fn airframe_rule(a: Option<crate::neighbours::Airframe>) -> &'static str {
    match a.unwrap_or_default() {
        // The operator reads this. The wire value is "airframe"; the answer is
        // written in the reader's words, so the unfiltered row says "both
        // protocols".
        crate::neighbours::Airframe::All => "both protocols",
        crate::neighbours::Airframe::Meshtastic => "Meshtastic nodes only",
        crate::neighbours::Airframe::MeshCore => "MeshCore nodes only",
    }
}

/// The protocol's own name, for a sentence that has to say which one a narrowed
/// read looked at. `Airframe::as_str` is the wire spelling; this is the prose one.
fn airframe_word(a: crate::neighbours::Airframe) -> &'static str {
    match a {
        crate::neighbours::Airframe::Meshtastic => "Meshtastic",
        crate::neighbours::Airframe::MeshCore => "MeshCore",
        crate::neighbours::Airframe::All => "either",
    }
}

/// A snoop row that still exists, in the shape a neighbour row links to it.
///
/// Deliberately tiny: it says which frame this is and whether it was readable,
/// which is all a link needs. The bytes come from `GET /api/snoop/packet/{seq}`,
/// so a neighbour row can never carry more than a pointer out of the table.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PacketRef {
    pub seq: u64,
    pub ts: u64,
    /// `"meshtastic"` or `"meshcore"`, spelled as the snoop row spells it.
    pub protocol: String,
    pub kind: String,
    pub slot: String,
    /// Whether an armed channel opened this frame — the viewer answers 409 for a
    /// row that did not, so the page can grey the link out instead of offering a
    /// dialog that will refuse.
    pub decoded: bool,
}

///
/// This is deliberately *not* [`LogEvent`]: a log line is stamped prose, while
/// this is the structured thing a UI can sort and filter. It carries what the
/// header made public — addressing, the channel hash, RSSI/SNR — plus decoded
/// content **only when an armed channel opened the frame**: `text` only for a
/// payload that really is text, and `preview` as a one-line, non-binary rendering
/// (coordinates, a node name, or an explicit "not decoded"). A frame that no
/// channel can open is still an entry (`decoded: false`, no `text`/`preview`),
/// because "heard but not decryptable here" is a different fact from "heard
/// nothing".
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SnoopEntry {
    /// Monotonic snoop cursor, 1-based. Independent of [`LogEvent::seq`].
    pub seq: u64,
    pub ts: u64,
    pub protocol: String,
    pub slot: String,
    /// The semantic bucket the frame belongs to. Meshtastic: the port's own
    /// [`rustmesh_meshtastic::ports::kind`] (`text`, `position`, `nodeinfo`,
    /// `routing`, `telemetry`, `traceroute`, `waypoint`, `admin`, `packet`),
    /// not "any decoded packet is text". MeshCore: `text`, `advert`, or
    /// `frame`. A frame that decrypted is still labelled by what it carried,
    /// so the UI does not have to infer it from `text.is_some`.
    pub kind: String,
    pub decoded: bool,
    /// A repeat hearing of something already seen (the engine's dedup gate).
    pub dup: bool,
    /// The frame is encrypted and no armed channel's key covered its hash, but
    /// firmware's **published default key** was tried against it too (only
    /// meaningful next to `decoded: false`). Says "not the default key either",
    /// which is the one thing an operator can act on from a snoop row.
    pub tried_default: bool,
    pub len: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_hash: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// A MeshCore unicast (`REQ`/`RESPONSE`/`TXT_MSG`/`PATH`) names its
    /// destination and its sender with one byte each, in the clear, at
    /// `payload[0]`/`payload[1]` (`Mesh::onRecvPacket`,
    /// `mc:src/Mesh.cpp:133-136`). They are **hashes, not node ids**: a peer's
    /// hash is the leading byte(s) of its public key, so the most a passive
    /// listener can honestly say is that two frames carry the same one. Held
    /// per-frame, never promoted to a node row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mc_dest_hash: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mc_src_hash: Option<u8>,
    /// Gap 13's framing for the five MeshCore types past their type byte: the
    /// cleartext header `Mesh::onRecvPacket` reads before any secret is touched
    /// ([`rustmesh_meshcore::McFraming`]). Absent on every other row, and absent for a
    /// type this daemon does not frame — the count is small and explicit rather
    /// than a guessed shape.
    ///
    /// Every field in it is public air. Nothing here opens a ciphertext, which
    /// is why it is served rather than held back like [`SnoopEntry::raw`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mc_framing: Option<McFramingView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portnum: Option<u32>,
    /// Firmware's exact packet/frame type label: a Meshtastic `PortNum` enum
    /// name (`TEXT_MESSAGE_APP`, `POSITION_APP`, `TELEMETRY_APP`, …) or a
    /// MeshCore `Frame::type_name()` (`GRP_TXT`, `ADVERT`, …). Absent when the
    /// frame could not be decoded far enough to know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packet: Option<String>,
    /// A one-line human-readable preview of what the frame carried: text for a
    /// text port, coordinates for a position, a name for a nodeinfo, and an
    /// explicit "payload not decoded by this daemon" for anything this build
    /// does not parse. Never binary or lossy payload bytes. `text` stays the
    /// real plaintext and only for text ports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// MeshCore advert's claimed name, or a Meshtastic `NODEINFO_APP` long name.
    /// A claim in both cases — the signature is not verified here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// MeshCore flood path as hex, and its hop count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hops: Option<u8>,
    /// The header's `hop_start`, when the frame carried one. `hops` alone says
    /// how far it may still travel; with this the reader can say how far it has
    /// come (`hops` counts down, this does not).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hop_start: Option<u8>,
    /// The bytes exactly as heard. For a Meshtastic frame with a header, the
    /// bytes after the 16-byte radio header; for a MeshCore frame, the complete
    /// frame — header, transport code, path and payload. **Never served** — it
    /// is on the ring so the MQTT publishers can put the frame on the bus: the
    /// Meshtastic session as `ServiceEnvelope.packet.encrypted`, the CoreScope
    /// session as hex. What the API carries is what we could read, not a blob
    /// nobody asked for.
    #[serde(skip_serializing)]
    pub raw: Option<Vec<u8>>,
    /// The bytes a channel key opened the frame to, when one did (the AES-CTR
    /// plaintext, before it is shown as lossy text). **Never served** for the
    /// same reason as [`SnoopEntry::raw`]: it exists for the bus's `decoded`
    /// variant, which an operator only gets by turning `encryption` off.
    #[serde(skip_serializing)]
    pub decoded_payload: Option<Vec<u8>>,
    /// The whole opened **`Data` message** (`mesh.proto:2325`), for a Meshtastic
    /// frame. Deliberately *not* the same bytes as
    /// [`SnoopEntry::decoded_payload`]: that one is the port's own payload — the
    /// text of a text message — because firmware's `ServiceEnvelope` uplinks
    /// *that*, and the bus has to match it byte for byte. The packet viewer reads
    /// `portnum`, `want_ack` and `source` out of the message around it, so it
    /// needs these bytes: feeding it the payload instead made every live row
    /// report "opened, but not a parseable `Data`". **Never served**, same rule
    /// as [`SnoopEntry::raw`].
    #[serde(skip_serializing)]
    pub decoded_data: Option<Vec<u8>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snr: Option<f32>,
}

impl SnoopEntry {
    pub fn new(protocol: &str, slot: &str, len: usize) -> Self {
        Self {
            ts: unix_now(),
            protocol: protocol.to_string(),
            slot: slot.to_string(),
            len,
            ..Self::default()
        }
    }

    /// RSSI/SNR as the chip measured them; `None` stays `None` (a failed status
    /// read is not a 0 dBm sample — AGENTS §1.3-16).
    pub fn signal(mut self, rssi: Option<i8>, snr4: Option<i8>) -> Self {
        self.rssi = rssi;
        self.snr = snr4.map(|s| f32::from(s) / 4.0);
        self
    }
}

/// One packet, with the bytes the list view deliberately leaves out.
///
/// `GET /api/snoop` answers what the daemon could *read*, because a list of a
/// thousand frames is not where a payload belongs. This is the answer to "open
/// that one": the operator already heard the frame, so showing it back is not a
/// leak — and `raw`/`plain` are still mutually honest: a frame no key opened has
/// no `plain`, and a viewer that invented one would be claiming a decrypt.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SnoopDetail {
    /// Every field of the list row, at the same level, so a viewer can render a
    /// header from the row it already has.
    #[serde(flatten)]
    pub entry: SnoopEntry,
    /// The frame as it was heard — for a Meshtastic frame with a header, the
    /// ciphertext after the 16-byte radio header (what a `ServiceEnvelope`
    /// carries on the MQTT bus).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_hex: Option<String>,
    /// The bytes a channel key opened the frame to, when one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plain_hex: Option<String>,
    /// The same bytes, unhexed, for the packet viewer: it interprets `Data`,
    /// and re-parsing a hex string it was given would be a decoder in the wrong
    /// layer. `serde(skip)` — the hex form is what the API carries.
    #[serde(skip)]
    pub plain: Option<Vec<u8>>,
}

impl SnoopDetail {
    /// Build the detail from a ring row. One constructor on purpose: the two
    /// skipped byte fields have close names and different meanings, and a route
    /// that picked the wrong one would show a viewer the wrong bytes while every
    /// test that builds its own row stayed green.
    ///
    /// `plain` is the **whole opened message** when the engine kept one — a
    /// Meshtastic `Data`, which is what [`crate::viewer`] reads `portnum` out of.
    /// For a MeshCore frame, whose plaintext *is* the message (a group text has
    /// no protobuf around it), and for a row that carries only a port payload, it
    /// falls back to that.
    pub(crate) fn of(e: &SnoopEntry) -> Self {
        let plain = e.decoded_data.clone().or_else(|| e.decoded_payload.clone());
        Self {
            entry: e.clone(),
            raw_hex: e.raw.as_deref().map(crate::hex::encode),
            plain_hex: plain.as_deref().map(crate::hex::encode),
            plain,
        }
    }
}

/// What one slot contributed to a minute.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SlotMinute {
    pub name: String,
    pub rx: u64,
    pub tx: u64,
    /// Median `GetRssiInst` floor in that minute. `None` means the condition ring
    /// does not reach back that far, or no read was plausible — **not** that the
    /// floor was 0 dBm. See the `condition` caveats on `/api/metrics`.
    pub noise_dbm: Option<i16>,
    /// Median gap between frames this slot heard in that minute.
    pub median_gap_ms: Option<u64>,
    /// Fraction of that minute the air was busy, on the same basis as
    /// [`UsageRow::busy_pct`] (a lower bound under a dwell scan).
    pub busy_pct: Option<f64>,
    /// Meshtastic-style window occupancy for the minute (received airtime plus
    /// our own TX airtime / the minute), under either scan basis. `null` when
    /// that minute was not measured.
    pub channel_util_pct: Option<f64>,
    /// Whether `channel_util_pct` is marked as a floor: measured CAD minutes,
    /// including a zero-probe fallback, and dwell minutes with more than the
    /// one-bucket edge tolerance unaccounted for. `null` when utilization is
    /// unmeasured; `false` is not a claim of complete coverage.
    pub channel_util_lower_bound: Option<bool>,
    /// This radio's own TX airtime / the minute, as a percentage.
    pub tx_util_pct: Option<f64>,
    /// Minute sums of the slot's CAD false-alarm counters — the same three
    /// `/api/noise` reports over a window, bucketed per minute. **Deltas of
    /// counters** (the minute's share of a lifetime total), never gauges like
    /// `neighbours` and never distributions like the three above. `null` when
    /// the minute holds no CAD observation — a dwell run never notes one — or
    /// the ring does not reach back that far: the same "the daemon does not
    /// know" statement `noise_dbm` makes, on the same terms.
    pub cad_false_hits: Option<u64>,
    pub cad_false_pre: Option<u64>,
    pub cad_late: Option<u64>,
}

/// One aggregated minute. Everything except `decoded` and `neighbours` is a
/// **delta** of a since-start counter, so the series and `ctl status` can never
/// disagree about a total — there is one counter, and the bucket records what
/// moved since the last sample. Quiet minutes are zeros, which are meaningful.
///
/// The three RX fields are one identity, and a stacked chart depends on it:
/// `frames == mt + mc + crc`. The slot counters count *every* hearing the PHY
/// reported, so the frames that never parsed are the third term, not part of
/// either airframe's share.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct MetricBucket {
    /// Unix minutes (`unix seconds / 60`).
    pub minute: u64,
    /// Frames heard in the minute, including repeats and LoRa PHY failures
    /// (CRC or header). Every hearing the PHY reported, per slot.
    pub frames: u64,
    /// The Meshtastic share of `frames` that parsed (`rx − mc_raw`, the same
    /// split the status view prints). Not the total RX: `rx` counts every frame
    /// the PHY delivered, MeshCore included, so stacking `mt` on `mc` would
    /// count a MeshCore frame twice.
    pub mt: u64,
    /// The MeshCore share of `frames`, counted where a MeshCore frame parsed.
    pub mc: u64,
    /// Frames any armed channel opened. Counted where the decrypt happened
    /// ([`Shared::push_snoop`]) because no engine counter tracks it.
    pub decoded: u64,
    /// Frames this radio transmitted.
    pub tx: u64,
    pub relayed: u64,
    pub dup: u64,
    pub drop: u64,
    pub errors: u64,
    /// Total LoRa PHY failures (CRC or header): counted by the PHY, never decoded.
    /// The historical field name is retained; `hdr` below is the header-only subset.
    pub crc: u64,
    /// Header-only LoRa failures (`HEADER_ERROR` without `CRC_ERROR`).
    pub hdr: u64,
    /// Transmit duty charged during the minute.
    pub duty_ms: u64,
    /// Gauge: neighbours known at the end of the minute.
    pub neighbours: u64,
    /// Per-slot RX/TX, in plan order (so a chart can stack them consistently).
    pub slots: Vec<SlotMinute>,
}

/// A cumulative snapshot, one per sample, so the next sample can subtract it.
/// `slots` is per-slot `(rx, tx)` in plan order.
#[derive(Debug, Clone, Default)]
struct Counters {
    rx: u64,
    mc_raw: u64,
    crc_err: u64,
    hdr_err: u64,
    relayed: u64,
    dup: u64,
    drop: u64,
    errors: u64,
    duty_ms: u64,
    slots: Vec<(u64, u64)>,
}

impl Counters {
    fn tx_total(&self) -> u64 {
        self.slots.iter().map(|(_, tx)| tx).sum()
    }

    fn rx_total(&self) -> u64 {
        self.slots.iter().map(|(rx, _)| rx).sum()
    }

    /// `rx` is every frame the PHY delivered, MeshCore included, so the
    /// Meshtastic share is the difference — the same split the status view and
    /// the dashboard use. Derived here rather than stored so the two can never
    /// disagree by a sample.
    fn mt_only(&self) -> u64 {
        self.rx.saturating_sub(self.mc_raw)
    }
}

/// The metrics ring, its last cumulative sample, and the one-minute bucket
/// currently being filled.
#[derive(Debug, Default)]
struct MetricsState {
    buckets: VecDeque<MetricBucket>,
    prev: Option<Counters>,
}

impl MetricsState {
    /// The bucket for `now`'s minute, creating it (and evicting the oldest)
    /// when the minute moves on.
    fn bucket(&mut self, now: u64) -> &mut MetricBucket {
        let minute = now / 60;
        if self.buckets.back().is_none_or(|b| b.minute != minute) {
            self.buckets.push_back(MetricBucket {
                minute,
                ..MetricBucket::default()
            });
            while self.buckets.len() > METRIC_CAP {
                self.buckets.pop_front();
            }
        }
        self.buckets
            .back_mut()
            .expect("a bucket exists after the push")
    }

    /// One decrypted frame landed in the current minute.
    fn note_decoded(&mut self, now: u64) {
        self.bucket(now).decoded += 1;
    }

    /// Fold the engine's since-start counters into the current minute.
    ///
    /// Called from [`Shared::set_stats`], i.e. after every engine event and on
    /// each 30 s report, so a minute is filled by whoever observed it. The
    /// subtraction handles both cases that matter: a sample that lands twice in
    /// one minute adds nothing (counters unchanged), and a gap of several quiet
    /// minutes lands all its movement in the minute it was finally seen.
    fn sample(&mut self, now: u64, stats: &StatsView, slots: &[SlotRow], duty_ms: u64) {
        let cur = Counters {
            rx: stats.rx,
            mc_raw: stats.mc_raw,
            crc_err: stats.crc_err,
            hdr_err: stats.hdr_err,
            relayed: stats.relayed,
            dup: stats.dup.saturating_add(stats.mc_dup),
            drop: stats.budget_drops.saturating_add(stats.bridge_drop),
            errors: stats.tx_err,
            duty_ms,
            slots: slots.iter().map(|s| (s.rx, s.tx)).collect(),
        };
        let neighbours = stats.neighbours;
        if let Some(prev) = self.prev.take() {
            let b = self.bucket(now);
            // Every frame the PHY delivered, CRC/header failures included: the
            // slot counters are what the scan loop increments per hearing.
            b.frames += cur.rx_total().saturating_sub(prev.rx_total());
            b.mt += cur.mt_only().saturating_sub(prev.mt_only());
            b.mc += cur.mc_raw.saturating_sub(prev.mc_raw);
            b.crc += cur.crc_err.saturating_sub(prev.crc_err);
            b.hdr += cur.hdr_err.saturating_sub(prev.hdr_err);
            b.tx += cur.tx_total().saturating_sub(prev.tx_total());
            b.relayed += cur.relayed.saturating_sub(prev.relayed);
            b.dup += cur.dup.saturating_sub(prev.dup);
            b.drop += cur.drop.saturating_sub(prev.drop);
            b.errors += cur.errors.saturating_sub(prev.errors);
            b.duty_ms += cur.duty_ms.saturating_sub(prev.duty_ms);
            for (i, (rx, tx)) in cur.slots.iter().enumerate() {
                let (prx, ptx) = prev.slots.get(i).copied().unwrap_or((0, 0));
                let name = slots.get(i).map(|s| s.name.clone()).unwrap_or_default();
                let d_rx = rx.saturating_sub(prx);
                let d_tx = tx.saturating_sub(ptx);
                if d_rx == 0 && d_tx == 0 {
                    continue;
                }
                match b.slots.iter_mut().find(|s| s.name == name) {
                    Some(s) => {
                        s.rx += d_rx;
                        s.tx += d_tx;
                    }
                    None => b.slots.push(SlotMinute {
                        name,
                        rx: d_rx,
                        tx: d_tx,
                        ..SlotMinute::default()
                    }),
                }
            }
        }
        // A gauge is never a delta: it is the value at the end of the minute.
        self.bucket(now).neighbours = neighbours;
        self.prev = Some(cur);
    }

    /// Build a continuous minute series ending at `now`; a quiet minute is a
    /// zero bucket, not a gap, so the chart has an x-axis. `shapes` is the
    /// current plan order, so every row lists the same slots in the same order
    /// and a stacked chart cannot shuffle between points.
    fn series(&self, now: u64, minutes: usize, shapes: &[String]) -> Vec<MetricBucket> {
        let last = now / 60;
        let want = minutes.max(1) as u64;
        let start = last.saturating_sub(want - 1);
        (start..=last)
            .map(|m| {
                let mut b = self
                    .buckets
                    .iter()
                    .find(|x| x.minute == m)
                    .cloned()
                    .unwrap_or(MetricBucket {
                        minute: m,
                        ..MetricBucket::default()
                    });
                b.slots =
                    shapes
                        .iter()
                        .map(|name| {
                            b.slots.iter().find(|s| &s.name == name).cloned().unwrap_or(
                                SlotMinute {
                                    name: name.clone(),
                                    rx: 0,
                                    tx: 0,
                                    ..SlotMinute::default()
                                },
                            )
                        })
                        .collect();
                b
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Channel condition: the floor, the cadence and the usage of each scanned air.
// ---------------------------------------------------------------------------
//
// The operator's question was *"the background noise floor that the radio sees,
// not the rssi/snr of a packet — how much noise our radio makes"*, plus the gap
// between received packets and how busy the air is. None of those is
// [`SignalView`], which is per-*frame* signal level and answers a different
// question; both live side by side and the page labels them apart.
//
// Three numbers, measured three ways, so each block carries its own `source` or
// `basis` and its own caveats:
//
//   * **floor** — `GetRssiInst` while the slot sits in RX with nothing pending.
//     The only read on this chip that answers "how loud is the idle air", on an
//     opcode this clone has not been proven to implement. A rejected read is
//     *no sample*, and the row says so rather than showing 0 dBm.
//   * **cadence** — the gap between frames this slot heard. Real, but in a
//     time-sliced dwell scan partly an artefact of our own cycle, which is why
//     the row states what share of the window it was actually listening.
//   * **usage** — Σ heard-frame airtime over the time we were watching, or the
//     CAD busy fraction. A dwell scan cannot see the whole air, so the first is
//     a **lower bound** and says so.
//
// Everything is windowed, not since-start: "how busy is this air" over the whole
// uptime of a daemon is an answer to a question nobody asks.

/// Per-second rows kept per slot. Also the widest window `/api/noise` will
/// answer, so a windowed question never asks for more than the ring holds:
/// [`COND_MAX_WINDOW_S`] seconds at one row per second. ~40 bytes a row, so a
/// two-slot plan holds ~72 KB — the price of being able to say "the last five
/// minutes" instead of "since the daemon started".
pub const COND_SEC_CAP: usize = 900;
/// Floor readings kept per slot. The scan loop reads `GetRssiInst` at most once
/// per second per armed slot ([`crate::engine::NOISE_PROBE`]), so this is ~17
/// minutes of samples — comfortably past [`COND_MAX_WINDOW_S`], so a full-window
/// question is a full-window answer.
pub const NOISE_SAMPLE_CAP: usize = 1024;
/// Inter-frame gaps kept per slot. Sized to cover [`COND_MAX_WINDOW_S`] at ~1
/// frame/s; a busier air fills the ring first, and then the row says its gaps
/// reach back less than the window asked for instead of quietly averaging fewer
/// frames than the chart implies.
pub const GAP_SAMPLE_CAP: usize = 1024;
/// The window `/api/noise` answers when the caller does not name one. Five
/// minutes: long enough to have a distribution, short enough that "now" means
/// something.
pub const COND_WINDOW_S: u32 = 300;
/// The widest window the rings can back ([`COND_SEC_CAP`] seconds). A request
/// above this is answered at this width with `window_s` stating what was used.
pub const COND_MAX_WINDOW_S: u32 = 900;
/// How much of a window a dwell row may fail to account for and still be called
/// fully measured.
///
/// The condition store is bucketed per daemon second and a loop tick longer than
/// the engine's `WATCH_TICK_MAX` is dropped rather
/// than truncated, so a radio that sat on one air for the whole window still
/// reports a few hundred ms of tail at its edges. Marking that a floor would put
/// the marker on every figure in the product and make it mean nothing. One
/// bucket is the smallest gap the store can distinguish from an unwatched second.
pub const USAGE_EDGE_SLACK_MS: u64 = 1_000;
/// Bucket edges for the gap histogram, in ms, and the label the page prints.
/// The last bucket is open-ended. Chosen around the ~8.5 s median frame gap
/// measured on this air, so the interesting part of the distribution is not
/// squashed into one column.
pub const GAP_BUCKETS: [(&str, u64); 7] = [
    ("<1 s", 1_000),
    ("1-2 s", 2_000),
    ("2-5 s", 5_000),
    ("5-10 s", 10_000),
    ("10-30 s", 30_000),
    ("30-60 s", 60_000),
    (">1 min", u64::MAX),
];

/// The two receive mechanisms the scan loop can be running, as `/api/noise`
/// reports them. A run that names `scan = "cad"` but has one slot is a dwell run
/// (`cad_mode` needs a multi-slot plan), so the engine publishes what it is doing,
/// not what the file asked for.
pub const SCAN_MODE_DWELL: &str = "dwell";
pub const SCAN_MODE_CAD: &str = "cad";

/// A measurement's two clocks. Both are needed and neither derives from the
/// other: the window filters on the wall-clock second, while a gap has to be
/// measured against a monotonic instant (a clock step would otherwise show up as
/// a 40-year packet interval).
#[derive(Debug, Clone, Copy)]
pub struct Stamp {
    pub epoch: u64,
    pub at: Instant,
}

impl Stamp {
    pub fn now() -> Self {
        Self {
            epoch: unix_now(),
            at: Instant::now(),
        }
    }
}

/// One second of one slot's channel condition.
#[derive(Debug, Clone, Copy, Default)]
struct CondSec {
    /// Wall-clock second this row aggregates.
    epoch: u64,
    /// ms this slot spent being watched — armed in RX in dwell mode, CAD-probing
    /// (or in RX after a hit) in CAD mode. The denominator for `busy_pct`.
    watched_ms: u64,
    /// ms of air taken by frames heard in this second.
    busy_ms: u64,
    /// ms of air this slot spent transmitting in this second — our own frames,
    /// counted separately from `busy_ms` because Meshtastic's channel
    /// utilization includes both. Kept per second so a rolling window can
    /// answer "how much of the air did we occupy" without inventing a second
    /// counter.
    tx_ms: u64,
    frames: u32,
    cad_probes: u32,
    cad_busy: u32,
    /// CAD detections whose probe window closed with no header: the detector
    /// answered when nothing had locked (yayrf's `false_hits`).
    cad_false_hits: u32,
    /// The subset of `cad_false_hits` whose `PREAMBLE_DETECTED` bit was
    /// latched — noise that looked enough like a preamble to stop the chip's
    /// RX timer, and nothing more (yayrf's `false_pre`).
    cad_false_pre: u32,
    /// CAD commands that never produced `CAD_DONE` within the visit's budget
    /// (yayrf's `late`). Not probes: the visit measured nothing, so it joins
    /// neither the probe nor the busy tally, and it is not a false alarm —
    /// a late CAD is not a frame and a false hit is not "noise floor".
    cad_late: u32,
}

/// What one slot has been seeing, as bounded rings of timestamped rows.
///
/// Written only by the scan loop (which owns the radio and is the only thing that
/// knows when it was listening), read by `/api/noise` and `/api/metrics`.
#[derive(Debug, Clone, Default)]
pub struct ChannelCondition {
    secs: VecDeque<CondSec>,
    /// `GetRssiInst` readings that passed the plausibility gate.
    noise: VecDeque<(u64, i16)>,
    /// RSSI of frames this slot heard, CRC failures included — the second,
    /// derived source, and clearly labelled as one.
    heard: VecDeque<(u64, i16)>,
    gaps: VecDeque<(u64, u32)>,
    last_heard: Option<Instant>,
    /// Reads attempted, and reads rejected as implausible. These two are what
    /// let an absent opcode be *reported* instead of inferred from an empty chart.
    reads: u32,
    rejected: u32,
    /// Times the loop wanted a floor and the chip said it was not in RX, so no
    /// read was issued. Kept apart from `rejected` on purpose: one is the opcode
    /// answering the wrong thing, the other is the loop declining to ask — and
    /// only the first is evidence about `0x15`.
    away: u32,
}

impl ChannelCondition {
    fn sec(&mut self, epoch: u64) -> &mut CondSec {
        if self.secs.back().is_none_or(|s| s.epoch != epoch) {
            self.secs.push_back(CondSec {
                epoch,
                ..CondSec::default()
            });
            while self.secs.len() > COND_SEC_CAP {
                self.secs.pop_front();
            }
        }
        self.secs.back_mut().expect("a row exists after the push")
    }

    /// One `GetRssiInst` read. `None` is a read that failed; a `Some` outside the
    /// plausible band is a read that answered *something* — a zero byte from an
    /// unimplemented opcode, or a stale register from a chip that was not in RX.
    /// Both are counted and neither becomes a sample.
    pub fn note_noise(&mut self, read: Option<i16>) {
        self.reads += 1;
        let Some(v) = read.filter(|v| rustmesh_sx1262::rssi_inst_plausible(*v)) else {
            self.rejected += 1;
            return;
        };
        let epoch = self.epoch();
        self.noise.push_back((epoch, v));
        while self.noise.len() > NOISE_SAMPLE_CAP {
            self.noise.pop_front();
        }
        self.sec(epoch);
    }

    /// One frame this slot heard. `rssi: None` (a failed `GetPacketStatus`) is
    /// skipped, never recorded as 0 dBm — the same rule [`SignalView::note`] uses.
    pub fn note_frame(&mut self, at: Stamp, rssi: Option<i8>, airtime_ms: u64) {
        if let Some(prev) = self.last_heard.replace(at.at) {
            let gap = at.at.saturating_duration_since(prev).as_millis();
            if gap > 0 {
                let gap = gap.min(u64::from(u32::MAX) as u128) as u32;
                self.gaps.push_back((at.epoch, gap));
                while self.gaps.len() > GAP_SAMPLE_CAP {
                    self.gaps.pop_front();
                }
            }
        }
        let sec = self.sec(at.epoch);
        sec.frames += 1;
        sec.busy_ms += airtime_ms;
        if let Some(r) = rssi {
            self.heard.push_back((at.epoch, i16::from(r)));
            while self.heard.len() > NOISE_SAMPLE_CAP {
                self.heard.pop_front();
            }
        }
    }

    /// The loop wanted a floor sample and the chip said it was not in RX, so no
    /// read was issued. Counted, because "we did not look" is a fact the API can
    /// state and must not let a reader mistake for "the opcode answered nothing".
    pub fn note_noise_skipped(&mut self) {
        self.away += 1;
    }

    /// This slot spent `ms` being watched (RX-armed, or CAD-probing).
    pub fn note_watch(&mut self, ms: u64) {
        if ms == 0 {
            return;
        }
        let epoch = self.epoch();
        self.sec(epoch).watched_ms += ms;
    }

    /// One frame this slot put on air, with the airtime the duty budget
    /// charged for it. The channel-condition rings count received and
    /// transmitted airtime separately: the former answers "was the air busy?",
    /// the pair answers "what fraction of the window was occupied?" — the
    /// arithmetic behind Meshtastic's `channel_utilization`.
    ///
    /// Never invent a value from the transmitter being idle: a failed transmit
    /// is not airtime, and the duty budget already declined to charge it.
    pub fn note_tx(&mut self, airtime_ms: u64) {
        if airtime_ms == 0 {
            return;
        }
        let epoch = self.epoch();
        self.sec(epoch).tx_ms += airtime_ms;
    }

    /// One CAD probe on this slot, and whether it found a preamble.
    pub fn note_cad(&mut self, busy: bool) {
        let epoch = self.epoch();
        let sec = self.sec(epoch);
        sec.cad_probes += 1;
        if busy {
            sec.cad_busy += 1;
        }
    }

    /// One CAD visit whose command never produced `CAD_DONE` within the
    /// visit's budget. Not a probe: the visit measured nothing, so it joins
    /// neither the probe nor the busy tally — and not a false alarm either,
    /// because a late CAD is not a frame's opposite, it is no verdict at all
    /// (yayrf's `late`, counted apart from both).
    pub fn note_cad_late(&mut self) {
        let epoch = self.epoch();
        self.sec(epoch).cad_late += 1;
    }

    /// One CAD detection whose probe window closed with no header: the
    /// detection was a false alarm (yayrf's `false_hits`). `pre` is the
    /// `PREAMBLE_DETECTED` bit the chip latched — the detector saw a preamble
    /// shape that never became a header (`false_pre`).
    pub fn note_cad_false(&mut self, pre: bool) {
        let epoch = self.epoch();
        let sec = self.sec(epoch);
        sec.cad_false_hits += 1;
        if pre {
            sec.cad_false_pre += 1;
        }
    }

    fn epoch(&self) -> u64 {
        unix_now()
    }

    /// The rows, over the last `window_s` seconds ending at `now`, for one slot,
    /// with `shared` saying whether the **plan** visits more than one slot.
    ///
    /// It cannot be inferred from what this ring watched: a one-slot plan and a
    /// radio whose adapter went quiet both fail to accumulate time. The scan
    /// loop knows the plan, so `Shared::condition_view` passes the answer, and
    /// the two caveats that blame the scan cycle are printed only when the scan
    /// cycle is what took the air away.
    pub fn view_plan(
        &self,
        now: u64,
        window_s: u32,
        cad: bool,
        bw_khz: u32,
        shared: bool,
    ) -> SlotCondition {
        let from = now.saturating_sub(u64::from(window_s));
        SlotCondition {
            noise: self.noise_row(from, bw_khz),
            cadence: self.cadence_row(now, from, window_s, cad, shared),
            usage: self.usage_row(from, window_s, cad, shared),
        }
    }

    fn noise_row(&self, from: u64, bw_khz: u32) -> NoiseRow {
        let thermal = thermal_floor_dbm(bw_khz);
        let live: Vec<i16> = self
            .noise
            .iter()
            .filter(|(e, _)| *e >= from)
            .map(|(_, v)| *v)
            .collect();
        let heard: Vec<i16> = self
            .heard
            .iter()
            .filter(|(e, _)| *e >= from)
            .map(|(_, v)| *v)
            .collect();

        // Two sources, and the choice between them is the whole honesty of this
        // block: a `GetRssiInst` reading measures the idle air; a heard-frame
        // distribution only bounds it. Never blend them, and never let the second
        // impersonate the first.
        if live.is_empty() && heard.is_empty() {
            let mut caveats = vec![self.noise_absent_note()];
            if let Some(note) = self.noise_skipped_note() {
                caveats.push(note);
            }
            return with_thermal_note(NoiseRow {
                source: "unavailable",
                now_dbm: None,
                floor_dbm: None,
                min_dbm: None,
                max_dbm: None,
                samples: 0,
                last_sample_epoch: None,
                hist: dbm_hist(&[]),
                thermal_floor_dbm: thermal,
                margin_db: None,
                caveats,
            });
        }

        let live_n = live.len();
        let heard_n = heard.len();
        let (source, samples, floor, min, max, now_dbm, last_epoch, hist, mut caveats) =
            if live.is_empty() {
                let floor = percentile(&heard, 10);
                (
                    "heard_frames",
                    heard_n,
                    floor,
                    heard.iter().min().copied(),
                    heard.iter().max().copied(),
                    // A distribution has no "now"; publishing the last frame's
                    // level under that name would be the first lie here.
                    None,
                    self.heard.back().map(|(e, _)| *e),
                    dbm_hist(&heard),
                    vec![format!(
                        "no plausible GetRssiInst read: floor_dbm is the 10th \
                             percentile of RSSI from {heard_n} frames this slot heard, CRC \
                             failures included — an upper bound on the floor, not the \
                             floor"
                    )],
                )
            } else {
                let mut sorted = live.clone();
                sorted.sort_unstable();
                (
                    "rssi_inst",
                    live_n,
                    Some(median(&sorted)),
                    sorted.first().copied(),
                    sorted.last().copied(),
                    self.noise
                        .iter()
                        .rev()
                        .find(|(e, _)| *e >= from)
                        .map(|(_, v)| *v),
                    self.noise.back().map(|(e, _)| *e),
                    dbm_hist(&live),
                    vec![format!(
                        "floor_dbm is the median of {live_n} GetRssiInst reads taken \
                             in RX with no frame pending (one per second at most); now_dbm \
                             is the most recent"
                    )],
                )
            };

        if self.rejected > 0 {
            caveats.push(format!(
                "{} of {} GetRssiInst reads this run were rejected as implausible \
                     (outside -125..=-20 dBm), so no number above uses them",
                self.rejected, self.reads
            ));
        }
        if let Some(note) = self.noise_skipped_note() {
            caveats.push(note);
        }

        with_thermal_note(NoiseRow {
            source,
            now_dbm,
            floor_dbm: floor,
            min_dbm: min,
            max_dbm: max,
            samples,
            last_sample_epoch: last_epoch,
            hist,
            thermal_floor_dbm: thermal,
            margin_db: floor.map(|f| round1(f as f64 - thermal)),
            caveats,
        })
    }

    /// Why there is no floor at all, in the terms this slot's counters support.
    ///
    /// Three different absences, and the prose must not claim the wrong one: no
    /// read has ever been attempted, every read was rejected (the read answered
    /// the wrong thing — on this bench the BW62.5 arms do exactly that, which is
    /// why the note says *the read failed* rather than blaming an absent opcode,
    /// fact 43 having proved the opcode is live), or reads exist and were
    /// plausible but none of them is inside the window being asked about. The
    /// last is the one a naive note gets wrong — it blames the chip for a window
    /// that is simply narrower than the slot's last visit.
    fn noise_absent_note(&self) -> String {
        if self.reads == 0 {
            if self.away > 0 {
                return format!(
                    "no floor yet: {} floor windows found the chip out of RX, so this \
                         slot has not stayed in RX long enough to poll",
                    self.away
                );
            }
            return "no floor yet: GetRssiInst is read once a second only while a slot is \
                 armed in RX, and this slot never had such a poll"
                .to_string();
        }
        if self.rejected == self.reads {
            return format!(
                "no floor: {}/{} GetRssiInst (opcode 0x15) reads this run were rejected as \
                     implausible (outside -125..=-20 dBm) while the chip reported RX — the \
                     a failed read, not a level; `rspike --noise` answers it on this chip",
                self.rejected, self.reads
            );
        }
        format!(
            "no floor in this window: {} reads this run, {} rejected, and no plausible \
                 one falls inside the window — widen it or the run is older than its \
                 samples",
            self.reads, self.rejected
        )
    }

    /// The floor windows the loop declined to read because the chip reported it
    /// was not in RX. A separate sentence, because it is a separate fact from
    /// "the read was rejected": one is the loop not asking, the other is the
    /// opcode answering the wrong thing, and only the second is evidence about
    /// whether this clone implements `0x15`.
    fn noise_skipped_note(&self) -> Option<String> {
        if self.away == 0 {
            return None;
        }
        Some(format!(
            "{} floor windows found the chip out of RX, so it did not read — not \
                 counted as reads. A level read outside RX is a number about nothing",
            self.away
        ))
    }

    fn cadence_row(
        &self,
        now: u64,
        from: u64,
        window_s: u32,
        cad: bool,
        shared: bool,
    ) -> CadenceRow {
        let gaps: Vec<u32> = self
            .gaps
            .iter()
            .filter(|(e, _)| *e >= from)
            .map(|(_, g)| *g)
            .collect();
        let frames: u64 = self
            .secs
            .iter()
            .filter(|s| s.epoch >= from)
            .map(|s| u64::from(s.frames))
            .sum();
        let watched = self.watched_ms(from);
        let mut caveats = vec![
            "Frame gaps are measured only while this slot is receiving: time between packets this slot heard, not packets on the air"
                .to_string(),
        ];
        if cad {
            caveats.push(format!(
                "this plan uses CAD probes on the slot continuously: it listened {}% of the \
                     {window_s}s window, so a gap here is close to the true inter-packet time",
                watched_pct(watched, window_s)
            ));
        } else if shared {
            caveats.push(format!(
                "this plan switches between slots: the slot listened {}% of the \
                     {window_s}s window, so the median is an upper bound",
                watched_pct(watched, window_s)
            ));
        } else {
            caveats.push(format!(
                "this slot is the plan's only air: the ring watched {}% of the \
                     {window_s}s window; unwatched time is unmeasured",
                watched_pct(watched, window_s)
            ));
        }
        if let Some(short) = self.gap_shortfall(now, from, window_s) {
            caveats.push(short);
        }
        let mut sorted = gaps.clone();
        sorted.sort_unstable();
        CadenceRow {
            frames,
            last_gap_ms: self
                .gaps
                .iter()
                .rev()
                .find(|(e, _)| *e >= from)
                .map(|(_, g)| u64::from(*g)),
            median_gap_ms: if sorted.is_empty() {
                None
            } else {
                Some(u64::from(median(&sorted)))
            },
            mean_gap_ms: if sorted.is_empty() {
                None
            } else {
                Some(sorted.iter().map(|g| u64::from(*g)).sum::<u64>() / sorted.len() as u64)
            },
            max_gap_ms: sorted.last().map(|g| u64::from(*g)),
            gap_hist: gap_hist(&gaps),
            caveats,
        }
    }

    /// The ring is bounded, so a window can be wider than what it holds. Say so:
    /// a median over 400 s of gaps printed under a "300 s" heading is a small
    /// lie, and one printed under "the last 120 s" is not.
    fn gap_shortfall(&self, now: u64, from: u64, window_s: u32) -> Option<String> {
        let oldest = self.gaps.front().map(|(e, _)| *e)?;
        if self.gaps.len() < GAP_SAMPLE_CAP || oldest <= from {
            return None;
        }
        Some(format!(
            "only the last {} frame gaps are kept and they reach back {} s, less than the \
                 {window_s}s window — every number above covers that shorter span",
            self.gaps.len(),
            now.saturating_sub(oldest)
        ))
    }

    fn usage_row(&self, from: u64, window_s: u32, cad: bool, shared: bool) -> UsageRow {
        let rows: Vec<&CondSec> = self.secs.iter().filter(|s| s.epoch >= from).collect();
        let occupied_ms: u64 = rows.iter().map(|s| s.busy_ms).sum();
        let tx_air_ms: u64 = rows.iter().map(|s| s.tx_ms).sum();
        let watched = self.watched_ms(from);
        let probes: u64 = rows.iter().map(|s| u64::from(s.cad_probes)).sum();
        let busy_probes: u64 = rows.iter().map(|s| u64::from(s.cad_busy)).sum();
        let false_hits: u64 = rows.iter().map(|s| u64::from(s.cad_false_hits)).sum();
        let false_pre: u64 = rows.iter().map(|s| u64::from(s.cad_false_pre)).sum();
        let late: u64 = rows.iter().map(|s| u64::from(s.cad_late)).sum();
        let window_ms = u64::from(window_s) * 1000;
        // Probes measure `busy_pct`, not the airtime numerator. A utilization
        // value exists only when the ring has RX watch time, heard airtime, or
        // TX airtime; a probe-only row therefore stays null rather than 0 %.
        let measured = watched > 0 || tx_air_ms > 0 || occupied_ms > 0;
        let tx_util_pct =
            measured.then(|| round2((tx_air_ms as f64 * 100.0 / window_ms as f64).min(100.0)));
        const UNMEASURED_CAVEAT: &str = "channel_util_pct and tx_util_pct are absent: no RX watch, heard airtime, or TX airtime was recorded";

        if cad && probes > 0 {
            // Two different questions, so two different numbers: `busy_pct` is how
            // often the air was busy *when we looked* (a probe fraction), and
            // `channel_util_pct` is how much of the window was *occupied* (airtime)
            // — the arithmetic Meshtastic reports. A CAD run used to answer the probe
            // fraction twice, which made the firmware-comparable field mean something
            // else depending on the scan mode.
            return UsageRow {
                basis: "cad",
                busy_pct: Some(round2(busy_probes as f64 * 100.0 / probes as f64)),
                occupied_ms,
                tx_ms: tx_air_ms,
                channel_util_pct: measured.then(|| {
                    round2(
                        ((occupied_ms.saturating_add(tx_air_ms)) as f64 * 100.0 / window_ms as f64)
                            .min(100.0),
                    )
                }),
                tx_util_pct,
                // A CAD plan samples the air: it is never receiving for the whole
                // window, so its figure is a floor by construction and the field
                // says so wherever the number is read. `listened_ms` is credited
                // here too — the scan loop's tick belongs to the slot it just
                // probed — but it is not what decides the marker: even a fully
                // accounted probe cycle leaves the time between two visits unseen.
                lower_bound: measured.then_some(true),
                listened_ms: watched,
                cad_probes: Some(probes),
                cad_busy: Some(busy_probes),
                // Measured, so zero is answerable here: probes happened and the
                // ring graded them. A run with no probes takes the fallback
                // branch below, where these stay absent.
                cad_false_hits: Some(false_hits),
                cad_false_pre: Some(false_pre),
                cad_late: Some(late),
                false_pct: Some(round2(false_hits as f64 * 100.0 / probes as f64)),
                caveats: {
                    let mut caveats = vec![
                        format!(
                            "busy_pct is the CAD busy fraction: {busy_probes} of {probes} \
                                 probes detected a preamble — how often something was transmitting \
                                 when we looked. A preamble is not a completed packet"
                        ),
                        format!(
                            "channel_util_pct is (heard + TX airtime) / the {window_s}s window — the \
                             Meshtastic arithmetic, not the probe fraction. A measured CAD figure \
                             is a lower bound"
                        ),
                        format!(
                            "occupied_ms ({occupied_ms} ms) is airtime of frames completed in RX \
                                 this window, not the probe total. tx_ms ({tx_air_ms} ms) is our TX \
                                 airtime"
                        ),
                        format!(
                            "false_pct is the false-detection fraction: {false_hits} of \
                                 {probes} probes ({false_pre} with the preamble bit latched) \
                                 found nothing by the header deadline. The denominator is \
                                 completed probes; the {late} that produced no CAD_DONE are \
                                 cad_late"
                        ),
                    ];
                    if !measured {
                        caveats.push(UNMEASURED_CAVEAT.to_string());
                    }
                    caveats
                },
            };
        }
        // A frame's airtime is part of its RX watch, not an additional period.
        // `max` therefore counts a boundary frame without double-counting a
        // watch tick that landed in the adjacent bucket. TX is separate and is
        // added to that observed span.
        let accounted_ms = watched
            .max(occupied_ms)
            .saturating_add(tx_air_ms)
            .min(window_ms);
        // The accounting is per daemon second and a tick longer than
        // `engine::WATCH_TICK_MAX` is dropped rather than truncated, so a slot
        // that was watched for the whole window still reports a gap of a few
        // hundred ms at its edges. The one-bucket tolerance suppresses that
        // bookkeeping marker; it is not a proof that every millisecond was seen.
        // A measured CAD row is a floor by plan shape, including the zero-probe
        // fallback; an unmeasured row has no floor claim at all.
        let lower_bound =
            measured.then_some(cad || window_ms.saturating_sub(accounted_ms) > USAGE_EDGE_SLACK_MS);
        let channel_util_pct = measured.then(|| {
            round2(
                ((occupied_ms.saturating_add(tx_air_ms)) as f64 * 100.0 / window_ms as f64)
                    .min(100.0),
            )
        });
        let mut caveats = Vec::new();
        if !cad {
            caveats.push(if shared {
                "a time-sliced scan hears only a fraction of the traffic: busy_pct is a LOWER \
                         BOUND — a packet that starts while another slot is being listened to is \
                         never counted"
                    .to_string()
            } else {
                "this slot is the plan's only air; unwatched time is still unmeasured".to_string()
            });
        }
        caveats.push(format!(
            "busy_pct is frame airtime / {watched} ms of receiving on this slot; \
             channel_util_pct uses the {window_s}s window"
        ));
        caveats.push(format!(
            "channel_util_pct is (heard-frame airtime + our TX airtime) / the {window_s}s \
             window — Meshtastic's arithmetic, per slot. tx_util_pct is our TX airtime alone"
        ));
        if !measured {
            caveats.push(UNMEASURED_CAVEAT.to_string());
        } else if lower_bound == Some(true) {
            if cad {
                caveats.push(
                    "channel_util_pct is a LOWER BOUND: a CAD plan samples the air between visits"
                        .to_string(),
                );
            } else {
                caveats.push(format!(
                    "channel_util_pct is a LOWER BOUND: {accounted_ms} of {window_ms} ms was \
                         watched or transmitted; the rest was not observed"
                ));
            }
        }
        if cad {
            caveats.push(
                "no CAD probe has been counted for this slot in the window, so the CAD busy \
                 fraction is not available and this falls back to received packets"
                    .to_string(),
            );
        }
        UsageRow {
            basis: "heard_frames",
            busy_pct: if watched > 0 {
                Some(round2(
                    (occupied_ms as f64 * 100.0 / watched as f64).min(100.0),
                ))
            } else {
                None
            },
            occupied_ms,
            tx_ms: tx_air_ms,
            channel_util_pct,
            tx_util_pct,
            lower_bound,
            listened_ms: watched,
            cad_probes: None,
            cad_busy: None,
            // No probes in the window, so nothing graded them: the false-alarm
            // figures are absent, never a measured zero. (A late visit is not a
            // probe either, and a false hit cannot exist without a detection to
            // grade — the caveat below says the CAD fraction is not available.)
            cad_false_hits: None,
            cad_false_pre: None,
            cad_late: None,
            false_pct: None,
            caveats,
        }
    }

    fn watched_ms(&self, from: u64) -> u64 {
        self.secs
            .iter()
            .filter(|s| s.epoch >= from)
            .map(|s| s.watched_ms)
            .sum()
    }

    /// The oldest second the ring still holds, so a caller can skip the minutes it
    /// cannot answer instead of walking four rings per bucket.
    pub fn oldest_epoch(&self) -> Option<u64> {
        self.secs.front().map(|s| s.epoch)
    }

    /// What the rings say about one unix **minute**, for the `/api/metrics`
    /// series. Every field is `None` when that minute has nothing to say: the
    /// floor is absent when no read was plausible, the gap when fewer than two
    /// frames landed, the usage when the slot was not watched at all. A `null` on
    /// a chart is a fact about the daemon's knowledge; a `0` would be a lie.
    pub fn minute(&self, minute: u64, cad: bool) -> CondMinute {
        let lo = minute * 60;
        let hi = lo + 60;
        let mut floors: Vec<i16> = self
            .noise
            .iter()
            .filter(|(e, _)| *e >= lo && *e < hi)
            .map(|(_, v)| *v)
            .collect();
        floors.sort_unstable();
        let mut gaps: Vec<u32> = self
            .gaps
            .iter()
            .filter(|(e, _)| *e >= lo && *e < hi)
            .map(|(_, g)| *g)
            .collect();
        gaps.sort_unstable();
        let rows: Vec<&CondSec> = self
            .secs
            .iter()
            .filter(|s| s.epoch >= lo && s.epoch < hi)
            .collect();
        let watched: u64 = rows.iter().map(|s| s.watched_ms).sum();
        let occupied: u64 = rows.iter().map(|s| s.busy_ms).sum();
        let tx_air: u64 = rows.iter().map(|s| s.tx_ms).sum();
        let probes: u64 = rows.iter().map(|s| u64::from(s.cad_probes)).sum();
        let busy_probes: u64 = rows.iter().map(|s| u64::from(s.cad_busy)).sum();
        let false_hits: u64 = rows.iter().map(|s| u64::from(s.cad_false_hits)).sum();
        let false_pre: u64 = rows.iter().map(|s| u64::from(s.cad_false_pre)).sum();
        let late: u64 = rows.iter().map(|s| u64::from(s.cad_late)).sum();
        // Same precedence as the windowed view: a CAD plan reports the probe
        // fraction, because that is the fraction of the air it actually looked at.
        let busy_pct = if probes > 0 {
            Some(round2(busy_probes as f64 * 100.0 / probes as f64))
        } else if watched > 0 {
            Some(round2(
                (occupied as f64 * 100.0 / watched as f64).min(100.0),
            ))
        } else {
            None
        };
        // The window occupancy chart follows Meshtastic's arithmetic: received
        // airtime plus our own TX airtime over the minute, under **either** scan
        // basis. Probes alone do not measure that numerator. The denominator is
        // the minute itself, not the seconds the ring happened to cover. A
        // measured CAD minute is a floor even when its zero-probe fallback has
        // no probe fraction; an unmeasured minute has a null floor flag.
        let span_ms = 60_000u64;
        let measured = watched > 0 || tx_air > 0 || occupied > 0;
        let accounted_ms = watched.max(occupied).saturating_add(tx_air).min(span_ms);
        let channel_util_pct = measured.then(|| {
            round2(((occupied.saturating_add(tx_air)) as f64 * 100.0 / span_ms as f64).min(100.0))
        });
        let channel_util_lower_bound =
            measured.then_some(cad || span_ms.saturating_sub(accounted_ms) > USAGE_EDGE_SLACK_MS);
        let tx_util_pct =
            measured.then(|| round2((tx_air as f64 * 100.0 / span_ms as f64).min(100.0)));
        // The false-alarm counters are sums over the minute's rows, and they are
        // answered only when the minute holds a CAD observation: a dwell run
        // never notes one (so the column stays `null`, which is "the daemon does
        // not know", not "zero false alarms"), and a CAD minute with no visits
        // graded nothing either. `false_pre` cannot exceed `false_hits`, so the
        // false term alone gates it.
        let cad_seen = probes > 0 || false_hits > 0 || late > 0;
        CondMinute {
            noise_dbm: if floors.is_empty() {
                None
            } else {
                Some(median(&floors))
            },
            median_gap_ms: if gaps.is_empty() {
                None
            } else {
                Some(u64::from(median(&gaps)))
            },
            busy_pct,
            channel_util_pct,
            channel_util_lower_bound,
            tx_util_pct,
            cad_false_hits: cad_seen.then_some(false_hits),
            cad_false_pre: cad_seen.then_some(false_pre),
            cad_late: cad_seen.then_some(late),
        }
    }
}

/// One minute of one slot's channel condition, as `/api/metrics` graphs it.
#[derive(Debug, Clone, Copy, Default)]
pub struct CondMinute {
    pub noise_dbm: Option<i16>,
    pub median_gap_ms: Option<u64>,
    pub busy_pct: Option<f64>,
    /// Meshtastic-style window occupancy for the minute: received airtime plus
    /// our own TX airtime over the minute, under either scan basis. `None` means
    /// the minute was not measured, never 0 %.
    pub channel_util_pct: Option<f64>,
    /// Whether [`Self::channel_util_pct`] is marked as a floor. Measured CAD
    /// minutes are floors, including a zero-probe fallback. A dwell minute is a
    /// floor when more than [`USAGE_EDGE_SLACK_MS`] was unaccounted for;
    /// `Some(false)` is only the bookkeeping tolerance, not complete coverage.
    /// `None` means no utilization was measured.
    pub channel_util_lower_bound: Option<bool>,
    /// This radio's own TX airtime / the minute, as a percentage.
    pub tx_util_pct: Option<f64>,
    /// Minute **sums** of the per-second CAD rows: detections whose probe
    /// window closed with no header, the subset with the preamble bit latched,
    /// and CAD commands that never answered. These are deltas of counters — the
    /// minute's share of a lifetime total — never gauges and never
    /// distributions like the three above, and the three kinds are not mixed.
    /// `None` when the minute holds no CAD observation at all (a dwell run
    /// never notes one, and a quiet minute of a CAD run graded nothing).
    pub cad_false_hits: Option<u64>,
    pub cad_false_pre: Option<u64>,
    pub cad_late: Option<u64>,
}

/// The row for slot `n`, grown on demand.
///
/// Lazily sized rather than sized from `slots()`: the scan loop calls this on a
/// 20 ms tick to credit listening time, and taking the slot-table lock (which
/// clones the whole plan) 50 times a second to find out how long the plan is would
/// make the cheapest measurement in the daemon the most expensive lock. A slot
/// that has never been noted simply has no row, and the view reads that as an
/// empty one.
fn cond_row(rows: &mut Vec<ChannelCondition>, slot: usize) -> &mut ChannelCondition {
    while rows.len() <= slot {
        rows.push(ChannelCondition::default());
    }
    &mut rows[slot]
}

/// How much of the window the slot was actually watched, as a percentage.
fn watched_pct(watched_ms: u64, window_s: u32) -> f64 {
    let window = u64::from(window_s) * 1000;
    if window == 0 {
        return 0.0;
    }
    (watched_ms * 100 / window).min(100) as f64
}

/// One histogram bucket: its lower edge in dBm, and how many samples landed in it.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct HistBucket {
    pub dbm: i16,
    pub n: u32,
}

/// One gap-histogram bucket: the label the page prints, and the count.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct GapBucket {
    pub bucket: &'static str,
    pub n: u32,
}

/// The background-floor block. `source` is the field that makes the rest of it
/// readable: `rssi_inst` is a measurement of the idle air, `heard_frames` is a
/// distribution derived from frames that arrived, and `unavailable` is neither.
#[derive(Debug, Clone, serde::Serialize)]
pub struct NoiseRow {
    pub source: &'static str,
    /// Only for `rssi_inst`: an instantaneous read has a "now", a distribution
    /// does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now_dbm: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floor_dbm: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_dbm: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_dbm: Option<i16>,
    pub samples: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sample_epoch: Option<u64>,
    /// All 16 buckets, in the same 4 dB / -124 dBm grid as
    /// [`SignalView::rssi_hist`], so a page can put the floor and the packet
    /// levels on one axis without inventing a second scale. Empty buckets are
    /// present with `n: 0` — a chart needs its x-axis.
    pub hist: Vec<HistBucket>,
    /// Arithmetic, not a measurement. See [`thermal_floor_dbm`].
    pub thermal_floor_dbm: f64,
    /// `floor_dbm - thermal_floor_dbm`, rounded to a tenth. Arithmetic too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_db: Option<f64>,
    pub caveats: Vec<String>,
}

/// The interval between frames this slot heard.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CadenceRow {
    /// Frames heard in the window (every hearing the PHY reported, so this
    /// matches `MetricBucket::frames`, CRC failures included).
    pub frames: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_gap_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub median_gap_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_gap_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_gap_ms: Option<u64>,
    /// All [`GAP_BUCKETS`] in order, zeros included.
    pub gap_hist: Vec<GapBucket>,
    pub caveats: Vec<String>,
}

/// How much of the watched time the air was busy, and the Meshtastic-style
/// window occupancy that includes this radio's own TX.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct UsageRow {
    pub basis: &'static str,
    /// `occupied_ms / listened_ms` (or the CAD probe fraction) as a percentage,
    /// to two decimals. Absent when nothing was watched — "0 % busy" and "we did
    /// not look" are different answers and only one of them is a fact about the
    /// air. Under a dwell plan it is a **lower bound**, said in the caveats.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busy_pct: Option<f64>,
    pub occupied_ms: u64,
    /// This radio's own transmit airtime on this slot in the window.
    pub tx_ms: u64,
    /// Meshtastic-style channel occupancy for the window:
    /// `(heard-frame airtime + our TX airtime) / window`, as a percentage. The
    /// same arithmetic under **both** scan bases, so the number is comparable
    /// across them. [`Self::lower_bound`] says whether the row is marked as a
    /// floor; it is `None` when no utilization was measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_util_pct: Option<f64>,
    /// This radio's own TX airtime / the window, as a percentage. Meshtastic's
    /// `air_util_tx` is the same arithmetic over one hour; this follows the
    /// requested window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tx_util_pct: Option<f64>,
    /// Whether [`Self::channel_util_pct`] is marked as a floor. `None` means the
    /// utilization itself is unmeasured. A measured CAD row is always a floor;
    /// a dwell row is one when more than [`USAGE_EDGE_SLACK_MS`] of the window
    /// was not accounted for. `Some(false)` only suppresses the bookkeeping
    /// marker within that tolerance — it is not proof of complete coverage.
    pub lower_bound: Option<bool>,
    pub listened_ms: u64,
    /// CAD mode only: a dwell scan issues no probes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cad_probes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cad_busy: Option<u64>,
    /// CAD mode only: detections whose probe window closed with no header. A
    /// false hit is not "noise floor" and not a frame — it is the detector
    /// answering when nothing had locked. A measured zero is a fact; the field
    /// is absent, never zero, when the run made no probes to grade.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cad_false_hits: Option<u64>,
    /// CAD mode only: the subset of `cad_false_hits` whose `PREAMBLE_DETECTED`
    /// bit was latched — noise that stopped the chip's RX timer without ever
    /// becoming a header.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cad_false_pre: Option<u64>,
    /// CAD mode only: CAD commands that never produced `CAD_DONE` within the
    /// visit's budget. Not probes — the visit measured nothing — so they are
    /// counted apart and join neither `false_pct`'s denominator nor `busy_pct`'s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cad_late: Option<u64>,
    /// `cad_false_hits / cad_probes * 100`, to two decimals. The caveat names
    /// the denominator: late visits are excluded from it, and a run with no
    /// probes has no fraction to answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub false_pct: Option<f64>,
    pub caveats: Vec<String>,
}

/// One slot's three channel-condition blocks.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SlotCondition {
    pub noise: NoiseRow,
    pub cadence: CadenceRow,
    pub usage: UsageRow,
}

/// One slot of `GET /api/noise`: identity, then the three blocks.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConditionSlot {
    pub slot: String,
    pub protocol: String,
    pub freq_hz: u32,
    pub noise: NoiseRow,
    pub cadence: CadenceRow,
    pub usage: UsageRow,
}

/// The whole `GET /api/noise` answer.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConditionView {
    pub now: u64,
    /// The window actually answered, which is the requested one clamped to
    /// [`COND_MAX_WINDOW_S`].
    pub window_s: u32,
    /// `"dwell"` or `"cad"` — the mechanism the scan loop is really running,
    /// which is what lets the page explain why two of the three numbers are
    /// bounded by our own cycle.
    pub scan_mode: String,
    pub slots: Vec<ConditionSlot>,
}

/// Median of a **sorted** slice. Even lengths take the lower of the two middle
/// values rather than averaging them, so the answer stays a dBm value the chip
/// could actually have reported.
fn median<T: Ord + Clone>(sorted: &[T]) -> T {
    sorted[(sorted.len() - 1) / 2].clone()
}

/// The `p`th percentile (0..=99) of an unsorted list of levels.
fn percentile(values: &[i16], p: usize) -> Option<i16> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    Some(sorted[sorted.len() * p / 100])
}

/// A dBm histogram on the shared [`HIST_DB`] / [`HIST_FLOOR_DBM`] grid, so the
/// floor and the per-frame RSSI can share an axis. Every bucket is emitted.
fn dbm_hist(values: &[i16]) -> Vec<HistBucket> {
    let mut counts = [0u32; HIST_BUCKETS];
    for v in values {
        let i = (*v - HIST_FLOOR_DBM) / HIST_DB;
        let i = i.clamp(0, HIST_BUCKETS as i16 - 1) as usize;
        counts[i] += 1;
    }
    counts
        .iter()
        .enumerate()
        .map(|(i, n)| HistBucket {
            dbm: HIST_FLOOR_DBM + (i as i16) * HIST_DB,
            n: *n,
        })
        .collect()
}

/// Gaps into [`GAP_BUCKETS`]. Every bucket is emitted, in order.
///
/// A bucket is the half-open span `[previous edge, its own edge)`, not "less than
/// its edge": the first version counted a 12 s gap in `10-30 s`, `30-60 s` and
/// `>1 min` at once, so the columns summed to more than the frames they described.
fn gap_hist(values: &[u32]) -> Vec<GapBucket> {
    let mut lo = 0u64;
    GAP_BUCKETS
        .iter()
        .map(|(label, hi)| {
            let n = values
                .iter()
                .filter(|g| {
                    let g = u64::from(**g);
                    g >= lo && g < *hi
                })
                .count() as u32;
            lo = *hi;
            GapBucket { bucket: label, n }
        })
        .collect()
}

/// Round to one decimal, so a percentage or a dB margin never prints as
/// `4.2000000000000005` in a JSON document an operator reads.
fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Two decimals, for the two percentages in the channel-condition view: a duty
/// cycle on a quiet air is legitimately `0.04 %`, and rounding that to one
/// decimal would report `0` — a number that reads as "nothing occupied the air"
/// about a window that held frames.
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// -174 dBm/Hz (thermal noise in 1 Hz at 290 K) + 10·log10(bw_hz).
///
/// **Arithmetic, not a measurement**, and it excludes this receiver's noise
/// figure: the number says "the quietest anything could be at this bandwidth", so
/// measured floor minus this is how much of what we hear is *ours and the
/// environment's*, and it is an upper bound on that. No noise figure is published
/// anywhere in this API because nothing here measures one.
pub fn thermal_floor_dbm(bw_khz: u32) -> f64 {
    if bw_khz == 0 {
        return 0.0;
    }
    // To a tenth, and from here rather than at the call site: `margin_db` is
    // `floor_dbm - thermal_floor_dbm`, and a reader who checks that subtraction
    // with the two published numbers must get the published margin.
    round1(-174.0 + 10.0 * (f64::from(bw_khz) * 1000.0).log10())
}

fn with_thermal_note(mut row: NoiseRow) -> NoiseRow {
    row.caveats.push(
        "thermal_floor_dbm is arithmetic, not a measurement: -174 dBm/Hz + \
             10*log10(bw_hz). It excludes the noise figure, so margin_db is an upper bound"
            .to_string(),
    );
    row
}

/// A read of the snoop ring. Field filters are ANDed; `None` means "any".
///
/// It lives next to the ring rather than in the HTTP layer because the same
/// read answers the REST page, the websocket backlog and the tests, and a
/// filtered page must stay contiguous in the cursor a client keeps — which is
/// only true if the filter is applied *inside* the scan, not after it.
#[derive(Debug, Clone, Default)]
pub struct SnoopFilter {
    /// Return entries with `seq > since`, oldest first. `None` returns the
    /// newest `n`, still oldest first.
    pub since: Option<u64>,
    /// Maximum rows to return.
    pub n: usize,
    /// `"meshtastic"` | `"meshcore"`.
    pub protocol: Option<String>,
    /// `"text"` | `"position"` | `"nodeinfo"` | `"routing"` | `"traceroute"` |
    /// `"waypoint"` | `"telemetry"` | `"admin"` | `"advert"` | `"frame"` |
    /// `"packet"`.
    pub kind: Option<String>,
    /// Firmware's exact packet/frame label (`TEXT_MESSAGE_APP`, `GRP_TXT`, …),
    /// matched exactly after the query value is trimmed.
    pub packet: Option<String>,
    /// Only rows a channel decrypted.
    pub decoded_only: bool,
}

/// What this run puts on air as an identity, on each airframe.
///
/// Both halves are scheduled TX: `[nodeinfo]` broadcasts a signed Meshtastic
/// `User`, `[mc_advertise]` a signed MeshCore advert. They share a view because
/// the operator's question is one question — *who does this radio claim to be,
/// and when does it say so next* — and the answer has to name the node, the
/// timer and the slot, or a silent radio cannot be told from one that is not
/// configured to speak.
///
/// The timers are absolute Unix seconds (`next_epoch`), never a countdown: the
/// page computes "in 2 h 13 m" from its own clock and the envelope's `now`, which
/// is the only way a value that was true when the daemon answered stays true
/// while the page sits there.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IdentityView {
    /// `[nodeinfo]`: the signed Meshtastic identity.
    pub meshtastic: IdentitySide,
    /// `[mc_advertise]`: the signed MeshCore advert.
    pub meshcore: IdentitySide,
    /// `[position]`: the fixed position, or `None` when the table is off.
    /// `Option` because an off table is not an empty one: a page must be able
    /// to say "off" without inventing a pair of zeroes, which would be a marker
    /// in the Gulf of Guinea.
    #[serde(default)]
    pub position: Option<PositionSide>,
    /// Every identity entity this run knows, in declaration order — the
    /// **many-identity** shape. The `meshtastic` and `meshcore` fields above are
    /// the derived primaries (the first `nodeinfo` / `mc_advertise` entity);
    /// each row in `items` carries its `id` and `kind` so a page can list every
    /// advert and nodeinfo. The fixed position stays in the dedicated
    /// `position` field, which carries coordinates `IdentitySide` does not. For
    /// a legacy file `items` holds exactly the two primaries (each implicit
    /// entity's `id` is the kind string), so the two views cannot disagree.
    #[serde(default)]
    pub items: Vec<IdentitySide>,
}

/// The **fixed position** this run publishes, in the units a page plots in.
///
/// Two coordinate scales travel with it on purpose. `lat`/`lon` are degrees,
/// which is what `/map` plots; `lat_i`/`lon_i` are Meshtastic's deg×1e7, which
/// is what the frame's bytes hold. The MeshCore pair is deg×1e6 and lives one
/// level down in [`McPosition`], because it is a *different number* — showing
/// one scale for both is the class of bug that puts a marker 100 km off.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PositionSide {
    pub enabled: bool,
    pub armed: bool,
    /// Degrees. `None` when the table is off or the pair did not encode.
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// The Meshtastic frame's own units (deg×1e7), served beside the degrees so
    /// a client can compare what it plots against the bytes on air.
    pub lat_i: Option<i32>,
    pub lon_i: Option<i32>,
    /// Metres MSL. Meshtastic only — MeshCore has no altitude field.
    pub alt_m: Option<i32>,
    /// The precision firmware applies on this run's channel (clamped to 15 on a
    /// public channel).
    pub precision_bits: u32,
    /// The interval actually on air: `max(configured, 21 960 s)`.
    pub interval_s: u64,
    pub sent: Option<u64>,
    /// Unix second the last one went out, or `None` before the first.
    pub last_epoch: Option<u64>,
    /// Unix second the next is due.
    pub next_epoch: Option<u64>,
    pub slot: Option<String>,
    /// Whether the frame carries a signature — firmware signs every position it
    /// originates under BALANCED/STRICT (`Router.cpp:1247-1253`).
    pub signed: bool,
    /// The MeshCore advert's copy of the same coordinates, when one is armed.
    pub meshcore: Option<McPosition>,
    /// Why a field the page would otherwise show as a number is absent.
    pub note: Option<String>,
}

/// The coordinates a MeshCore advert carries, in *that* airframe's scale.
///
/// `lat_e6`/`lon_e6` are deg×1e6 (`AdvertDataHelpers.h:29-30`), which is a
/// different number from Meshtastic's deg×1e7. There is no altitude here because
/// MeshCore does not carry one — the field would be a lie.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct McPosition {
    pub lat_e6: i32,
    pub lon_e6: i32,
    pub note: String,
}

/// One airframe's identity. Fields are `Option` because a table that is off, or
/// a derived per-radio config with no slot on this air, has no node id, no name
/// and no timer — and a blank cell that means "not configured" must not look
/// like a cell that means "unknown".
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IdentitySide {
    /// Whether the table is enabled in the config this run armed from.
    pub enabled: bool,
    /// Armed for this run: `false` with `enabled` true means a monitor run (no
    /// TX), or a fabric radio whose slot belongs to another radio.
    pub armed: bool,
    /// The `[[identities]]` entity `id` this row describes. `None` for a view
    /// built before the many-identity shape existed; the derived primaries and
    /// the implicit legacy entities carry the kind string (`"nodeinfo"`, …).
    #[serde(default)]
    pub id: Option<String>,
    /// The entity `kind` (`mc_advertise` / `nodeinfo` / `position`). `None`
    /// where the kind is not known.
    #[serde(default)]
    pub kind: Option<String>,
    pub node_id: Option<String>,
    pub name: Option<String>,
    pub short_name: Option<String>,
    /// Seconds between broadcasts.
    pub interval_s: u64,
    /// Broadcasts this run has put on air (across restarts: restored).
    pub sent: u64,
    /// Unix second the **last** one was put on air. `None` before the first, and
    /// never `0` — an unknown last time is absent, not the Unix epoch. Paired
    /// with `next_epoch` it is the two ends of the schedule an operator reads:
    /// "sent 40 min ago · next in 5 h 51 m".
    pub last_epoch: Option<u64>,
    /// Unix second the next one is due.
    pub next_epoch: Option<u64>,
    /// Name of the slot it leaves on.
    pub slot: Option<String>,
    /// The Meshtastic `DeviceConfig.Role` number the published `User` carries
    /// (derived from `[relay] role`). MeshCore adverts have no roles, so the
    /// MeshCore side leaves this `None` rather than inventing one.
    pub role: Option<u32>,
    /// Which config the slot came from: the table's own `slot`, or the plan's
    /// default egress. Same meaning as `role_source` on the slot views.
    pub slot_source: Option<String>,
    /// Meshtastic only: the channel the identity travels in, and the hash its
    /// header carries. A MeshCore advert has no channel row, so both are null.
    pub channel: Option<String>,
    pub channel_hash: Option<u8>,
    /// The identity key's **path** (never its contents): which file this node's
    /// name comes from. A path is not a secret — `[mc_advertise] key` has always
    /// been served — and without it an operator cannot tell the default file
    /// from the one they set.
    pub key: Option<String>,
    /// The hex public key this node signs its identity frames with, when this run
    /// has the key open. Both airframes answer it, for the same reason: the bytes
    /// are already on air. Meshtastic puts the key in the `User` of every nodeinfo
    /// it sends; MeshCore puts it at the front of every advert's payload
    /// (`pubkey | ts | signature | data`, `Mesh.cpp:404`). So serving it discloses
    /// nothing a peer does not already hold, and it is what `node_id` is derived
    /// from — the node number is `crc32(pubkey)` on Meshtastic and the key's
    /// leading bytes on MeshCore — which is the check that matters when a node id
    /// in a peer's list has to be traced back to a key file. Absent when the table
    /// is not armed or the key file does not exist yet: no key opened, so no key
    /// to report — never a recomputed or invented one.
    pub public_key: Option<String>,
}

/// What this run's MQTT publisher has told it about **its own connection**, for
/// `ctl status` and `GET /api/status`.
///
/// The reason this is a pushed view rather than something the API works out: the
/// publisher lives on its own thread and knows things nobody else does — whether
/// the CONNACK was accepted, what the broker's refusal code was, and how many
/// PUBLISHes have actually been written. `Config::mqtt()` answers whether the
/// file *asks* for a bus, which is a different question, and answering it as if
/// it were the same one is how an operator ends up grepping a log at 5 a.m. for
/// `mqtt publisher disabled` instead of reading it on the page.
///
/// Nothing here is secret: `broker` is a host and port the config file already
/// carries, `client_id` is what every CONNECT on that bus already says, and
/// `last_error` is built from connect/CONNACK failures whose messages name the
/// return code and never a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BusAir {
    Meshtastic,
    Meshcore,
}

impl BusAir {
    pub const ALL: [Self; 2] = [Self::Meshtastic, Self::Meshcore];
}

impl From<BusAir> for crate::config::Air {
    fn from(air: BusAir) -> Self {
        match air {
            BusAir::Meshtastic => Self::Meshtastic,
            BusAir::Meshcore => Self::Meshcore,
        }
    }
}

impl From<crate::config::Air> for BusAir {
    fn from(air: crate::config::Air) -> Self {
        match air {
            crate::config::Air::Meshtastic => Self::Meshtastic,
            crate::config::Air::Meshcore => Self::Meshcore,
        }
    }
}

/// Which airframe a [`BusView`] describes. The bus is per airframe — one
/// `[mqtt]` table, two publisher sessions, two topic trees — so a row for "the
/// run's bus" cannot answer for both, and the API answers one object per
/// airframe keyed by this name instead.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BusView {
    /// Whether this run asked for a bus at all: `[mqtt] enabled` with a URL.
    pub configured: bool,
    /// A CONNACK was accepted and the socket is believed open.
    pub connected: bool,
    /// `host:port`, so a subscriber can tell whether it is looking at the same
    /// broker this run writes to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The topic root, including the per-radio level a fabric puts in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_root: Option<String>,
    /// The QoS this run publishes at (0 or 1 — `Config::validate` refuses more).
    pub qos: u8,
    /// Whether decoded message text goes on the bus. The one field here that
    /// changes what leaves the building, so it is stated rather than implicit.
    pub plaintext: bool,
    /// The bus shape in effect: `"firmware"` (a binary `ServiceEnvelope` per heard
    /// Meshtastic frame on `<root>/2/e/<channel>/!<gateway>`) or `"json"` (this
    /// project's own rows). A subscriber needs it to interpret *anything* it reads
    /// from this run, and one broker gets one shape. `None` means there is no
    /// `[mqtt]` table to read it from — the build's default is not this run's
    /// answer to a file that says nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Firmware's `encryption_enabled`, the app's "Send encrypted packets to MQTT":
    /// on means frames go up as the ciphertext they arrived with, off means only a
    /// frame this daemon could decrypt goes up at all. Like [`BusView::plaintext`],
    /// it changes what leaves the building, so it is stated, not implied by a topic.
    /// Only `format = "firmware"` acts on it; `json` rows carry no payload unless
    /// [`BusView::plaintext`] is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encryption: Option<bool>,
    /// The node id the uplink topics end with and every envelope's `gateway_id`
    /// carries. `None` is a real answer with a real consequence: a firmware-shaped
    /// run with no gateway node id publishes no heard frames, and [`BusView::note`]
    /// says so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    /// Unix seconds of the current connection; `now - sinceEpoch` is how long it
    /// has been up. `None` while nothing is connected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_epoch: Option<u64>,
    /// PUBLISHes this run has written — not a rate, and not what the broker
    /// forwarded to anyone else.
    pub publishes: u64,
    /// Why nothing is publishing, when nothing is. `None` while it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The last connect or CONNACK failure, kept *through* a successful reconnect
    /// so a broker that flapped overnight is still visible in the morning.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Frames this run's `[mqtt] format` could not put on the bus, by reason —
    /// `meshcore`, `no_gateway_id`, `no_channel_name`, `no_ciphertext`,
    /// `not_decrypted`, `ring_wrap` (`docs/mqtt.md`). Sparse on purpose: a reason
    /// that has not happened is absent rather than a zero, because a `meshcore: 0`
    /// would read as a claim that no MeshCore air was scanned.
    ///
    /// This is the API's copy of the tally the `<root>/metrics` row carries, and
    /// only the publisher builds either, because `[mqtt] format` is what decides a
    /// frame cannot go up — and a reader cannot tell an empty `2/e/` tree from a
    /// quiet band (fact 21). Absent for a run that never started a publisher
    /// thread: no decision was made there, so there is nothing to count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<BTreeMap<String, u64>>,
}

impl BusView {
    /// A row for a run that publishes nothing, with the reason. The reason is the
    /// whole point of a not-publishing row: `configured: false` does not say
    /// whether the file has no `[mqtt]`, says `enabled = false`, or enabled and
    /// given a URL this build will not open, and those need different fixes.
    pub fn off(note: &str) -> Self {
        Self {
            note: Some(note.to_string()),
            ..Self::default()
        }
    }

    /// The same row when the run *did* ask to publish and was refused before a
    /// socket opened — a URL that will not resolve, or a `password_env` naming a
    /// variable that is not set with no stored `[mqtt] password` to fall back to.
    /// `configured` becomes true because that is the difference an operator acts
    /// on: the file wants a bus and has none, so the symptom is missing rows, not
    /// a missing table.
    pub fn with_error(mut self, why: &str) -> Self {
        self.configured = true;
        self.last_error = Some(why.to_string());
        self.note = Some("MQTT publishing did not start".into());
        self
    }
}

impl Default for BusView {
    fn default() -> Self {
        Self {
            configured: false,
            connected: false,
            broker: None,
            client_id: None,
            topic_root: None,
            qos: 0,
            plaintext: false,
            // Both belong to a `[mqtt]` table. A row for a run that has none must
            // not read as a configuration the file never asked for.
            format: None,
            encryption: None,
            gateway: None,
            since_epoch: None,
            publishes: 0,
            // Not "there is no [mqtt] table": the engine pushes the real answer a
            // moment after startup, so this default is only ever the window
            // before that, and it must not be readable as a configuration.
            note: Some("MQTT status has not been reported yet".into()),
            last_error: None,
            skipped: None,
        }
    }
}

/// What the scan loop last observed about the **transport** — the USB adapter
/// (or simulated board) behind the radio — and what it is doing about it.
///
/// The rule this exists for: a daemon whose adapter was unplugged must not
/// look *connected*. Every surface the operator reads (the run card, the
/// status endpoint, the bus) answers this view, which the scan loop pushes
/// at each transition it actually observes — the same pushed-not-inferred
/// rule `BusView` follows for the broker.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RadioLinkView {
    /// `"up"` — the last bus call answered; `"lost"` — the adapter is gone
    /// and the loop has stopped touching the chip.
    pub state: String,
    /// Unix second the current state began.
    pub since_epoch: u64,
    /// Why the link went down, when it is down: the transport error's own
    /// words (a libusb `NoDevice`, a pulled sim board), kept through a
    /// successful reconnect so a board that flapped overnight is still
    /// visible in the morning — the same rule `BusView::last_error` follows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Attempts since the link was lost: reconnects tried and failed. `0`
    /// while the link is up (a healthy run has nothing to count).
    pub reconnect_attempts: u64,
    /// What the loop is doing about it, in words — empty while up. A page
    /// reads this instead of inventing a retry policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Default for RadioLinkView {
    fn default() -> Self {
        Self {
            state: "up".into(),
            since_epoch: crate::state::unix_now(),
            last_error: None,
            reconnect_attempts: 0,
            note: None,
        }
    }
}
/// One (frequency, SF, bandwidth, airframe) combination the survey loop has
/// visited, with what it heard there.
///
/// Counters are since the survey started, and `visits` counts every cycle the
/// loop sampled the combination whether or not anything was heard — the
/// denominator the honesty note in `SurveyView` needs, because detection is
/// probabilistic (one visit per cycle) and "zero hits" means "no detections
/// while this run sampled it", never proof a frequency is empty.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SurveyRow {
    pub freq_hz: u32,
    pub sf: u8,
    pub bw_khz: u32,
    /// The airframe label the loop gave the visit.
    pub kind: String,
    pub visits: u64,
    /// Detections: something was on the air when we looked.
    pub hits: u64,
    /// Of the hits, the frames a channel actually opened.
    pub decoded: u64,
    /// Of the hits, frames that failed their CRC — still a signal on the air.
    pub crc_err: u64,
    pub hdr_err: u64,
    /// Of the hits, listens that demodulated nothing.
    pub timeouts: u64,
    /// Epoch-ms of the first and newest detection — wall clock, the same
    /// clock [`Stamp`] reads in seconds; survey visits burst inside one
    /// second, which is why the finer unit.
    pub first_hit: Option<u64>,
    pub last_hit: Option<u64>,
    /// The newest hit's level; `None` when that hit carried no measurement —
    /// absent, never 0 dBm.
    pub last_rssi_dbm: Option<i16>,
}

/// The whole `GET /api/scan` answer.
///
/// `phase` is "idle" until the loop starts the survey and "scanning" after;
/// `note` repeats the honesty caveat in every answer, so a page can carry it
/// without keeping its own copy of the rule.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SurveyView {
    /// Unix seconds the survey started; `None` until the loop reports it.
    pub started: Option<u64>,
    pub phase: String,
    /// How many (frequency, SF, bandwidth) combinations this run cycles
    /// through.
    pub targets: usize,
    /// The baseline frequency (Hz) the run rests on between targets.
    pub quiet_hz: u32,
    pub rows: Vec<SurveyRow>,
    pub note: String,
    /// What this process is running: `run`, `monitor` or `survey`. The page's
    /// button depends on it — a scan pauses a repeater, a monitor has nothing
    /// to pause, and a scan cannot nest — and the daemon states it rather than
    /// letting the page infer a mode from which fields happen to be set.
    pub mode: String,
    /// Whether a scan could be started from this run at all: the grid lives in
    /// the config file the fresh image re-reads, so a run started from a file
    /// with no `[survey]` cannot scan until one is written.
    pub can_start: bool,
    /// For a scan run: the mode it returns to when the window closes.
    pub resumes: Option<String>,
    /// For a scan run given a window: the Unix second it ends.
    pub until: Option<u64>,
}

/// The verdict of one decode attempt after a detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SurveyHitOutcome {
    Decoded,
    CrcErr,
    HdrErr,
    Timeout,
}

/// The honesty caveat, repeated verbatim in every [`SurveyView`].
const SURVEY_NOTE: &str =
    "each combination is visited once per cycle; zero CAD detections means only that this run found none, never that the band is empty";

/// The survey run's private state: when it started, what it walks, and the
/// rows it has accumulated. Written by the survey loop, read by
/// [`Shared::survey_view`].
#[derive(Debug, Default)]
struct SurveyState {
    started: Option<u64>,
    targets: usize,
    quiet_hz: u32,
    rows: Vec<SurveyRow>,
}

/// The spectrum run's plan and bounded completed-sweep history. History is
/// process-local by design: a mode exec starts a new analyzer run, and old
/// sweeps are not presented as though they came from the new radio settings.
#[derive(Debug, Default)]
struct SpectrumState {
    plan: Option<crate::config::SpectrumConf>,
    /// The latest in-progress snapshot is not part of the completed ring.
    current: Option<crate::spectrum::SpectrumSweep>,
    sweeps: VecDeque<crate::spectrum::SpectrumSweep>,
}

const SPECTRUM_NOTE: &str = "Sequential RX-only sweeps, not a simultaneous FFT. Missing bins are no data; a quiet bin is not proof of an empty frequency.";

fn new_spectrum_instance() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
        .max(1)
}

impl Shared {
    /// A page of the snoop ring honouring [`SnoopFilter`]. Returns the rows
    /// (always oldest first), the cursor to keep for the next read (the highest
    /// seq seen by the scan, filtered or not, so a filtered page cannot stall a
    /// client's cursor), and whether the ring had already evicted a row the
    /// caller had not seen.
    pub fn snoop_rows(&self, f: &SnoopFilter) -> (Vec<SnoopEntry>, u64, bool) {
        // Clamp, and `n = 0` becomes 1: an empty page is a fine answer, an
        // unbounded one is not.
        let n = f.n.clamp(1, SNOOP_CAP);
        let ring = self.snoop.lock().unwrap_or_else(|p| p.into_inner());
        let oldest = ring.front().map(|e| e.seq).unwrap_or(0);
        let newest = ring.back().map(|e| e.seq).unwrap_or(0);
        let keep = |e: &SnoopEntry| {
            f.protocol.as_deref().is_none_or(|p| e.protocol == p)
                && f.kind.as_deref().is_none_or(|k| e.kind == k)
                && f.packet
                    .as_deref()
                    .is_none_or(|p| e.packet.as_deref() == Some(p))
                && (!f.decoded_only || e.decoded)
        };
        let mut rows: Vec<SnoopEntry> = match f.since {
            Some(since) => ring
                .iter()
                .filter(|e| e.seq > since && keep(e))
                .cloned()
                .collect(),
            None => ring.iter().filter(|e| keep(e)).cloned().collect(),
        };
        // Keep the *newest* `n` of what matched: a client that asked for 200
        // rows wants the last 200, and they still arrive oldest first so a list
        // can append them without reversing anything itself.
        let skip = rows.len().saturating_sub(n);
        rows.drain(..skip);
        // The ring's oldest row being newer than the caller's cursor means rows
        // were lost. A filtered read can also come back empty for that reason,
        // so this is answered from the ring's state, not from the page length.
        let truncated = f.since.is_some_and(|s| s + 1 < oldest);
        (rows, newest.max(f.since.unwrap_or(0)), truncated)
    }
}

/// State shared between the engine scan loop and the socket server.
#[derive(Debug, Default)]
pub struct Shared {
    pub started: u64,
    /// Which radio this view belongs to (`[radio] name`), so a fabric's
    /// per-radio sockets are tellable apart in `ctl status`.
    pub radio: String,
    slots: Mutex<Vec<SlotRow>>,
    log: Mutex<VecDeque<LogEvent>>,
    stats: Mutex<StatsView>,
    /// The merged neighbour table as the reader sees it: one row per node, the
    /// hearing fields plus what that node has announced. The hearing fields are
    /// `flatten`ed, so a client that reads `id`/`heard`/`rssi` sees exactly the
    /// fields it read before names existed.
    neighbours: Mutex<Vec<crate::neighbours::NodeRow>>,
    /// Every relay byte this air has carried, with its candidates resolved.
    /// Resolved in the scan loop, where the table is, so the API's relay list and
    /// the table can never disagree about which node a byte could be.
    relays: Mutex<Vec<crate::neighbours::RelayView>>,
    /// Which identities this run broadcasts (`[nodeinfo]`, `[mc_advertise]`).
    identity: Mutex<IdentityView>,
    /// What each airframe's MQTT publisher last said about its own connection.
    /// The bus is per airframe: one `[mqtt]` table, two sessions, two rows.
    bus_mt: Mutex<BusView>,
    bus_mc: Mutex<BusView>,
    bus_publishes_mt: AtomicU64,
    bus_publishes_mc: AtomicU64,
    /// What the transport (USB adapter / sim board) last said about itself.
    /// Pushed by the scan loop at each transition it observes — up, lost,
    /// reconnected — and read by `/api/status`, the run card and the bus,
    /// because a daemon with an unplugged adapter must not look connected.
    radio_link: Mutex<RadioLinkView>,
    duty_total: Mutex<(u64, u64)>,
    tx_req: Mutex<Option<TxRequest>>,
    /// The operator's `POST /api/advert`: send the identity frame now rather than
    /// on its timer. A parked request for the same reason as `tx_req` — the scan
    /// loop owns the radio, and only `emit_frame` reaches the air (fact 32).
    advert_req: Mutex<Option<AdvertRequest>>,
    /// Why each identity protocol has nothing armed, pushed by the scan loop at
    /// startup: `None` = nothing to explain (armed, or nothing enabled).
    /// `Some(id)` = an enabled identity of that kind exists but no slot carries
    /// it — dormant — and `id` names the first such entity, so the `not_armed`
    /// refusal can point at the row the operator has to assign instead of
    /// telling them to enable something the file already enables.
    identity_dormant: Mutex<(Option<String>, Option<String>)>,
    /// The TX-capable channel rows the scan loop armed at startup, for the
    /// `/tx` form and for validating `send`'s `channel`. Pushed by the engine,
    /// read by both transports — the same rule as every other view here: the
    /// answer describes the run, not the file.
    tx_channels: Mutex<Vec<ArmedChannel>>,
    events: AtomicU64,
    /// The cursor `restore_log` found in the state file: every event with a
    /// `seq` at or below this was written by an earlier process. The base for
    /// [`Shared::events_this_run`], and zero when no state was loaded.
    restored: AtomicU64,
    /// Structured RX view, kept apart from `log` on purpose: 200 prose lines is
    /// enough for a diagnostic tail, not enough for "show me every message".
    snoop: Mutex<VecDeque<SnoopEntry>>,
    snoop_events: AtomicU64,
    /// Live fan-out for `/api/snoop/events`, attached only when the API runs.
    snoop_live: OnceLock<tokio::sync::broadcast::Sender<SnoopEntry>>,
    /// LoRa CRC/header failures, kept separately from decoded snoop rows so a
    /// damaged frame can never be mistaken for a decrypted packet or uplinked.
    phy: Mutex<VecDeque<crate::phy::PhyFailure>>,
    phy_events: AtomicU64,
    /// One-minute aggregates for `/api/metrics`.
    metrics: Mutex<MetricsState>,
    /// Per-slot channel condition — the floor, the cadence and the usage rings.
    /// Written only by the scan loop, which is the only thing that knows when it
    /// was listening; read by `/api/noise` and by the `/api/metrics` series.
    conditions: Mutex<Vec<ChannelCondition>>,
    /// `"dwell"` or `"cad"`: the receive mechanism the loop is actually running.
    /// Two of the three condition numbers are bounded by our own scan cycle, and
    /// this is the field that lets a page say which and why.
    scan_mode: Mutex<String>,
    /// Live fan-out for streaming subscribers (`/api/events`). Attached once by
    /// the web server; `push` sends to it *after* taking the log lock, so a
    /// slow or absent subscriber can never block the scan loop (`send` is
    /// non-blocking and its error — no subscriber, or a lagged one that will
    /// resync by cursor — is not this thread's problem).
    live: OnceLock<tokio::sync::broadcast::Sender<LogEvent>>,
    /// `monitor` (RX-only) or `run`. `ctl status` and the API state it, because
    /// a monitor that silently transmitted is a bug this project has already
    /// had once (see AGENTS "Commands").
    monitor: AtomicBool,
    /// `scan` run mode: the loop is walking the survey table instead of the
    /// slot plan. Like `monitor` this is a run fact the API states, and the
    /// flag the `send` refusal keys on.
    survey_run: AtomicBool,
    /// `[[radios]]`: one process serves several radios, so a per-member mode
    /// switch or restart would drop the other boards' scan state. Set by the
    /// engine at startup, read by `dispatch("mode")`, `dispatch("restart")`
    /// and `scan/start` so the refusal answers at the door instead of after a
    /// dwell.
    fabric_run: AtomicBool,
    /// The parked request: `Same` (the operator applied a config file), or a
    /// mode switch — a scan starting, or a scan being stopped. The engine's
    /// loop-top hook owns what happens next: it stops the loop, flushes state,
    /// says goodbye on MQTT and lets `main` re-exec the process. A parked
    /// request, never a signal: nothing here kills the process, because the
    /// loop owns the radio and the handover has to happen where the radio can
    /// be given up cleanly.
    restart: Mutex<Option<crate::restart::Target>>,
    /// The file this run armed from and the exact text it held at that moment,
    /// pushed by the engine at startup. [`Shared::config_pending`] compares the
    /// file on disk against it, which is the only way the daemon can say "the
    /// edit is written and the run has not loaded it" — including for an edit
    /// made in a terminal, which no route ever saw.
    config_source: Mutex<Option<ConfigSource>>,
    /// Whether the config file this run was started from describes a survey
    /// grid. Pushed by the engine at startup, read by `scan/start` — the fresh
    /// `survey` image re-reads that file, so the grid's absence is knowable
    /// now, and refusing now beats stopping the repeater and then failing.
    can_start: AtomicBool,
    /// Whether this run has a `[state]` path — i.e. whether a mode switch has
    /// somewhere to **remember** the confirmed mode. Pushed by the engine at
    /// startup; the `mode` switch's note claims remembering only when this is
    /// true, because a run without a state file has nowhere to write the
    /// choice and a note that promised "remembered" there would be a lie.
    mode_memory: AtomicBool,
    /// The survey run's table (see [`SurveyState`]).
    survey_state: Mutex<SurveyState>,
    /// Dedicated RX-only spectrum analyzer mode.
    spectrum_run: AtomicBool,
    spectrum_instance: u64,
    spectrum_state: Mutex<SpectrumState>,
    spectrum_events: AtomicU64,
    /// Live fan-out for `/api/spectrum/events`, attached by the web server.
    spectrum_live: OnceLock<tokio::sync::broadcast::Sender<crate::spectrum::SpectrumSweep>>,
    /// When set, `engine::emit` skips its `println!` because the
    /// caller (the offline replay harness) prints the captured lines itself.
    quiet: AtomicBool,
    /// Set by `shutdown`; the scan loop leaves at the top of its next
    /// iteration. A handle, not a thread signal: the loop owns the radio and
    /// must not be interrupted mid-command.
    stop: crate::engine::Stop,
}

/// The config file a run armed from, as a path and the bytes it held. Held so
/// the daemon can answer whether the file has moved since, without any route
/// having to remember that it wrote something.
#[derive(Debug, Clone)]
struct ConfigSource {
    path: std::path::PathBuf,
    armed_with: String,
}

impl Shared {
    pub fn new(radio: &str, slots: Vec<SlotRow>) -> Self {
        Self::with_stop(radio, slots, crate::engine::Stop::default())
    }

    /// As [`Shared::new`], wired to a stop handle the scan loop is watching —
    /// that is what makes `shutdown` end a run instead of just replying.
    pub fn with_stop(radio: &str, slots: Vec<SlotRow>, stop: crate::engine::Stop) -> Self {
        Self {
            started: unix_now(),
            spectrum_instance: new_spectrum_instance(),
            radio: radio.to_string(),
            slots: Mutex::new(slots),
            scan_mode: Mutex::new(SCAN_MODE_DWELL.to_string()),
            stop,
            ..Self::default()
        }
    }

    /// Ask the scan loop to finish its iteration and return.
    pub fn request_stop(&self) {
        self.stop.request_shutdown();
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.requested()
    }

    pub fn push(&self, kind: &str, line: &str) {
        let seq = self.events.fetch_add(1, Ordering::Relaxed) + 1;
        let ev = LogEvent {
            seq,
            ts: unix_now(),
            kind: kind.to_string(),
            line: line.to_string(),
        };
        {
            let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
            log.push_back(ev.clone());
            if log.len() > LOG_CAP {
                log.pop_front();
            }
        }
        if let Some(tx) = self.live.get() {
            // Non-blocking by construction; a full/lagged channel is the
            // subscriber's problem, and it recovers by re-reading with `since`.
            let _ = tx.send(ev);
        }
    }

    /// Put a persisted event tail back into the ring at startup.
    ///
    /// Two things have to survive a restart: the rows themselves (a dashboard
    /// that reconnects should not see an empty log) and the numbering — `seq` is
    /// a client's cursor, so a run that restarted the count at 1 would make every
    /// `since=` poll silently wrong. A state file written before `seq` existed has
    /// zeros in it; those get numbers rather than being dropped, oldest first.
    pub fn restore_log(&self, events: Vec<LogEvent>) {
        let mut next = self.events.load(Ordering::Relaxed);
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        for mut ev in events {
            if ev.seq == 0 {
                next += 1;
                ev.seq = next;
            } else {
                next = next.max(ev.seq);
            }
            log.push_back(ev);
        }
        while log.len() > LOG_CAP {
            log.pop_front();
        }
        drop(log);
        // The base for `events_this_run`: everything up to `next` is another
        // process's work, whether it arrived numbered or was numbered here.
        self.restored.store(next, Ordering::Relaxed);
        self.events.fetch_max(next, Ordering::Relaxed);
    }

    /// Attach the live fan-out (called once, by the web server). Returns the
    /// receiver for the caller's own first subscription so a client that
    /// connects at startup does not miss the events between attach and upgrade.
    pub fn attach_live(
        &self,
        capacity: usize,
    ) -> Result<tokio::sync::broadcast::Receiver<LogEvent>, ()> {
        let tx = tokio::sync::broadcast::Sender::new(capacity.max(1));
        if self.live.set(tx.clone()).is_err() {
            return Err(());
        }
        Ok(tx.subscribe())
    }

    /// A new live subscription, or `None` when no web server is attached.
    pub fn subscribe(&self) -> Option<tokio::sync::broadcast::Receiver<LogEvent>> {
        self.live.get().map(|tx| tx.subscribe())
    }

    /// Record one heard frame for the snoop view.
    ///
    /// The cursor is independent of the event log's: a snoop subscriber asks
    /// "what came after this?", and the event tail may be a different length
    /// (its ring is smaller and it persists across restarts). The frame is also
    /// fed to the one-minute metrics ring here, so "frames per minute" and the
    /// snoop list can never disagree about how many arrived.
    ///
    /// Answers the cursor the row got. The scan loop needs it for one thing: a
    /// neighbour row that says "this name came from packet 4127" is only allowed
    /// to say that when it has just pushed packet 4127 and can name it.
    pub fn push_snoop(&self, mut e: SnoopEntry) -> u64 {
        if e.ts == 0 {
            e.ts = unix_now();
        }
        let now = e.ts;
        e.seq = self.snoop_events.fetch_add(1, Ordering::Relaxed) + 1;
        let seq = e.seq;
        {
            let mut ring = self.snoop.lock().unwrap_or_else(|p| p.into_inner());
            if ring.len() >= SNOOP_CAP {
                ring.pop_front();
            }
            ring.push_back(e.clone());
        }
        if e.decoded {
            self.metrics
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .note_decoded(now);
        }
        if let Some(tx) = self.snoop_live.get() {
            let _ = tx.send(e);
        }
        seq
    }

    /// Snoop entries by cursor, or the newest `n` when `since` is absent.
    /// `(rows, cursor, truncated)`: `truncated` is true only when the ring has
    /// already evicted the row after the caller's cursor.
    pub fn snoop_count(&self) -> u64 {
        self.snoop_events.load(Ordering::Relaxed)
    }

    pub fn snoop_retained(&self) -> usize {
        self.snoop.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// The one row the operator asked to open, with its bytes. `None` when the
    /// ring has already evicted that `seq` — which is the honest answer, and the
    /// page has to say it rather than pointing at an empty dialog.
    pub fn snoop_detail(&self, seq: u64) -> Option<SnoopDetail> {
        let ring = self.snoop.lock().unwrap_or_else(|p| p.into_inner());
        Some(SnoopDetail::of(ring.iter().find(|e| e.seq == seq)?))
    }

    /// The newest row matching `pred`, for a page that wants "the last packet
    /// this node was heard in" and must not guess a `seq`.
    pub fn snoop_latest(&self, pred: impl Fn(&SnoopEntry) -> bool) -> Option<SnoopDetail> {
        let ring = self.snoop.lock().unwrap_or_else(|p| p.into_inner());
        Some(SnoopDetail::of(ring.iter().rev().find(|e| pred(e))?))
    }

    pub fn attach_snoop_live(
        &self,
        capacity: usize,
    ) -> Result<tokio::sync::broadcast::Receiver<SnoopEntry>, ()> {
        let tx = tokio::sync::broadcast::Sender::new(capacity.max(1));
        if self.snoop_live.set(tx.clone()).is_err() {
            return Err(());
        }
        Ok(tx.subscribe())
    }

    pub fn subscribe_snoop(&self) -> Option<tokio::sync::broadcast::Receiver<SnoopEntry>> {
        self.snoop_live.get().map(|tx| tx.subscribe())
    }

    /// Record one LoRa PHY failure. The cursor is independent of the snoop
    /// cursor: a damaged frame is not a decoded packet and must not advance the
    /// packet feed's clients' expectations.
    pub fn push_phy_failure(&self, mut e: crate::phy::PhyFailure) -> u64 {
        if e.ts == 0 {
            e.ts = unix_now();
        }
        e.seq = self.phy_events.fetch_add(1, Ordering::Relaxed) + 1;
        let seq = e.seq;
        let mut ring = self.phy.lock().unwrap_or_else(|p| p.into_inner());
        if ring.len() >= crate::phy::PHY_CAP {
            ring.pop_front();
        }
        ring.push_back(e);
        seq
    }

    /// The newest `n` PHY failures, oldest first, with the ring's cursor and
    /// retention facts. `kind` is `crc` or `header`; `None` keeps both.
    pub fn phy_rows(
        &self,
        n: usize,
        kind: Option<&str>,
    ) -> (Vec<crate::phy::PhyFailure>, u64, usize, u64) {
        let n = n.clamp(1, crate::phy::PHY_CAP);
        let ring = self.phy.lock().unwrap_or_else(|p| p.into_inner());
        let cursor = ring.back().map(|e| e.seq).unwrap_or(0);
        let retained = ring.len();
        let heard = self.phy_events.load(Ordering::Relaxed);
        let mut rows: Vec<_> = ring
            .iter()
            .filter(|e| kind.is_none_or(|k| e.kind == k))
            .cloned()
            .collect();
        let skip = rows.len().saturating_sub(n);
        rows.drain(..skip);
        (rows, cursor, retained, heard)
    }

    /// The last `minutes` one-minute buckets, zeros included for quiet minutes,
    /// each listing the current plan's slots in plan order.
    pub fn metrics_series(&self, minutes: usize) -> Vec<MetricBucket> {
        let shapes: Vec<String> = self.slots().iter().map(|s| s.name.clone()).collect();
        let mut buckets = self
            .metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .series(unix_now(), minutes, &shapes);
        // The condition rings are far shorter than the metrics ring — 15 minutes
        // of per-second rows against 12 hours of minute buckets — so only the
        // minutes they reach get a floor, a gap and a usage figure. The rest stay
        // `null`, which `/api/metrics` says once in its caveats rather than
        // implying that the floor was unmeasurable for the other 11 hours.
        let cad = self.scan_mode() == SCAN_MODE_CAD;
        let conds = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        let oldest = conds.iter().filter_map(|c| c.oldest_epoch()).min();
        if let Some(oldest) = oldest {
            for b in &mut buckets {
                if b.minute * 60 < oldest {
                    continue;
                }
                for (i, s) in b.slots.iter_mut().enumerate() {
                    let Some(c) = conds.get(i) else { continue };
                    let m = c.minute(b.minute, cad);
                    s.noise_dbm = m.noise_dbm;
                    s.median_gap_ms = m.median_gap_ms;
                    s.busy_pct = m.busy_pct;
                    s.channel_util_pct = m.channel_util_pct;
                    s.channel_util_lower_bound = m.channel_util_lower_bound;
                    s.tx_util_pct = m.tx_util_pct;
                    s.cad_false_hits = m.cad_false_hits;
                    s.cad_false_pre = m.cad_false_pre;
                    s.cad_late = m.cad_late;
                }
            }
        }
        buckets
    }

    /// How many minutes the ring actually holds. Lets `/api/metrics` tell a
    /// quiet window from one longer than the ring.
    pub fn metrics_retained(&self) -> usize {
        self.metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .buckets
            .len()
    }

    pub fn set_monitor(&self, monitor: bool) {
        self.monitor.store(monitor, Ordering::Relaxed);
    }

    pub fn is_monitor(&self) -> bool {
        self.monitor.load(Ordering::Relaxed)
    }

    /// The transport's current state, as the scan loop last pushed it. A
    /// reader of this never infers: the loop owns the radio, and only it
    /// knows when a bus call failed or a reconnect worked.
    pub fn radio_link(&self) -> RadioLinkView {
        self.radio_link
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Push the transport state. Called by the scan loop at every transition
    /// it observes (up → lost → reconnected), never by a reader.
    pub fn set_radio_link(&self, view: RadioLinkView) {
        *self.radio_link.lock().unwrap_or_else(|p| p.into_inner()) = view;
    }

    pub fn set_survey(&self, survey: bool) {
        self.survey_run.store(survey, Ordering::Relaxed);
    }

    pub fn is_survey(&self) -> bool {
        self.survey_run.load(Ordering::Relaxed)
    }

    pub fn set_spectrum(&self, spectrum: bool) {
        self.spectrum_run.store(spectrum, Ordering::Relaxed);
    }

    pub fn is_spectrum(&self) -> bool {
        self.spectrum_run.load(Ordering::Relaxed)
    }

    /// Both passive modes refuse transmission and on-demand adverts.
    pub fn is_passive(&self) -> bool {
        self.is_survey() || self.is_spectrum()
    }

    pub fn set_fabric(&self, fabric: bool) {
        self.fabric_run.store(fabric, Ordering::Relaxed);
    }

    pub fn is_fabric(&self) -> bool {
        self.fabric_run.load(Ordering::Relaxed)
    }

    /// What this process is running, in the one order the survey view uses:
    /// survey first (it is the mode the tables belong to), then monitor, then
    /// a relay run. `run_mode` on the config views and `mode` on the survey
    /// view both come from here, so they cannot disagree.
    pub fn mode_name(&self) -> &'static str {
        if self.is_spectrum() {
            "spectrum"
        } else if self.is_survey() {
            "survey"
        } else if self.is_monitor() {
            "monitor"
        } else {
            "run"
        }
    }

    /// Park a restart or a scan request (the engine hook takes it at the top of
    /// its loop).
    pub fn park_restart(&self, target: crate::restart::Target) {
        *self.restart.lock().unwrap_or_else(|p| p.into_inner()) = Some(target);
    }

    /// Record the file this run armed from, and the text it held at that moment.
    /// Pushed by the scan loop at startup, next to the plan and stats pushes: the
    /// loop is the one thing that knows what the run is armed with.
    pub fn note_config_source(&self, path: &std::path::Path, armed_with: String) {
        *self.config_source.lock().unwrap_or_else(|p| p.into_inner()) = Some(ConfigSource {
            path: path.to_path_buf(),
            armed_with,
        });
    }

    /// Whether the config file on disk has moved since this run armed with it.
    ///
    /// `Some(false)` is "the run is running the file"; `Some(true)` is "an edit is
    /// written and this process has not loaded it", which is the state a
    /// restart-to-apply control exists for. `None` is **unknown, not no**: a run
    /// not started from a file has nothing to compare, and so does a file that
    /// was unreadable at this instant (moved, unmounted, permission changed) —
    /// claiming "up to date" about a file we cannot read would be a lie.
    ///
    /// Text equality, exactly like `/api/config`'s `matches_running`, so the two
    /// facts about the same two texts cannot disagree. A write that reformats
    /// without changing a value therefore reads as pending here *and* there, and
    /// stops being pending the moment the restarted run arms with that text.
    pub fn config_pending(&self) -> Option<bool> {
        let src = self
            .config_source
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()?;
        let now = std::fs::read_to_string(&src.path).ok()?;
        Some(now != src.armed_with)
    }

    /// The path `config_pending` is comparing, for a control that has to name
    /// what it is about to reload. Never the file's contents.
    pub fn config_path(&self) -> Option<String> {
        self.config_source
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|s| s.path.display().to_string())
    }

    /// Take the parked request. Taking it is the whole API: the loop-top hook
    /// either acts on it or refuses it, and either way it must not fire again —
    /// which is why there is no `restart_requested`/`clear_restart` pair for a
    /// refusal to get wrong.
    pub fn restart_requested(&self) -> bool {
        self.restart
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    pub fn take_restart(&self) -> Option<crate::restart::Target> {
        self.restart
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// Whether the config this run was given describes a survey grid, so
    /// `scan/start` can refuse *before* stopping the repeater rather than
    /// leaving the fresh image to fail on an empty grid.
    pub fn note_survey_grid(&self, present: bool) {
        self.can_start.store(present, Ordering::Relaxed);
    }

    /// The read of that flag: `/api/scan` answers it as `can_start`, and the
    /// web route has to test it before it offers a scan at all.
    pub fn can_start_now(&self) -> bool {
        self.can_start.load(Ordering::Relaxed)
    }

    /// Pushed by the engine at startup: whether `[state] path` is set, and so
    /// whether a mode switch remembers the confirmed mode (`main::remember_mode`
    /// writes it beside a restart's exec, and a wordless boot recalls it).
    pub fn note_mode_memory(&self, present: bool) {
        self.mode_memory.store(present, Ordering::Relaxed);
    }

    /// The read of that flag: the `mode` switch's note claims remembering only
    /// while it is true.
    pub fn mode_memory_on(&self) -> bool {
        self.mode_memory.load(Ordering::Relaxed)
    }

    /// The survey run started, or re-reported its shape: `targets` is the
    /// number of (frequency, SF, bandwidth) combinations the loop walks, and
    /// `quiet_hz` the baseline it rests on between them.
    ///
    /// Idempotent on purpose: the loop may call this at the top of every
    /// iteration, so the first start stamp wins and rows accumulated so far
    /// are kept — re-reporting the shape must not read as a new survey and
    /// cannot wipe the table.
    pub fn survey_start(&self, targets: usize, quiet_hz: u32) {
        let mut st = self.survey_state.lock().unwrap_or_else(|p| p.into_inner());
        if st.started.is_none() {
            st.started = Some(unix_now());
        }
        st.targets = targets;
        st.quiet_hz = quiet_hz;
    }

    /// One visit of the survey loop to one (frequency, SF, bandwidth,
    /// airframe) combination. The row is found or pushed keyed by the whole
    /// tuple, so the same frequency under two bandwidths is two rows, not one.
    ///
    /// `visits` counts every visit, hit or not; a hit bumps `hits`, stamps
    /// first/last and records the level the frame was heard at. An `outcome`
    /// is the decode attempt's verdict and goes to its own counter: a hit
    /// that failed its CRC is still a hit (something was on the air), which
    /// is why the two counters exist side by side. A miss is not nothing
    /// either — `Timeout` says the listen ran and demodulated nothing, which
    /// is the row's evidence for "this run sampled it and heard nothing".
    #[allow(
        clippy::too_many_arguments,
        reason = "the visit's signature is the loop's one call per combination; every \
         argument is a distinct fact about the visit"
    )]
    pub fn note_survey_visit(
        &self,
        freq_hz: u32,
        sf: u8,
        bw_khz: u32,
        kind: &str,
        hit: bool,
        rssi_dbm: Option<i16>,
        outcome: Option<SurveyHitOutcome>,
    ) {
        let mut st = self.survey_state.lock().unwrap_or_else(|p| p.into_inner());
        let row =
            match st.rows.iter_mut().find(|r| {
                r.freq_hz == freq_hz && r.sf == sf && r.bw_khz == bw_khz && r.kind == kind
            }) {
                Some(row) => row,
                None => {
                    st.rows.push(SurveyRow {
                        freq_hz,
                        sf,
                        bw_khz,
                        kind: kind.to_string(),
                        visits: 0,
                        hits: 0,
                        decoded: 0,
                        crc_err: 0,
                        hdr_err: 0,
                        timeouts: 0,
                        first_hit: None,
                        last_hit: None,
                        last_rssi_dbm: None,
                    });
                    st.rows.last_mut().expect("row was just pushed")
                }
            };
        row.visits += 1;
        if hit {
            row.hits += 1;
            let ms = unix_now_ms();
            if row.first_hit.is_none() {
                row.first_hit = Some(ms);
            }
            row.last_hit = Some(ms);
            // The last hit's level — `None` when that hit carried no
            // measurement, stated rather than carried over from the hit
            // before it.
            row.last_rssi_dbm = rssi_dbm;
        }
        if let Some(outcome) = outcome {
            match outcome {
                SurveyHitOutcome::Decoded => row.decoded += 1,
                SurveyHitOutcome::CrcErr => row.crc_err += 1,
                SurveyHitOutcome::HdrErr => row.hdr_err += 1,
                SurveyHitOutcome::Timeout => row.timeouts += 1,
            }
        }
    }

    /// The survey read: phase ("idle" until the loop starts the run, then
    /// "scanning"), the target count, and the rows in first-visit order.
    /// `note` repeats the honesty caveat in every answer, so a page can carry
    /// it without keeping its own copy of the rule.
    pub fn survey_view(&self) -> SurveyView {
        let st = self.survey_state.lock().unwrap_or_else(|p| p.into_inner());
        SurveyView {
            started: st.started,
            phase: if st.started.is_some() {
                "scanning"
            } else {
                "idle"
            }
            .to_string(),
            targets: st.targets,
            quiet_hz: st.quiet_hz,
            rows: st.rows.clone(),
            note: SURVEY_NOTE.to_string(),
            mode: self.mode_name().to_string(),
            can_start: self.can_start.load(Ordering::Relaxed),
            resumes: crate::restart::resume_mode(),
            until: crate::restart::scan_until(),
        }
    }

    /// Loads a previous run's survey rows into this one's table. The survey
    /// accumulates across bounded restarts, so `flush_state` carries the rows
    /// and this puts them back — find-or-push by the same (freq, sf, bw,
    /// kind) key `note_survey_visit` uses, replacing a fresh run's empty row
    /// with the file's counters.
    pub fn restore_survey(&self, rows: Vec<SurveyRow>) {
        let mut st = self.survey_state.lock().unwrap_or_else(|p| p.into_inner());
        for r in rows {
            match st.rows.iter_mut().find(|x| {
                x.freq_hz == r.freq_hz && x.sf == r.sf && x.bw_khz == r.bw_khz && x.kind == r.kind
            }) {
                Some(x) => *x = r,
                None => st.rows.push(r),
            }
        }
    }

    /// Record the analyzer plan at startup. Re-reporting the same plan is
    /// idempotent and does not erase samples already delivered to a client.
    /// A new process also has no in-progress snapshot to carry forward.
    pub fn spectrum_start(&self, plan: crate::config::SpectrumConf) {
        let mut state = self
            .spectrum_state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        state.plan = Some(plan);
        state.current = None;
    }

    /// Append one completed sweep, assign its monotonic cursor, and fan it out
    /// without blocking the radio thread. The ring is bounded by the plan's
    /// history, with the module cap as a hard ceiling. Partial snapshots use
    /// [`Shared::push_spectrum_partial`] instead, so they cannot evict history
    /// or advance its cursor.
    pub fn push_spectrum(&self, mut sweep: crate::spectrum::SpectrumSweep) -> u64 {
        if sweep.partial {
            self.push_spectrum_partial(sweep);
            return 0;
        }
        if sweep.ts_ms == 0 {
            sweep.ts_ms = unix_now_ms();
        }
        sweep.seq = self.spectrum_events.fetch_add(1, Ordering::Relaxed) + 1;
        let seq = sweep.seq;
        let capacity = self
            .spectrum_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .plan
            .as_ref()
            .map(|p| {
                if sweep.method == "spectral-scan" {
                    p.experimental_history
                        .clamp(16, crate::spectrum::EXPERIMENTAL_SPECTRUM_CAP)
                } else {
                    p.history.clamp(16, crate::spectrum::SPECTRUM_CAP)
                }
            })
            .unwrap_or(crate::spectrum::SPECTRUM_CAP);
        {
            let mut state = self
                .spectrum_state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if state.current.as_ref().is_some_and(|current| {
                current.sweep_id == sweep.sweep_id && current.method == sweep.method
            }) {
                state.current = None;
            }
            while state.sweeps.len() >= capacity {
                state.sweeps.pop_front();
            }
            state.sweeps.push_back(sweep.clone());
        }
        if let Some(tx) = self.spectrum_live.get() {
            let _ = tx.send(sweep);
        }
        seq
    }

    /// Publish the latest bin-by-bin snapshot without adding it to the
    /// completed-sweep ring. Its `seq` is deliberately zero: completed-sweep
    /// cursors remain contiguous even while a sweep is being measured.
    pub fn push_spectrum_partial(&self, mut sweep: crate::spectrum::SpectrumSweep) {
        sweep.seq = 0;
        sweep.partial = true;
        if sweep.ts_ms == 0 {
            sweep.ts_ms = unix_now_ms();
        }
        self.spectrum_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .current = Some(sweep.clone());
        if let Some(tx) = self.spectrum_live.get() {
            let _ = tx.send(sweep);
        }
    }

    /// Sweeps after `since`, or the newest `n` when no cursor was supplied.
    /// `(rows, page_cursor, truncated)`; a wrapped ring is never hidden.
    ///
    /// A cursor page is oldest-first and takes at most `n` rows. Its cursor is
    /// the last row returned (or `since` when the page is empty), never the
    /// ring's newest row: advancing past unread rows would skip them on the
    /// next request. A full page can be followed by another request with that
    /// cursor; a short page means the reader is caught up. The no-cursor form
    /// is the initial display snapshot and returns the newest page.
    pub fn spectrum_rows(
        &self,
        since: Option<u64>,
        n: usize,
    ) -> (Vec<crate::spectrum::SpectrumSweep>, u64, bool) {
        let state = self
            .spectrum_state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let oldest = state.sweeps.front().map(|s| s.seq).unwrap_or(0);
        let newest = state.sweeps.back().map(|s| s.seq).unwrap_or(0);
        let page_cap = state
            .plan
            .as_ref()
            .map(|p| {
                if p.method == "spectral-scan" {
                    crate::spectrum::EXPERIMENTAL_SPECTRUM_CAP
                } else {
                    crate::spectrum::SPECTRUM_CAP
                }
            })
            .unwrap_or(crate::spectrum::SPECTRUM_CAP);
        let n = n.clamp(1, page_cap);
        let rows: Vec<_> = match since {
            Some(cursor) => state
                .sweeps
                .iter()
                .filter(|s| s.seq > cursor)
                .take(n)
                .cloned()
                .collect(),
            None => {
                let all: Vec<_> = state.sweeps.iter().cloned().collect();
                let skip = all.len().saturating_sub(n);
                all.into_iter().skip(skip).collect()
            }
        };
        let page_cursor = match since {
            Some(cursor) => rows.last().map(|s| s.seq).unwrap_or(cursor),
            None => newest,
        };
        let truncated = since.is_some_and(|cursor| cursor.saturating_add(1) < oldest);
        (rows, page_cursor, truncated)
    }

    pub fn spectrum_view(&self) -> crate::spectrum::SpectrumView {
        let state = self
            .spectrum_state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let cursor = state.sweeps.back().map(|s| s.seq).unwrap_or(0);
        crate::spectrum::SpectrumView {
            instance: self.spectrum_instance,
            active: self.is_spectrum(),
            mode: self.mode_name().to_string(),
            plan: state.plan.clone().unwrap_or_default(),
            current: state.current.clone(),
            sweeps: state.sweeps.iter().cloned().collect(),
            cursor,
            retained: state.sweeps.len(),
            capacity: state
                .plan
                .as_ref()
                .map(|p| {
                    if p.method == "spectral-scan" {
                        p.experimental_history
                            .clamp(16, crate::spectrum::EXPERIMENTAL_SPECTRUM_CAP)
                    } else {
                        p.history.clamp(16, crate::spectrum::SPECTRUM_CAP)
                    }
                })
                .unwrap_or(crate::spectrum::SPECTRUM_CAP),
            truncated: false,
            note: SPECTRUM_NOTE.to_string(),
        }
    }

    pub fn attach_spectrum_live(
        &self,
        capacity: usize,
    ) -> Result<tokio::sync::broadcast::Receiver<crate::spectrum::SpectrumSweep>, ()> {
        let tx = tokio::sync::broadcast::Sender::new(capacity.max(1));
        if self.spectrum_live.set(tx.clone()).is_err() {
            return Err(());
        }
        Ok(tx.subscribe())
    }

    pub fn subscribe_spectrum(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<crate::spectrum::SpectrumSweep>> {
        self.spectrum_live.get().map(|tx| tx.subscribe())
    }

    /// Events with `seq > since`, oldest first, at most `n` — the cursor a
    /// poller or a reconnecting websocket uses to catch up after a gap. The
    /// ring may have wrapped past `since`; `truncated` says so instead of
    /// letting the client believe it received a contiguous stream.
    pub fn events_after(&self, since: u64, n: usize, kind: Option<&str>) -> (Vec<LogEvent>, bool) {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let oldest = log.front().map(|e| e.seq).unwrap_or(0);
        let rows: Vec<LogEvent> = log
            .iter()
            .filter(|e| e.seq > since && kind.is_none_or(|k| e.kind == k))
            .take(n)
            .cloned()
            .collect();
        let truncated = since + 1 < oldest;
        (rows, truncated)
    }

    pub fn push_tx(&self, kind: &str, line: &str) {
        self.push(kind, line);
    }

    pub fn set_stats(&self, s: StatsView) {
        *self.stats.lock().unwrap_or_else(|p| p.into_inner()) = s.clone();
        // The metrics ring reads the same cumulative counters the API already
        // serves; the previous sample is what turns them into per-minute
        // deltas. Slots carry their own RX/TX counts, duty carries airtime.
        let slots = self.slots();
        let (used_ms, _) = self.duty_total();
        self.metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sample(unix_now(), &s, &slots, used_ms);
    }

    pub fn stats(&self) -> StatsView {
        self.stats.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_slots(&self, rows: Vec<SlotRow>) {
        *self.slots.lock().unwrap_or_else(|p| p.into_inner()) = rows;
    }

    pub fn slots(&self) -> Vec<SlotRow> {
        self.slots.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    // --- channel condition: the scan loop writes these, the API reads them ---

    /// Publish the receive mechanism the loop is running
    /// ([`SCAN_MODE_DWELL`] / [`SCAN_MODE_CAD`]).
    pub fn set_scan_mode(&self, mode: &str) {
        *self.scan_mode.lock().unwrap_or_else(|p| p.into_inner()) = mode.to_string();
    }

    pub fn scan_mode(&self) -> String {
        self.scan_mode
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// One `GetRssiInst` read on one slot. `None` is a read that failed; the
    /// accumulator also rejects a reading outside the plausible band, and counts
    /// both, so an unimplemented opcode becomes a stated absence.
    pub fn note_noise(&self, slot: usize, read: Option<i16>) {
        let mut rows = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        cond_row(&mut rows, slot).note_noise(read);
    }

    /// The loop reached the floor window for `slot` and the chip said it was not
    /// in RX, so no read was issued. See [`ChannelCondition::note_noise_skipped`].
    pub fn note_noise_skipped(&self, slot: usize) {
        let mut rows = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        cond_row(&mut rows, slot).note_noise_skipped();
    }

    /// One frame this slot heard, with the airtime the duty budget already
    /// charged for it (so "how busy was the air" and "how much duty did this cost"
    /// are the same number measured twice, not two models).
    pub fn note_frame(&self, slot: usize, at: Stamp, rssi: Option<i8>, airtime_ms: u64) {
        let mut rows = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        cond_row(&mut rows, slot).note_frame(at, rssi, airtime_ms);
    }

    /// This slot spent `ms` being watched: armed in RX under a dwell scan, or
    /// CAD-probing (or in RX after a hit) under a CAD one.
    pub fn note_watch(&self, slot: usize, ms: u64) {
        let mut rows = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        cond_row(&mut rows, slot).note_watch(ms);
    }

    /// One frame this slot put on air, for the channel-utilization numerator.
    /// The duty budget already measured this airtime; this is the same value
    /// asked a second way, not a second model.
    pub fn note_tx(&self, slot: usize, airtime_ms: u64) {
        let mut rows = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        cond_row(&mut rows, slot).note_tx(airtime_ms);
    }

    /// One CAD probe on this slot, and whether it found a preamble.
    pub fn note_cad(&self, slot: usize, busy: bool) {
        let mut rows = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        cond_row(&mut rows, slot).note_cad(busy);
    }

    /// One CAD visit on this slot whose command never produced `CAD_DONE`
    /// within the visit's budget. Not a probe — the visit measured nothing —
    /// so it joins neither the probe nor the busy tally, and it is not a false
    /// alarm: a late CAD is no verdict at all. See
    /// [`ChannelCondition::note_cad_late`].
    pub fn note_cad_late(&self, slot: usize) {
        let mut rows = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        cond_row(&mut rows, slot).note_cad_late();
    }

    /// One CAD detection on this slot whose probe window closed with no
    /// header; `pre` is the `PREAMBLE_DETECTED` bit the chip latched. See
    /// [`ChannelCondition::note_cad_false`].
    pub fn note_cad_false(&self, slot: usize, pre: bool) {
        let mut rows = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        cond_row(&mut rows, slot).note_cad_false(pre);
    }

    /// The oldest unix second any condition ring still holds, or `None` when no
    /// slot has been noted at all. `/api/metrics` publishes it so a chart can say
    /// "the floor series starts here" instead of drawing `null` across nine hours
    /// and leaving the reader to guess whether the band was quiet or the daemon
    /// was deaf.
    pub fn condition_oldest_epoch(&self) -> Option<u64> {
        self.conditions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter_map(|c| c.oldest_epoch())
            .min()
    }

    /// The channel-condition read: one row per slot in plan order, over the last
    /// `window_s` seconds (clamped to [`COND_MAX_WINDOW_S`], with the answer
    /// stating the width it used).
    pub fn condition_view(&self, window_s: u32) -> ConditionView {
        let window = window_s.clamp(1, COND_MAX_WINDOW_S);
        let now = unix_now();
        let mode = self.scan_mode();
        let cad = mode == SCAN_MODE_CAD;
        let empty = ChannelCondition::default();
        // Slots first, conditions second — the order every other reader uses, so
        // a future method cannot invert it and deadlock the scan loop.
        let slots = self.slots();
        let conds = self.conditions.lock().unwrap_or_else(|p| p.into_inner());
        let rows = slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let c = conds.get(i).unwrap_or(&empty);
                let one = c.view_plan(now, window, cad, s.bw_khz, slots.len() > 1);
                ConditionSlot {
                    slot: s.name.clone(),
                    protocol: s.protocol.clone(),
                    freq_hz: s.freq_hz,
                    noise: one.noise,
                    cadence: one.cadence,
                    usage: one.usage,
                }
            })
            .collect();
        ConditionView {
            now,
            window_s: window,
            scan_mode: mode,
            slots: rows,
        }
    }

    /// The two scheduled identity frames this run puts on air. The engine sets
    /// this at startup and again after every send, because the countdown the
    /// operator reads is the timer, not a guess.
    pub fn set_identity(&self, view: IdentityView) {
        *self.identity.lock().unwrap_or_else(|p| p.into_inner()) = view;
    }

    pub fn identity(&self) -> IdentityView {
        self.identity
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Record what one airframe's publisher thread just observed. Written by
    /// that thread at each state change it actually sees — and once by the scan
    /// loop for the cases where there is no thread at all (`[mqtt]` absent, a
    /// credential missing from both the environment and the file, or a plan with
    /// no slot of that airframe). A reader never infers it. The bus is per
    /// airframe, so the two sessions write two rows and never one.
    pub fn set_bus(&self, air: BusAir, view: BusView) {
        let slot = self.bus_slot(air);
        *slot.lock().unwrap_or_else(|p| p.into_inner()) = view;
    }

    /// One airframe's bus state, with `publishes` filled from the per-airframe
    /// counter rather than the stored row: the publisher writes a row when its
    /// *connection* changes and bumps a counter on every PUBLISH, so a row read
    /// here is current about the socket as of the last change and exact about
    /// the count.
    pub fn bus(&self, air: BusAir) -> BusView {
        let mut view = self
            .bus_slot(air)
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        view.publishes = self.bus_publishes(air).load(Ordering::Relaxed);
        view
    }

    /// Both airframes' rows, in the fixed order the API serves them.
    pub fn bus_all(&self) -> BTreeMap<BusAir, BusView> {
        BusAir::ALL
            .into_iter()
            .map(|air| (air, self.bus(air)))
            .collect()
    }

    /// One more PUBLISH written. Called on the publisher's own thread on the
    /// success path only — a publish that failed is not a publish.
    pub fn note_bus_publish(&self, air: BusAir) {
        self.bus_publishes(air).fetch_add(1, Ordering::Relaxed);
    }

    fn bus_slot(&self, air: BusAir) -> &Mutex<BusView> {
        match air {
            BusAir::Meshtastic => &self.bus_mt,
            BusAir::Meshcore => &self.bus_mc,
        }
    }

    fn bus_publishes(&self, air: BusAir) -> &AtomicU64 {
        match air {
            BusAir::Meshtastic => &self.bus_publishes_mt,
            BusAir::Meshcore => &self.bus_publishes_mc,
        }
    }

    pub fn set_neighbours(&self, rows: Vec<crate::neighbours::NodeRow>) {
        *self.neighbours.lock().unwrap_or_else(|p| p.into_inner()) = rows;
    }

    pub fn neighbours(&self) -> Vec<crate::neighbours::NodeRow> {
        self.neighbours
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn set_relays(&self, rows: Vec<crate::neighbours::RelayView>) {
        *self.relays.lock().unwrap_or_else(|p| p.into_inner()) = rows;
    }

    pub fn relays(&self) -> Vec<crate::neighbours::RelayView> {
        self.relays
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Resolve a snoop cursor a neighbour row named into the packet it points at,
    /// or `None` when this run can no longer produce that frame.
    ///
    /// The table stores cursors; the ring holds frames, and the ring is neither
    /// persisted nor infinite. Every read that wants to offer the packet a name
    /// came from goes through here, so a number is only ever answered once it has
    /// been looked up in the ring that exists **now** — a cursor that has aged out
    /// gives `null` instead of a link to somebody else's frame.
    pub fn packet_cursor_for(&self, seq: u64) -> Option<PacketRef> {
        let ring = self.snoop.lock().unwrap_or_else(|p| p.into_inner());
        ring.iter().find(|e| e.seq == seq).map(|e| PacketRef {
            seq: e.seq,
            ts: e.ts,
            protocol: e.protocol.clone(),
            kind: e.kind.clone(),
            slot: e.slot.clone(),
            decoded: e.decoded,
        })
    }

    /// Radio-wide TX airtime: used / budget, ms.
    pub fn set_duty_total(&self, used_ms: u64, budget_ms: u64) {
        *self.duty_total.lock().unwrap_or_else(|p| p.into_inner()) = (used_ms, budget_ms);
    }

    pub fn duty_total(&self) -> (u64, u64) {
        *self.duty_total.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Monotonic count of events ever pushed: lets a caller ask for
    /// "everything since I last looked" even after the ring wraps.
    ///
    /// This is a **cursor**, not a gauge of the current run: `restore_log`
    /// deliberately carries it across a restart so a client's `since=` read
    /// stays valid (a run that restarted the numbering at 1 would make every
    /// such poll silently wrong). A page that wants "what has this process
    /// logged" must read [`Self::events_this_run`], not subtract from this.
    pub fn event_count(&self) -> u64 {
        self.events.load(Ordering::Relaxed)
    }

    /// Events **this process** has pushed: the cursor minus the value it was
    /// restored to. The two are the same number only when no state file was
    /// loaded, and a card captioned "this run" that prints the cursor instead
    /// reports a run's whole lineage — the bench's first version of this card
    /// showed 54 182 next to a run that had heard 977 frames, because 51 900
    /// of those lines belonged to every run that had written that state file.
    pub fn events_this_run(&self) -> u64 {
        self.events
            .load(Ordering::Relaxed)
            .saturating_sub(self.restored.load(Ordering::Relaxed))
    }

    /// Rows the event ring is holding right now (at most [`LOG_CAP`]). This is
    /// **not** [`Self::event_count`]: a run that has logged 40 000 lines still
    /// retains 200, and a gauge that reported the cursor would tell a reader it
    /// could still ask for history the daemon evicted hours ago.
    pub fn events_retained(&self) -> usize {
        self.log.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// Last `n` events, oldest first.
    pub fn log_tail(&self, n: usize) -> Vec<LogEvent> {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let skip = log.len().saturating_sub(n);
        log.iter().skip(skip).cloned().collect()
    }

    /// Last `n` events, oldest first (for state persistence).
    pub fn log_snapshot(&self, n: usize) -> Vec<LogEvent> {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        log.iter()
            .rev()
            .take(n)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    /// Suppress the engine's own `println!`: the offline replay harness
    /// prints the captured lines itself, so nothing appears twice.
    pub fn set_quiet(&self, quiet: bool) {
        self.quiet.store(quiet, Ordering::Relaxed);
    }

    pub fn is_quiet(&self) -> bool {
        self.quiet.load(Ordering::Relaxed)
    }

    pub fn park_tx(&self, req: TxRequest) {
        *self.tx_req.lock().unwrap_or_else(|p| p.into_inner()) = Some(req);
    }

    pub fn take_tx(&self) -> Option<TxRequest> {
        self.tx_req.lock().unwrap_or_else(|p| p.into_inner()).take()
    }

    /// Park an **on-demand identity advert**: the operator's `POST /api/advert`
    /// asks for the scheduled frame *now* instead of at its next timer.
    ///
    /// It is a parked request, not a function call, for the same reason `send`
    /// and `shutdown` are: the scan loop owns the radio, and an advert must leave
    /// through `engine::emit_frame` — standby → frequency → parameters (fact 32)
    /// — which only the loop can do. `value` is `"meshcore"`, `"meshtastic"` or
    /// `"both"`; the loop resolves which schedulers it has and refuses the ones
    /// it does not.
    pub fn park_advert(&self, which: &str) {
        self.park_advert_mode(which, false);
    }

    /// Park the zero-hop (local) variant: firmware's `advert.zerohop`.
    pub fn park_local_advert(&self, which: &str) {
        self.park_advert_mode(which, true);
    }

    fn park_advert_mode(&self, which: &str, local: bool) {
        *self.advert_req.lock().unwrap_or_else(|p| p.into_inner()) = Some(AdvertRequest {
            which: which.to_string(),
            local,
        });
    }

    /// Consume the parked advert request, if any. One shot: an advert that is
    /// asked for twice is two frames only if it is asked twice.
    pub fn take_advert(&self) -> Option<AdvertRequest> {
        self.advert_req
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// What this run can send right now, for the refusal that a `POST /api/advert`
    /// of the other protocol earns. Derived from the identity view so a page that
    /// has one table off is not sent a request the loop would drop.
    pub fn advert_sides(&self) -> (bool, bool) {
        let v = self.identity();
        (v.meshtastic.armed, v.meshcore.armed)
    }

    /// Record why each identity protocol has nothing armed (see the field).
    /// Pushed by the scan loop at startup; every config change re-execs the
    /// run, so this cannot go stale within one.
    pub fn note_identity_dormant(&self, meshtastic: Option<String>, meshcore: Option<String>) {
        *self
            .identity_dormant
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = (meshtastic, meshcore);
    }

    /// The dormant identities recorded at startup: `(meshtastic, meshcore)`.
    pub fn identity_dormant(&self) -> (Option<String>, Option<String>) {
        self.identity_dormant
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// What the TX form offers. Called once by the scan loop after it has built
    /// its keyrings, so a row here is a row the loop can actually sign with —
    /// not a table parsed back out of the config file.
    pub fn note_tx_channels(&self, rows: Vec<ArmedChannel>) {
        *self.tx_channels.lock().unwrap_or_else(|p| p.into_inner()) = rows;
    }

    pub fn tx_channels(&self) -> Vec<ArmedChannel> {
        self.tx_channels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Wall-clock milliseconds since the epoch — [`unix_now`] one step finer, for
/// timestamps a whole second would collapse: survey visits burst inside one
/// wall-clock second, and a seconds stamp would hide that.
pub(crate) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Bind localhost and serve in a background thread.
pub fn start(port: u16, shared: Arc<Shared>) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("binding companion socket 127.0.0.1:{port}"))?;
    println!("companion socket: 127.0.0.1:{port} (newline-JSON)");
    std::thread::spawn(move || {
        if let Err(e) = spawn_on(listener, shared) {
            eprintln!("companion socket stopped: {e}");
        }
    });
    Ok(())
}

/// Serve on an existing listener (testable: ephemeral port).
pub fn spawn_on(listener: TcpListener, shared: Arc<Shared>) -> Result<()> {
    loop {
        let Ok((stream, _)) = listener.accept() else {
            continue;
        };
        let shared = shared.clone();
        thread::spawn(move || serve_stream(stream, shared));
    }
}

/// Serve one connection; each request is one JSON line, one reply line.
fn serve_stream(stream: TcpStream, shared: Arc<Shared>) {
    let mut reader = BufReader::new(stream.try_clone().expect("stream clone"));
    let mut writer = stream;
    loop {
        let mut line = String::new();
        let Ok(0..) = reader.read_line(&mut line) else {
            break;
        };
        if line.is_empty() || line.trim() == "quit" {
            break;
        }
        let req: Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(
                    writer,
                    "{}",
                    json!({"ok": false, "error": format!("bad json: {e}")})
                );
                continue;
            }
        };
        let resp = dispatch(&shared, req);
        let _ = writeln!(writer, "{resp}");
    }
}

/// The scan window a `scan/start` request gets when it names no duration, and
/// the longest one the API will accept. Minutes because that is how a person
/// picks a scan; the ceiling is what stops a mistyped `9999` from parking a
/// repeater for a week — a longer survey is a CLI run with `--seconds`.
const DEFAULT_SCAN_MINUTES: u64 = 15;
const MAX_SCAN_MINUTES: u64 = 1440;

/// One airframe's `not_armed` sentence: the state this run is actually in,
/// and the remedy that matches it. An identity that is **enabled but dormant**
/// (no slot carries it) must not be told "enable the table and restart" — that
/// is the wrong thing to do for something the file already enables, and it is
/// what the operator's 2026-12-20 report hit: the row was enabled, no slot
/// carried it, and the refusal advised a restart that would change nothing.
/// `other` names the armed airframe, for the one hint that is always true.
fn advert_unarmed_reason(
    kind: &str,
    table: &str,
    dormant: Option<String>,
    other: Option<&str>,
) -> String {
    match dormant {
        Some(id) => format!(
            "The {kind} identity {id:?} is enabled but no slot carries it — a dormant \
             identity cannot transmit; assign it on /slots."
        ),
        None => {
            let alt = other
                .map(|o| format!(", or choose {o}"))
                .unwrap_or_default();
            format!("No {kind} broadcast is active in this run. Enable {table} and restart{alt}.")
        }
    }
}

/// Pure request dispatch (unit-testable without hardware).
pub fn dispatch(shared: &Shared, req: Value) -> Value {
    let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
    match cmd {
        "ping" => {
            json!({"ok": true, "data": {"pong": true, "uptime_s": unix_now().saturating_sub(shared.started)}})
        }
        "status" => {
            let (duty_used_ms, duty_budget_ms) = shared.duty_total();
            json!({
                "ok": true,
                "data": {
                    "version": crate::buildinfo::VERSION,
                    // The build's own facts, baked in at compile time: the
                    // commit this binary was built from, and the release tag
                    // when that commit is tagged. `null` is unknown, never
                    // "none" — a container build with no stamp recorded says
                    // so here instead of guessing (see `buildinfo`).
                    "commit": crate::buildinfo::commit(),
                    "commit_full": crate::buildinfo::commit_full(),
                    "tag": crate::buildinfo::tag(),
                    "built_epoch": crate::buildinfo::built_epoch(),
                    "libs": crate::buildinfo::libs_view(),
                    // The clock every countdown on a page is measured against. The
                    // daemon's `next_epoch` values are Unix seconds and a browser's
                    // clock is not guaranteed to agree with this host's, so a
                    // countdown has to be `next_epoch - now`, never
                    // `next_epoch - Date.now()/1000`.
                    "now": crate::state::unix_now(),
                    "radio": shared.radio,
                    // One string for the mode, beside the two flags that
                    // already answered it. A page that reads `monitor` alone
                    // cannot tell a relay run from a survey mid-switch; and a
                    // field that is absent (not `false`) reads as "no answer"
                    // in a dashboard that has to say what the run is doing.
                    "mode": shared.mode_name(),
                    "monitor": shared.is_monitor(),
                    "survey": shared.is_survey(),
                    "spectrum": shared.is_spectrum(),
                    "started": shared.started,
                    "events": shared.event_count(),
                    // What **this process** has logged. `events` above is the
                    // cursor, and the two differ by whatever a state file
                    // carried in: a bench whose card claimed "54 182 captured
                    // this run" had itself heard 977 frames and inherited the
                    // rest from every earlier run's tail.
                    "events_this_run": shared.events_this_run(),
                    "stats": shared.stats(),
                    "slots": shared.slots(),
                    "identity": shared.identity(),
                    // The transport's own state, pushed by the scan loop:
                    // `up` or `lost`, with the reason and what the loop is
                    // doing about it. A daemon whose adapter was unplugged
                    // must not look connected — this is the fact every
                    // surface (run card, dashboard, bus) reads it from.
                    "radio_link": shared.radio_link(),
                    // One object per airframe: the bus is per airframe, so a
                    // single "mqtt" row cannot answer for two trees.
                    "mqtt": shared.bus_all(),
                    // The file and this process. `pending: true` is "an edit is
                    // written and this run has not loaded it" — from a dashboard
                    // write or from `vi config.toml`, which no route ever saw.
                    // `null` is not "no": it means there is no file to compare
                    // (a run not started from one, or a file unreadable right
                    // now), and the run cannot honestly claim to match it.
                    "config": {
                        "path": shared.config_path(),
                        "pending": shared.config_pending(),
                    },
                    "duty": {
                        "used_ms": duty_used_ms,
                        "budget_ms": duty_budget_ms,
                    },
                }
            })
        }
        "packets" => {
            let n = req.get("n").and_then(Value::as_u64).unwrap_or(20) as usize;
            let kind = req.get("kind").and_then(Value::as_str);
            // Two ways to read the ring: newest-first (a human asking "what just
            // happened"), or by cursor (a poller/stream that must not miss or
            // double-count an event across a wrap).
            if let Some(since) = req.get("since").and_then(Value::as_u64) {
                let (events, truncated) = shared.events_after(since, n, kind);
                let cursor = events.last().map(|e| e.seq).unwrap_or(since);
                return json!({"ok": true, "data": {"events": events, "cursor": cursor, "truncated": truncated}});
            }
            let log = shared.log.lock().unwrap_or_else(|p| p.into_inner());
            let events: Vec<_> = log
                .iter()
                .rev()
                .filter(|e| kind.is_none_or(|k| e.kind == k))
                .take(n)
                .cloned()
                .collect();
            // `cursor` even without `since`: a dashboard's first call is
            // "give me the last page", and the number it needs from that page
            // is where to start the live stream without a gap or a repeat.
            json!({"ok": true, "data": {"events": events, "cursor": shared.event_count()}})
        }
        "nodes" => {
            // The rows are the scan loop's merged table, already newest-first and
            // already resolved (names, hardware, the relay bytes seen in front of
            // each node). This only selects, sizes and links.
            let n = req.get("n").and_then(Value::as_u64).unwrap_or(200) as usize;
            let all = shared.neighbours();
            let direct = match req.get("direct_only") {
                Some(Value::Bool(b)) => {
                    crate::neighbours::Direct::from_query(if *b { "1" } else { "0" })
                        .unwrap_or_default()
                }
                Some(Value::String(s)) => {
                    crate::neighbours::Direct::from_query(s).unwrap_or_default()
                }
                _ => crate::neighbours::Direct::All,
            };
            // The second axis: which airframe's rows. Same rule shape as
            // `direct_only` — an unrecognised spelling stays `None` and the HTTP
            // layer answers 400 before dispatch (a companion-socket caller gets
            // the unfiltered default, which is the shape it asked for).
            let airframe = match req.get("protocol") {
                Some(Value::String(s)) => crate::neighbours::Airframe::from_query(s),
                Some(Value::Bool(_)) | Some(Value::Number(_)) => None,
                _ => Some(crate::neighbours::Airframe::All),
            };
            let want = airframe.unwrap_or_default();
            // Matched first, then cut to `n`: `total` and `truncated` answer
            // "how many rows does this rule match", and a count taken after the
            // `take` could only ever say the list was complete.
            let matched: Vec<_> = all
                .iter()
                .filter(|r| direct.matches(&r.base) && want.matches(&r.base))
                .collect();
            let rows: Vec<_> = matched.iter().take(n).copied().collect();
            let nodes: Vec<Value> = rows
                .iter()
                .map(|r| {
                    let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
                    if let Some(o) = v.as_object_mut() {
                        // Two links, both resolved against the ring that exists
                        // *now*: the frame a node's name arrived in, and the last
                        // frame heard from it. A cursor the ring has evicted (or
                        // that came from a previous process) answers null, so the
                        // page cannot offer a packet that no longer exists.
                        o.insert(
                            "name_packet".into(),
                            json!(r.extra.name_seq.and_then(|s| shared.packet_cursor_for(s))),
                        );
                        o.insert(
                            "last_packet".into(),
                            json!(r.extra.last_seq.and_then(|s| shared.packet_cursor_for(s))),
                        );
                        // A position in **degrees**, which is what a map plots. The
                        // stored `lat_e6`/`lon_e6` are also in the row — they are
                        // what the state file holds — but every consumer that
                        // divided by 1e6 itself was one unit away from a marker
                        // 100 000× off the coast. `null` is "this node has never
                        // told us where it is", and `/map` lists such nodes instead
                        // of drawing them: `Some(0.0)` would be a node in the sea.
                        o.insert("lat".into(), json!(r.base.lat_deg()));
                        o.insert("lon".into(), json!(r.base.lon_deg()));
                        // The frame the position arrived in, resolved like the two
                        // links above: the map's "open that advert" is either a real
                        // packet in the ring or `null`.
                        o.insert(
                            "pos_packet".into(),
                            json!(r.extra.pos_seq.and_then(|s| shared.packet_cursor_for(s))),
                        );
                    }
                    v
                })
                .collect();
            // The relay table moves with the same filter as the rows. A relay
            // byte is one protocol's addressing (fact 29), and the operator's
            // "I select MeshCore and I see Meshtastic" was exactly this table:
            // one MeshCore node above thirty Meshtastic relays, which reads as a
            // filter that does not work rather than a second, unfiltered table.
            let relays: Vec<Value> = shared
                .relays()
                .into_iter()
                .filter(|r| want.matches_protocol(&r.protocol))
                .filter_map(|r| serde_json::to_value(r).ok())
                .collect();
            let mut data = json!({
                "count": nodes.len(),
                // Rows matched by the filter, before `n`; `known` is the whole
                // table, so a filtered read can say "5 of 137 heard directly".
                "total": matched.len(),
                "known": all.len(),
                "direct_rule": direct_rule(&direct),
                // The airframe the rows were filtered to, and the whole table's
                // split by airframe — a breakdown the page can print without
                // counting rows the `n` cap already cut.
                "airframe": airframe.unwrap_or_default().as_str(),
                "airframe_rule": airframe_rule(airframe),
                "by_airframe": {
                    "meshtastic": all.iter().filter(|r| r.base.proto == crate::neighbours::PROTO_MT).count(),
                    "meshcore": all.iter().filter(|r| r.base.proto == crate::neighbours::PROTO_MC).count(),
                },
                "truncated": matched.len() > nodes.len(),
                "nodes": nodes,
                "relays": relays,
            });
            if relays.is_empty() {
                // An empty relay table is a fact about this air, not a gap: it
                // means nothing has been repeated in front of us since the run
                // started, which is what the page says rather than a blank table.
                // Under a protocol filter it also names which protocol it looked
                // at, or a narrowed read looks like a quiet air.
                data["relays_note"] = json!(match want {
                    crate::neighbours::Airframe::All =>
                        "no packet this run has carried a relay byte: no relay has repeated it in front of this antenna yet"
                            .to_string(),
                    f => format!(
                        "no {} packet this run has carried a relay byte: no relay has repeated it in front of this antenna yet",
                        airframe_word(f)
                    ),
                });
            }
            json!({"ok": true, "data": data})
        }
        "send" => {
            if shared.is_monitor() {
                // Say no here, where the caller can see why, rather than
                // parking a request the scan loop throws away. `code` is what
                // the HTTP layer maps to a status code (409, not 400).
                return json!({"ok": false, "code": "monitor",
                              "error": "Monitor mode is receive-only: transmitting is refused"});
            }
            // Same rule for a survey run: the mode is RX-only by definition,
            // and the refusal carries its own code so a page can say which
            // mode said no.
            if shared.is_passive() {
                let mode = shared.mode_name();
                let label = if mode == "survey" {
                    "Survey"
                } else {
                    "Spectrum"
                };
                return json!({"ok": false, "code": mode,
                              "error": format!("{label} mode is receive-only: transmitting is refused")});
            }
            let text = req.get("text").and_then(Value::as_str).unwrap_or("");
            if text.is_empty() {
                return json!({"ok": false, "error": "send: text required"});
            }
            let protocol = req
                .get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("meshtastic");
            if protocol != "meshtastic" && protocol != "meshcore" {
                return json!({"ok": false, "error": format!("send: unknown protocol {protocol:?}")});
            }
            // The channel is resolved here, against what the scan loop armed,
            // for two reasons. A name the loop does not have would otherwise be
            // answered "queued" and then dropped in the loop where nobody looks;
            // and a name that exists **without a usable key** would otherwise
            // send on the protocol's default row — a frame on air under a
            // channel the caller never asked for. An empty table means the loop
            // has not reported yet (a test, a start that is still arming), and
            // then the engine's own error is the honest answer, so pass through.
            let asked = req
                .get("channel")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let armed = shared.tx_channels();
            let mut chosen: Option<ArmedChannel> = None;
            if !armed.is_empty() {
                let for_proto: Vec<&ArmedChannel> =
                    armed.iter().filter(|c| c.protocol == protocol).collect();
                if let Some(name) = asked {
                    match for_proto
                        .iter()
                        .copied()
                        .find(|c| c.name.eq_ignore_ascii_case(name))
                    {
                        Some(row) if row.key_ok => chosen = Some(row.clone()),
                        Some(row) => {
                            return json!({"ok": false, "code": "no_key", "error": format!(
                                "send: channel {:?} is configured for {protocol} but its key cannot be decoded, so the message cannot be sent with that channel",
                                row.name
                            )});
                        }
                        None => {
                            let have: Vec<&str> =
                                for_proto.iter().map(|c| c.name.as_str()).collect();
                            return json!({"ok": false, "code": "no_channel", "error": format!(
                                "send: no {protocol} channel named {name:?} is configured; this run can send on {}",
                                if have.is_empty() {
                                    "none".to_string()
                                } else {
                                    have.iter()
                                        .map(|n| format!("{n:?}"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                }
                            )});
                        }
                    }
                } else {
                    chosen = for_proto
                        .iter()
                        .copied()
                        .find(|c| c.is_default)
                        .or_else(|| for_proto.first().copied())
                        .cloned();
                }
            }
            shared.park_tx(TxRequest {
                protocol: protocol.to_string(),
                text: text.to_string(),
                channel: asked
                    .map(str::to_string)
                    .or_else(|| chosen.as_ref().map(|c| c.name.clone())),
            });
            json!({"ok": true, "data": {
                "queued": true,
                "protocol": protocol,
                // What it will be signed with, as the loop sees it. Absent when
                // the loop has not reported its rows yet, rather than a name
                // this transport guessed.
                "channel": chosen.as_ref().map(|c| c.name.clone()),
                "channel_hash": chosen.as_ref().and_then(|c| c.hash.map(|h| format!("{h:02x}"))),
            }})
        }
        "shutdown" => {
            // Answer first, then stop: a client that gets no reply cannot tell
            // a refused command from a daemon that just exited.
            shared.request_stop();
            json!({"ok": true, "data": {"stopping": true, "radio": shared.radio}})
        }
        // Send an identity advert **now**, not on its timer. The read is a
        // parked request (the scan loop owns the radio), and the answer names the
        // airframe asked for and whether this run has anything armed to send —
        // a page that gets "queued" for a table that is off would read as a
        // transmit that is not going to happen.
        "advert" => {
            if shared.is_monitor() || shared.is_passive() {
                let mode = shared.mode_name();
                return json!({"ok": false, "code": mode, "error": format!(
                    "advert: this is a {mode} run, which never transmits. Switch to relaying \
                     (POST /api/mode) and send again"
                )});
            }
            let which = req
                .get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("both")
                .to_ascii_lowercase();
            if !matches!(which.as_str(), "meshcore" | "meshtastic" | "both" | "any") {
                return json!({"ok": false, "code": "bad_protocol", "error": format!(
                    "advert: protocol must be meshcore, meshtastic or both — not {which:?}"
                )});
            }
            let local = req.get("local").and_then(Value::as_bool).unwrap_or(false);
            let (mt, mc) = shared.advert_sides();
            let (dorm_mt, dorm_mc) = shared.identity_dormant();
            let want_mt = matches!(which.as_str(), "meshtastic" | "both" | "any");
            let want_mc = matches!(which.as_str(), "meshcore" | "both" | "any");
            // Firmware's `advert.zerohop` is a MeshCore-only frame, so a
            // zero-hop request for Meshtastic is refused by name instead of
            // silently sending a flood nodeinfo.
            if local {
                if which != "meshcore" {
                    return json!({"ok": false, "code": "bad_protocol", "error":
                        "advert: local/zero-hop is MeshCore-only — send protocol \"meshcore\" with \"local\": true"});
                }
                if !mc {
                    return json!({"ok": false, "code": "not_armed", "error": advert_unarmed_reason(
                        "MeshCore advert", "[mc_advertise]", dorm_mc, None)});
                }
                shared.park_local_advert("meshcore");
                return json!({"ok": true, "data": {
                    "queued": true,
                    "protocol": "meshcore",
                    "local": true,
                    "note": "queued — the daemon sends it between receive windows",
                }});
            }
            // One sentence per airframe asked for and not armed, each naming
            // its own state and its own remedy: an identity that is enabled
            // but **dormant** (no slot carries it) is a different fact from
            // nothing enabled, and "enable [mc_advertise] and restart" is
            // wrong advice for a row the file already enables — the operator's
            // 2026-12-20 report was exactly that sentence over an enabled,
            // unassigned row. "both" against a run with neither answers both
            // reasons at once. The "or choose X" clause appears only when the
            // other airframe is armed, so the hint is always true.
            let mut reasons: Vec<String> = Vec::new();
            if want_mt && !mt {
                reasons.push(advert_unarmed_reason(
                    "Meshtastic nodeinfo",
                    "[nodeinfo]",
                    dorm_mt,
                    mc.then_some("MeshCore"),
                ));
            }
            if want_mc && !mc {
                reasons.push(advert_unarmed_reason(
                    "MeshCore advert",
                    "[mc_advertise]",
                    dorm_mc,
                    mt.then_some("Meshtastic"),
                ));
            }
            if !reasons.is_empty() {
                return json!({"ok": false, "code": "not_armed", "error": reasons.join(" ")});
            }
            shared.park_advert(&which);
            json!({"ok": true, "data": {
                "queued": true,
                "protocol": which,
                "note": "queued — the daemon sends it between receive windows",
            }})
        }

        "restart" => {
            if shared.is_fabric() {
                return json!({"ok": false, "code": "fabric", "error":
                    "this run has multiple radios: restarting the repeater process drops every radio at once. Stop the multi-radio run and start it again"});
            }
            // Parked like `send` and `shutdown`: the request itself never
            // kills the process. The engine's loop-top hook owns what happens
            // next — a cooperative exit (state flush + MQTT goodbye) and a
            // re-exec with the same argv; a `[[radios]]` fabric run refuses
            // it instead of re-execing a process that serves every radio.
            shared.park_restart(crate::restart::Target::Same);
            json!({"ok": true, "data": {
                "queued": true,
                "radio": shared.radio,
                "note": "restarting — the loop flushes state, then restarts the repeater process",
            }})
        }
        // A scan is a mode switch, and a mode switch here is a restart with a
        // different argv — which is what makes it allowed: it goes through the
        // loop's own cooperative exit instead of retuning a live run. The grid
        // comes from the config file the fresh image re-reads; this verb never
        // touches the file (the web route `POST /api/scan/start` may write one,
        // through the config API's single write path).
        // A mode switch the sidebar offers: RX-only <-> relaying. Same handover
        "mode" => {
            let target = req.get("target").and_then(Value::as_str).unwrap_or("");
            let to = match target {
                "monitor" | "run" => target,
                other => {
                    return json!({"ok": false, "code": "target", "error": format!(
                        "target {other:?} is not a mode: send \"monitor\" (RX only) or \
                         \"run\" (relaying)")})
                }
            };
            if shared.is_passive() {
                let mode = shared.mode_name();
                return json!({"ok": false, "code": mode, "error": format!(
                    "this run is {mode}: stop it first (its Stop control) — the previous mode comes back on its own, then switch modes.")});
            }
            if shared.is_fabric() {
                return json!({"ok": false, "code": "fabric", "error":
                    "this run is a [[radios]] fabric: a per-member mode switch would \
                         drop the other boards' state. Restart the fabric in the mode you \
                         want"});
            }
            let from = shared.mode_name();
            if from == to {
                return json!({"ok": true, "data": {
                    "queued": false,
                    "radio": shared.radio,
                    "from": from,
                    "to": to,
                    "note": format!("this run is already `{to}` — nothing was parked"),
                }});
            }
            shared.park_restart(crate::restart::Target::Mode(to.to_string()));
            // The clause is conditional because the memory is: a run with no
            // `[state]` path has nowhere to remember, and a note that promised
            // "remembered" there would be the one dishonest word in the answer.
            let remembered = if shared.mode_memory_on() {
                "; the choice is remembered across restarts"
            } else {
                ""
            };
            json!({"ok": true, "data": {
                "queued": true,
                "radio": shared.radio,
                "from": from,
                "to": to,
                "note": format!(
                    "{}{remembered}",
                    if to == "monitor" {
                        "switching to monitor — RX only, every transmit refused"
                    } else {
                        "switching to relaying — a heard frame can leave by another slot"
                    }
                ),
            }})
        }
        "spectrum" => match req.get("action").and_then(Value::as_str).unwrap_or("start") {
            "method" => {
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                if !matches!(method, "rssi" | "cad" | "both") {
                    return json!({"ok": false, "error": format!(
                        "unknown spectrum method {method:?}; expected rssi, cad or both"
                    )});
                }
                if shared.is_survey() {
                    return json!({"ok": false, "code": "scanning", "error":
                        "stop the survey before starting the spectrum analyzer"});
                }
                if shared.is_fabric() {
                    return json!({"ok": false, "code": "fabric", "error":
                        "the spectrum analyzer owns one radio; a [[radios]] fabric cannot be paused one member at a time"});
                }
                let resumes = if shared.is_spectrum() {
                    crate::restart::resume_mode().unwrap_or_else(|| "monitor".into())
                } else if shared.is_monitor() {
                    "monitor".into()
                } else {
                    "run".into()
                };
                if shared.is_spectrum() && shared.spectrum_view().plan.method == method {
                    return json!({"ok": true, "data": {
                        "queued": false,
                        "radio": shared.radio,
                        "resumes": resumes,
                        "note": format!("{method} scan is already active"),
                    }});
                }
                shared.park_restart(crate::restart::Target::SpectrumMethod {
                    resume: resumes.clone(),
                    method: method.to_string(),
                });
                json!({"ok": true, "data": {
                    "queued": true,
                    "radio": shared.radio,
                    "resumes": resumes,
                    "note": format!("starting RX-only {method} spectrum analysis — relaying off, back to `{resumes}` after"),
                }})
            }
            "start" => {
                if shared.is_spectrum() {
                    return json!({"ok": false, "code": "analyzing", "error":
                        "this run is already analyzing the spectrum — stop it first"});
                }
                if shared.is_survey() {
                    return json!({"ok": false, "code": "scanning", "error":
                        "stop the survey before starting the spectrum analyzer"});
                }
                if shared.is_fabric() {
                    return json!({"ok": false, "code": "fabric", "error":
                        "the spectrum analyzer owns one radio; a [[radios]] fabric cannot be paused one member at a time"});
                }
                let resumes = if shared.is_monitor() {
                    "monitor"
                } else {
                    "run"
                };
                shared.park_restart(crate::restart::Target::Spectrum {
                    resume: resumes.to_string(),
                });
                json!({"ok": true, "data": {
                    "queued": true,
                    "radio": shared.radio,
                    "resumes": resumes,
                    "note": format!("starting RX-only spectrum analysis — relaying off, back to `{resumes}` after"),
                }})
            }
            "experimental" => {
                if shared.is_survey() {
                    return json!({"ok": false, "code": "scanning", "error":
                        "stop the survey before starting the experimental spectrum analyzer"});
                }
                if shared.is_fabric() {
                    return json!({"ok": false, "code": "fabric", "error":
                        "the experimental analyzer owns one radio; a [[radios]] fabric cannot be paused one member at a time"});
                }
                let resumes = if shared.is_spectrum() {
                    crate::restart::resume_mode().unwrap_or_else(|| "monitor".into())
                } else if shared.is_monitor() {
                    "monitor".into()
                } else {
                    "run".into()
                };
                if shared.is_spectrum() && shared.spectrum_view().plan.method == "spectral-scan" {
                    return json!({"ok": true, "data": {
                        "queued": false,
                        "radio": shared.radio,
                        "resumes": resumes,
                        "note": "experimental scan is already active",
                    }});
                }
                shared.park_restart(crate::restart::Target::SpectrumExperimental {
                    resume: resumes.to_string(),
                });
                json!({"ok": true, "data": {
                    "queued": true,
                    "radio": shared.radio,
                    "resumes": resumes,
                    "note": format!("starting RX-only experimental scan — volatile patch; relaying off, back to `{resumes}` after"),
                }})
            }
            "stop" => {
                if !shared.is_spectrum() {
                    return json!({"ok": false, "code": "not_analyzing", "error":
                        "this run is not analyzing the spectrum"});
                }
                // A directly launched `spectrum` command may have no `--resume`
                // argument. Never invent `run` and unexpectedly start relaying;
                // the safe fallback is RX-only monitor.
                let resumes = crate::restart::resume_mode().unwrap_or_else(|| "monitor".into());
                shared.park_restart(crate::restart::Target::Mode(resumes.clone()));
                json!({"ok": true, "data": {
                    "queued": true,
                    "radio": shared.radio,
                    "resumes": resumes,
                    "note": format!("stopping spectrum analysis — resumes `{resumes}`"),
                }})
            }
            other => json!({"ok": false, "error": format!(
                "unknown spectrum action {other:?} (start|method|experimental|stop)")}),
        },
        "scan" => match req.get("action").and_then(Value::as_str).unwrap_or("start") {
            "start" => {
                if shared.is_spectrum() {
                    return json!({"ok": false, "code": "spectrum", "error":
                        "stop the spectrum analyzer before starting a survey; its previous mode will resume first"});
                }
                let resumes = if shared.is_monitor() {
                    "monitor"
                } else {
                    "run"
                };
                if shared.is_survey() {
                    return json!({"ok": false, "code": "scanning", "error":
                        "this run is already walking the survey grid — stop it first \
                         (POST /api/scan/stop, or `rmesh ctl scan-stop`)"});
                }
                if !shared.can_start.load(Ordering::Relaxed) {
                    return json!({"ok": false, "code": "no_survey", "error":
                        "this run's config file has no [survey] grid, so a scan has \
                             nothing to walk — the dashboard's Start scan writes the \
                             default, or add band/sfs/bws under [survey] and restart"});
                }
                // Minutes, because that is the unit a human picks a scan by. The
                // bound keeps a mistyped number from parking a repeater for a
                // week; a longer survey is a CLI run with `--seconds`.
                let mins = req
                    .get("minutes")
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_SCAN_MINUTES)
                    .clamp(1, MAX_SCAN_MINUTES);
                shared.park_restart(crate::restart::Target::Survey {
                    secs: mins * 60,
                    resume: resumes.to_string(),
                });
                json!({"ok": true, "data": {
                    "queued": true,
                    "radio": shared.radio,
                    "minutes": mins,
                    "resumes": resumes,
                    // `format!`, not a bare string: an interpolated-looking note
                    // that never sees its argument is a `{resumes}` the operator reads.
                    "note": format!(
                        "scanning for {mins} min — relaying off, back to `{resumes}` after"
                    ),
                }})
            }
            "stop" => {
                // The survey loop pushes its (empty) table before its first visit,
                // but the web listener can come up between the two — so a scan run
                // that has not pushed yet is still a scan run, and the process knows
                // it from its own window.
                if !shared.is_survey() && crate::restart::scan_until().is_none() {
                    return json!({"ok": false, "code": "not_scanning", "error":
                        "this run is not scanning, so there is no scan window to close"});
                }
                let resumes = crate::restart::resume_mode().unwrap_or_else(|| {
                    if shared.is_monitor() {
                        "monitor"
                    } else {
                        "run"
                    }
                    .to_string()
                });
                // `Mode`, not `Same`: keeping the injected `--seconds` would put
                // the resumed repeater on a deadline nobody set for it.
                shared.park_restart(crate::restart::Target::Mode(resumes.clone()));
                json!({"ok": true, "data": {
                    "queued": true,
                    "radio": shared.radio,
                    "resumes": resumes,
                    "note": format!("stopping the scan — resumes `{resumes}`"),
                }})
            }
            other => json!({"ok": false, "error": format!(
                "unknown scan action {other:?} (start|stop)")}),
        },
        _ => {
            json!({"ok": false, "error": format!(
                "unknown cmd {cmd:?} (ping|status|packets|nodes|send|shutdown|restart|scan|spectrum)")})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, protocol: &str) -> SlotRow {
        SlotRow {
            name: name.into(),
            protocol: protocol.into(),
            freq_hz: 906_875_000,
            sf: 11,
            bw_khz: 250,
            cr: 5,
            ldro: "auto".into(),
            sync_word: 0x24B4,
            preamble: 16,
            dwell_ms: 1500,
            rx: 0,
            tx: 0,
            tx_ms: 0,
            active: false,
            duty_used_ms: 0,
            duty_budget_ms: 0,
            role: (protocol != "meshcore").then(|| "client".to_string()),
            role_source: (protocol != "meshcore").then(|| "relay".to_string()),
            signal: Default::default(),
            peak_adj: None,
        }
    }

    fn shared() -> Shared {
        let s = Shared::new("a", vec![row("longfast", "meshtastic")]);
        s.push("rx-mt", "  rx from=AABBCCDD len=42");
        s.set_stats(StatsView {
            rx: 7,
            slot_switches: 3,
            ..StatsView::default()
        });
        s.set_slots(vec![SlotRow {
            rx: 7,
            tx: 2,
            tx_ms: 1937,
            active: true,
            duty_used_ms: 1937,
            duty_budget_ms: 1_080_000,
            ..row("longfast", "meshtastic")
        }]);
        s.set_duty_total(1937, 1_080_000);
        s
    }

    /// The engine's numbers, twice, one minute apart in shape but not in time.
    ///
    /// `crc_err` moves the way the scan loop moves it: a PHY failure is still a
    /// hearing, so the slot's own counter counts it and `rx` does not. That is
    /// the whole reason `frames` is a slot sum and not `rx`.
    fn counted(s: &Shared, rx: u64, mc_raw: u64, crc_err: u64) {
        s.set_slots(vec![SlotRow {
            rx: rx + crc_err,
            ..row("longfast", "meshtastic")
        }]);
        s.set_stats(StatsView {
            rx,
            mc_raw,
            crc_err,
            ..StatsView::default()
        });
    }

    #[test]
    fn a_minute_splits_rx_the_way_status_does_so_a_stacked_chart_is_true() {
        // `rx` is every frame the PHY delivered, MeshCore included. A bucket
        // that put `rx` in `mt` *and* `mc_raw` in `mc` would count every
        // MeshCore frame twice the moment a chart stacked the two shares — and
        // the totals would still look plausible against `ctl status`. The split
        // has to be the one the status card prints: Meshtastic is the remainder.
        // The unreadable frames are the third term, because they were heard and
        // never parsed.
        let s = Shared::new("a", vec![row("longfast", "meshtastic")]);
        counted(&s, 0, 0, 0);
        counted(&s, 10, 4, 3);
        // Two minutes, not one: the wall clock can move the minute between the
        // second sample and this read, and the movement lands in the minute
        // the sample *observed* (see
        // a_hearing_lands_in_the_minute_the_sample_observed_it) — so the newest
        // bucket can legitimately be zero. Exactly one bucket carries the
        // movement either way, and the figures are exact once it is found.
        let series = s.metrics_series(2);
        let minute = series
            .iter()
            .find(|b| b.frames > 0)
            .expect("the hearing is in the series");
        assert_eq!(
            (minute.frames, minute.mt, minute.mc, minute.crc),
            (13, 6, 4, 3),
            "13 hearings: 6 Meshtastic, 4 MeshCore, 3 the PHY could not read"
        );
        assert_eq!(
            minute.mt + minute.mc + minute.crc,
            minute.frames,
            "three terms of one counter, not three totals"
        );
    }

    #[test]
    fn a_hearing_lands_in_the_minute_the_sample_observed_it() {
        // The ring credits a minute with the movement the *sample* observed,
        // not the minute the movement happened in — `sample`'s documented
        // contract ("a gap of several quiet minutes lands all its movement in
        // the minute it was finally seen"). This is the scenario that makes a
        // live-loop assertion flaky when read as a wall clock: a hearing whose
        // observing sample lands in the earlier minute leaves the newest bucket
        // legitimately zero, and only a window finds the hearing. At synthetic
        // times the race becomes deterministic — which is why the engine's
        // live-scan test reads the series as a window instead of asserting on
        // the last bucket.
        let mt = |rx: u64| {
            vec![SlotRow {
                rx,
                ..row("mt", "meshtastic")
            }]
        };
        let stats = |rx: u64| StatsView {
            rx,
            ..StatsView::default()
        };
        let mut m = MetricsState::default();
        // Baseline at minute 1000 (t = 60 000 s), then a hearing whose
        // observing sample lands at t = 60 059 — still minute 1000 — credited
        // there.
        m.sample(60_000, &stats(0), &mt(0), 0);
        m.sample(60_059, &stats(1), &mt(1), 0);
        // The minute moves on; the next observation sees no change and opens an
        // empty bucket for minute 1001.
        m.sample(60_061, &stats(1), &mt(1), 0);
        // The newest minute alone: the hearing is one bucket back.
        let last = m.series(60_061, 1, &["mt".to_string()]);
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].minute, 1001);
        assert!(
            last[0].slots.iter().all(|s| s.rx == 0),
            "the newest minute is legitimately zero: {last:?}"
        );
        // A window one minute wider finds it — which is what a reader of
        // `/api/metrics` gets.
        let window = m.series(60_061, 2, &["mt".to_string()]);
        assert_eq!(window.len(), 2);
        assert_eq!(window[0].minute, 1000);
        assert_eq!(window[0].frames, 1);
        assert!(
            window[0].slots.iter().any(|s| s.rx == 1),
            "the hearing is credited to the minute the sample observed: {window:?}"
        );
    }

    #[test]
    fn cad_false_alarms_are_counted_apart_from_probes_and_late_visits() {
        // The three CAD verdicts are three facts (yayrf's `Acc` keeps them
        // apart for the same reason): a probe that found nothing, a detection
        // that never became a header, and a command the chip never confirmed.
        // None may join another's tally — a late CAD is not a frame and a
        // false hit is not "noise floor" — and a dwell view must not invent
        // any of them.
        let mut c = ChannelCondition::default();
        c.note_cad(false);
        c.note_cad(false);
        c.note_cad(true);
        c.note_cad_false(true);
        c.note_cad_false(false);
        c.note_cad_late();

        let v = c.view_plan(unix_now(), 60, true, 250, true);
        let u = &v.usage;
        assert_eq!(u.basis, "cad");
        assert_eq!(u.cad_probes, Some(3), "a late visit is not a probe");
        assert_eq!(u.cad_busy, Some(1));
        assert_eq!(u.cad_false_hits, Some(2));
        assert_eq!(
            u.cad_false_pre,
            Some(1),
            "only the latched one is false_pre"
        );
        assert_eq!(u.cad_late, Some(1));
        assert_eq!(u.false_pct, Some(round2(2.0 / 3.0 * 100.0)));

        // The same ring read as a dwell run: the block falls back to heard
        // frames and every CAD field is absent, never zero.
        let d = c.view_plan(unix_now(), 60, false, 250, true);
        assert_eq!(d.usage.basis, "heard_frames");
        assert!(d.usage.cad_false_hits.is_none());
        assert!(d.usage.cad_false_pre.is_none());
        assert!(d.usage.cad_late.is_none());
        assert!(d.usage.false_pct.is_none());
    }

    #[test]
    fn a_measured_zero_and_an_ungraded_minute_are_different_answers() {
        // Probes happened and graded nothing: 0 is a fact and is reported as
        // one, with its denominator. A minute with no CAD observation holds
        // `None`, because "the daemon did not look" and "it looked and found
        // nothing" are different sentences — the rule the whole ring is built
        // under, applied to the three new counters.
        let mut c = ChannelCondition::default();
        c.note_cad(false);
        let v = c.view_plan(unix_now(), 60, true, 250, true);
        assert_eq!(v.usage.cad_false_hits, Some(0));
        assert_eq!(v.usage.cad_false_pre, Some(0));
        assert_eq!(v.usage.cad_late, Some(0));
        assert_eq!(v.usage.false_pct, Some(0.0));

        let m = c.minute(unix_now() / 60, true);
        assert_eq!(
            m.cad_false_hits,
            Some(0),
            "the minute holds a probe: measured zero"
        );
        assert_eq!(m.cad_late, Some(0));

        let empty = ChannelCondition::default();
        let m = empty.minute(unix_now() / 60, false);
        assert!(
            m.cad_false_hits.is_none(),
            "no observation: absent, never 0"
        );
        assert!(m.cad_false_pre.is_none());
        assert!(m.cad_late.is_none());
    }

    #[test]
    fn channel_utilization_counts_our_tx_beside_what_we_heard() {
        // Meshtastic's `channel_utilization` is received + transmitted airtime
        // over a wall-clock window. The ring already has the received half;
        // this is the half that was missing. The two denominators stay apart
        // on purpose: `busy_pct` is heard airtime / listened time (an
        // occupancy estimate), while `channel_util_pct` is occupied airtime /
        // the window Meshtastic would divide by.
        let mut c = ChannelCondition::default();
        c.note_watch(1_000);
        c.note_frame(Stamp::now(), Some(-70), 100);
        c.note_tx(200);

        let v = c.view_plan(unix_now(), 60, false, 250, true);
        let u = &v.usage;
        assert_eq!(u.busy_pct, Some(10.0), "100 ms heard / 1 000 ms watched");
        assert_eq!(u.occupied_ms, 100);
        assert_eq!(u.tx_ms, 200);
        assert_eq!(
            u.channel_util_pct,
            Some(0.5),
            "300 ms of airtime / the 60 s window"
        );
        assert_eq!(u.tx_util_pct, Some(0.33));
        assert_eq!(u.lower_bound, Some(true), "only 1 s of the window watched");
        let caveats = u.caveats.join(" | ");
        assert!(caveats.contains("LOWER BOUND"), "{caveats}");
        assert!(caveats.contains("Meshtastic"), "{caveats}");

        // The minute uses the same 60 s denominator as the window; the one
        // second the ring covers is therefore honestly a lower bound.
        let m = c.minute(unix_now() / 60, false);
        assert_eq!(m.channel_util_pct, Some(0.5));
        assert_eq!(m.tx_util_pct, Some(0.33));
        assert_eq!(
            m.channel_util_lower_bound,
            Some(true),
            "one second of watched + transmitted time is not the whole minute"
        );
    }

    #[test]
    fn probe_only_cad_rows_do_not_invent_zero_utilization() {
        let mut c = ChannelCondition::default();
        c.note_cad(false);
        let u = c.view_plan(unix_now(), 60, true, 250, true).usage;
        assert_eq!(u.basis, "cad");
        assert_eq!(u.busy_pct, Some(0.0), "the probe fraction is measured");
        assert_eq!(u.channel_util_pct, None, "probes are not airtime");
        assert_eq!(u.tx_util_pct, None);
        assert_eq!(u.lower_bound, None, "there is no value to qualify");

        let m = c.minute(unix_now() / 60, true);
        assert_eq!(m.channel_util_pct, None);
        assert_eq!(m.tx_util_pct, None);
        assert_eq!(m.channel_util_lower_bound, None);
    }

    #[test]
    fn heard_airtime_without_a_watch_tick_is_still_measured() {
        // A frame can land in the bucket adjacent to its watch tick. Its known
        // airtime is still a measurement and must not be discarded.
        let mut c = ChannelCondition::default();
        c.note_frame(Stamp::now(), Some(-70), 400);
        let u = c.view_plan(unix_now(), 60, false, 250, true).usage;
        assert_eq!(u.occupied_ms, 400);
        assert_eq!(u.channel_util_pct, Some(0.67));
        assert_eq!(u.tx_util_pct, Some(0.0));
        assert_eq!(u.lower_bound, Some(true));

        let m = c.minute(unix_now() / 60, false);
        assert_eq!(m.channel_util_pct, Some(0.67));
        assert_eq!(m.tx_util_pct, Some(0.0));
        assert_eq!(m.channel_util_lower_bound, Some(true));
    }

    #[test]
    fn zero_probe_cad_fallback_does_not_use_dwell_caveat() {
        let mut c = ChannelCondition::default();
        c.note_watch(1_000);
        let u = c.view_plan(unix_now(), 60, true, 250, true).usage;
        let text = u.caveats.join(" | ");
        assert!(
            !text.contains("time-sliced scan"),
            "a CAD fallback is not a dwell scan: {text}"
        );
        assert!(text.contains("no CAD probe"), "{text}");
        assert!(text.contains("CAD plan samples"), "{text}");
    }

    #[test]
    fn unmeasured_rows_have_no_utilization_or_floor_claim() {
        let c = ChannelCondition::default();
        let dwell = c.view_plan(unix_now(), 60, false, 250, true).usage;
        assert_eq!(dwell.channel_util_pct, None);
        assert_eq!(dwell.lower_bound, None);

        // A CAD-mode window with no probes uses the fallback row, but still
        // has no measurement to call either zero or complete.
        let cad = c.view_plan(unix_now(), 60, true, 250, true).usage;
        assert_eq!(cad.basis, "heard_frames");
        assert_eq!(cad.channel_util_pct, None);
        assert_eq!(cad.lower_bound, None);
        let m = c.minute(unix_now() / 60, true);
        assert_eq!(m.channel_util_pct, None);
        assert_eq!(m.channel_util_lower_bound, None);
    }

    #[test]
    fn a_slot_that_held_the_window_is_not_marked_a_floor() {
        // The lower-bound marker is the only thing that tells a reader a figure
        // is a floor, so it must not be lit by bookkeeping. The per-second ring
        // plus `WATCH_TICK_MAX` always lose a few hundred ms at a window's
        // edges. The tolerance suppresses that marker; it does not prove that
        // every millisecond was observed.
        let mut c = ChannelCondition::default();
        c.note_watch(120_000 - 380);
        let u = c.view_plan(unix_now(), 120, false, 250, true).usage;
        assert_eq!(
            u.lower_bound,
            Some(false),
            "a 380 ms edge gap is bookkeeping, not a completeness claim"
        );
        assert_eq!(u.listened_ms, 119_620);

        // A second of unaccounted time is the smallest gap the store can tell
        // apart from a second the radio spent elsewhere, so that is where the
        // marker appears — and the caveat names the unobserved remainder.
        let mut c = ChannelCondition::default();
        c.note_watch(120_000 - 5_000);
        let u = c.view_plan(unix_now(), 120, false, 250, true).usage;
        assert_eq!(
            u.lower_bound,
            Some(true),
            "5 s of the window was not observed"
        );
        let caveats = u.caveats.join(" | ");
        assert!(caveats.contains("not observed"), "{caveats}");
    }

    #[test]
    fn a_single_slot_plan_does_not_blame_a_scan_cycle_it_does_not_run() {
        // Both caveats used to be printed unconditionally, so a one-slot file —
        // the shape `[relay] scan = "dwell"` exists for, and what a single-air
        // deployment actually is — was told its own scan cycle was eating the
        // air. It has no cycle. The plan knows this and `condition_view` says so.
        let mut c = ChannelCondition::default();
        c.note_watch(120_000);
        c.note_frame(Stamp::now(), Some(-70), 1_040);
        let shared = c.view_plan(unix_now(), 120, false, 250, true);
        let alone = c.view_plan(unix_now(), 120, false, 250, false);
        for row in [shared.cadence.caveats, shared.usage.caveats].concat() {
            assert!(row.contains("slot"), "shared wording: {row}");
        }
        let text = [alone.cadence.caveats, alone.usage.caveats]
            .concat()
            .join(" | ");
        assert!(text.contains("only air"), "{text}");
        assert!(
            !text.contains("switches between slots") && !text.contains("time-sliced"),
            "a one-slot plan is not time-sliced: {text}"
        );
    }

    #[test]
    fn cad_utilization_keeps_the_airtime_and_the_probe_fraction_apart() {
        // Meshtastic's channel utilization is an **airtime sum**, so a CAD run has
        // to answer it the same way a dwell run does — otherwise the same field
        // means one thing under one scan mode and another under the next. What the
        // probes measured is a different fact and keeps its own field.
        let mut c = ChannelCondition::default();
        c.note_cad(false);
        c.note_cad(true);
        c.note_frame(Stamp::now(), Some(-70), 400);
        c.note_tx(200);
        let u = c.view_plan(unix_now(), 60, true, 250, true).usage;
        assert_eq!(u.basis, "cad");
        assert_eq!(u.busy_pct, Some(50.0), "1 of 2 probes saw a preamble");
        assert_eq!(u.occupied_ms, 400, "the heard frame's airtime");
        assert_eq!(u.tx_ms, 200);
        assert_eq!(
            u.channel_util_pct,
            Some(1.0),
            "600 ms of airtime over the 60 s window, not the 50 % probe rate"
        );
        assert_eq!(u.tx_util_pct, Some(0.33));
        let caveats = u.caveats.join(" ");
        assert!(caveats.contains("not the probe fraction"), "{caveats}");
        assert!(caveats.contains("lower bound"), "{caveats}");
        assert!(caveats.contains("Meshtastic"), "{caveats}");
    }

    #[test]
    fn the_minute_sums_the_cad_rows_and_gates_on_any_cad_observation() {
        // The aggregation rule the metrics series pins: the three counters are
        // **sums of the minute's per-second rows** — the minute's delta of a
        // lifetime counter, never a gauge — and they answer only when the
        // minute holds a CAD observation. A late-only minute still answers:
        // late visits are observations, just not probes.
        let mut c = ChannelCondition::default();
        let minute = unix_now() / 60;
        c.note_cad(true);
        c.note_cad_false(true);
        c.note_cad(false);
        c.note_cad_false(false);
        c.note_cad_late();
        let m = c.minute(minute, true);
        assert_eq!(
            (m.cad_false_hits, m.cad_false_pre, m.cad_late),
            (Some(2), Some(1), Some(1))
        );

        let mut only_late = ChannelCondition::default();
        only_late.note_cad_late();
        let m = only_late.minute(minute, true);
        assert_eq!(
            (m.cad_false_hits, m.cad_late),
            (Some(0), Some(1)),
            "a late visit is an observation: the measured zeros travel with it"
        );

        let quiet = ChannelCondition::default();
        let m = quiet.minute(minute, false);
        assert!(m.cad_false_hits.is_none() && m.cad_late.is_none());
    }

    #[test]
    fn shutdown_asks_the_scan_loop_to_leave() {
        // A daemon that only answered `shutdown` would look stopped while the
        // loop kept the radio, so the flag has to be the observable effect.
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        assert!(!s.stop_requested());
        let v = dispatch(&s, json!({"cmd": "shutdown"}));
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["stopping"], true);
        assert!(s.stop_requested());
    }

    #[test]
    fn status_answers_the_bus_the_publisher_reported() {
        // `[mqtt]` in `/api/config` is the file; this block is the socket. The
        // publisher lives on another thread and refuses quietly (a named-but-unset
        // `password_env` disables it and the run keeps scanning), so without this
        // row the only answer to "why is the bus empty" is a log grep.
        let s = shared();
        let v = dispatch(&s, json!({"cmd": "status"}));
        // The bus is per airframe: two rows, one per session.
        for air in ["meshtastic", "meshcore"] {
            assert_eq!(v["data"]["mqtt"][air]["configured"], false);
            assert_eq!(v["data"]["mqtt"][air]["connected"], false);
            assert_eq!(
                v["data"]["mqtt"][air]["note"],
                "MQTT status has not been reported yet"
            );
            assert!(
                v["data"]["mqtt"][air].get("broker").is_none(),
                "nothing to name before a connection: {}",
                v["data"]["mqtt"][air]
            );
            // And no format either: a run with no `[mqtt]` table deserialises to
            // the same defaults as one that asks for the firmware shape, so a row
            // that claimed a format would report a configuration that was never
            // made.
            for field in ["format", "encryption", "gateway"] {
                assert!(
                    v["data"]["mqtt"][air].get(field).is_none(),
                    "`{field}` belongs to a run that configured a bus: {}",
                    v["data"]["mqtt"][air]
                );
            }
        }

        // A row pushed by the publisher, and a publish count that comes from the
        // counter rather than the stored row — the connection row is written on
        // state changes, the count on every PUBLISH. One row per airframe.
        s.set_bus(
            BusAir::Meshtastic,
            BusView {
                configured: true,
                connected: true,
                broker: Some("127.0.0.1:1883".into()),
                client_id: Some("rustrepeater-primary-mt".into()),
                topic_root: Some("msh".into()),
                qos: 1,
                plaintext: false,
                since_epoch: Some(1_700_000_000),
                publishes: 0,
                note: None,
                skipped: None,
                // The firmware shape's own three fields: a row that says a
                // publisher is connected has to say what it is putting on the wire.
                format: Some("firmware".into()),
                encryption: Some(true),
                gateway: Some("!f00d1a2b".into()),
                last_error: Some(
                    "broker refused the connection: bad user name or password (code 4)".into(),
                ),
            },
        );
        s.set_bus(
            BusAir::Meshcore,
            BusView {
                configured: true,
                connected: true,
                broker: Some("127.0.0.1:1883".into()),
                client_id: Some("rustrepeater-primary-mc".into()),
                topic_root: Some("rustrepeater/meshcore".into()),
                qos: 1,
                plaintext: false,
                since_epoch: Some(1_700_000_000),
                publishes: 0,
                note: None,
                skipped: None,
                format: Some("json".into()),
                encryption: None,
                gateway: None,
                last_error: None,
            },
        );
        s.note_bus_publish(BusAir::Meshtastic);
        s.note_bus_publish(BusAir::Meshtastic);
        s.note_bus_publish(BusAir::Meshcore);
        let v = dispatch(&s, json!({"cmd": "status"}));
        assert_eq!(v["data"]["mqtt"]["meshtastic"]["connected"], true);
        assert_eq!(v["data"]["mqtt"]["meshtastic"]["publishes"], 2);
        assert_eq!(v["data"]["mqtt"]["meshtastic"]["topic_root"], "msh");
        assert_eq!(v["data"]["mqtt"]["meshtastic"]["qos"], 1);
        assert_eq!(v["data"]["mqtt"]["meshtastic"]["plaintext"], false);
        assert_eq!(v["data"]["mqtt"]["meshtastic"]["format"], "firmware");
        assert_eq!(v["data"]["mqtt"]["meshtastic"]["encryption"], true);
        assert_eq!(v["data"]["mqtt"]["meshtastic"]["gateway"], "!f00d1a2b");
        assert!(
            v["data"]["mqtt"]["meshtastic"]["last_error"]
                .as_str()
                .unwrap()
                .contains("code 4"),
            "a refusal kept through the reconnect is the point: {}",
            v["data"]["mqtt"]["meshtastic"]["last_error"]
        );
        assert_eq!(v["data"]["mqtt"]["meshcore"]["connected"], true);
        assert_eq!(v["data"]["mqtt"]["meshcore"]["publishes"], 1);
        assert_eq!(
            v["data"]["mqtt"]["meshcore"]["topic_root"],
            "rustrepeater/meshcore"
        );
        assert_eq!(v["data"]["mqtt"]["meshcore"]["format"], "json");
        assert!(
            v["data"]["mqtt"]["meshcore"].get("encryption").is_none(),
            "the JSON shape has no encryption knob: {}",
            v["data"]["mqtt"]["meshcore"]
        );
    }

    /// The TX channel is a **name the run armed**, or the send is refused with
    /// the list of names it does have. A request that named an unknown channel
    /// and was answered `queued` would either be dropped in the loop or, worse,
    /// sign with the default row — a frame on air under a channel nobody chose.
    #[test]
    fn a_send_may_name_its_channel_and_an_unknown_one_is_refused() {
        let s = shared();
        s.note_tx_channels(vec![
            ArmedChannel {
                protocol: "meshtastic",
                name: "dmb".into(),
                hash: Some(0x78),
                key_ok: true,
                is_default: true,
                builtin: false,
            },
            ArmedChannel {
                protocol: "meshtastic",
                name: "LongFast".into(),
                hash: Some(0x08),
                key_ok: true,
                is_default: false,
                builtin: true,
            },
            ArmedChannel {
                protocol: "meshcore",
                name: "dmb".into(),
                hash: Some(0xd9),
                key_ok: true,
                is_default: true,
                builtin: false,
            },
            ArmedChannel {
                protocol: "meshcore",
                name: "#open".into(),
                hash: Some(0x11),
                key_ok: true,
                is_default: false,
                builtin: false,
            },
            // …and MeshCore's built-in public row: the engine pushes it whenever
            // `[relay] default_channel` is on, so the refusal below has to name
            // it. It is not the default *here*, because this table has a file row
            // — `engine::mc_egress` gives that one the egress.
            ArmedChannel {
                protocol: "meshcore",
                name: "Public".into(),
                hash: Some(0x11),
                key_ok: true,
                is_default: false,
                builtin: true,
            },
        ]);

        // A named row: queued, and the answer says which hash it will carry.
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "protocol": "meshcore", "channel": "#open"}),
        );
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["channel"], "#open");
        assert_eq!(v["data"]["channel_hash"], "11");
        assert_eq!(s.take_tx().unwrap().channel.as_deref(), Some("#open"));

        // Case-insensitive, like the airframe's own lookup.
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "protocol": "meshcore", "channel": "DMB"}),
        );
        assert_eq!(v["data"]["channel"], "dmb");
        s.take_tx();

        // An unknown name: refused, and told what exists.
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "protocol": "meshcore", "channel": "secret"}),
        );
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "no_channel");
        let err = v["error"].as_str().unwrap();
        assert!(err.contains("#open") && err.contains("dmb"), "{err}");
        assert!(
            err.contains("Public"),
            "the built-in MeshCore row has to appear in the refusal — that list is how an \
             operator with no [[mc_channels]] finds out they can still send: {err}"
        );
        assert!(s.take_tx().is_none(), "a refused send parks nothing");

        // Nothing named: the protocol's default row is reported, not guessed.
        let v = dispatch(&s, json!({"cmd": "send", "text": "hi"}));
        assert_eq!(v["data"]["channel"], "dmb");
        assert_eq!(v["data"]["channel_hash"], "78");
        s.take_tx();

        // The built-in public row is queued by name, with firmware's hash.
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "protocol": "meshtastic", "channel": "LongFast"}),
        );
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["channel"], "LongFast");
        assert_eq!(v["data"]["channel_hash"], "08");
        assert_eq!(s.take_tx().unwrap().channel.as_deref(), Some("LongFast"));

        // …and MeshCore's `Public` row is queued by name the same way, with the
        // hash MeshCore derives from the key alone. This is the operator's
        // original complaint: a run whose file has no `[[mc_channels]]` row used
        // to be refused as "no channel", while MeshCore ships a usable key.
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "protocol": "meshcore", "channel": "Public"}),
        );
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["channel"], "Public");
        assert_eq!(v["data"]["channel_hash"], "11");
        assert_eq!(s.take_tx().unwrap().channel.as_deref(), Some("Public"));

        // An unknown Meshtastic name is still refused with the rows it has.
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "protocol": "meshtastic", "channel": "nope"}),
        );
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "no_channel");
        let err = v["error"].as_str().unwrap();
        assert!(err.contains("dmb") && err.contains("LongFast"), "{err}");
        assert!(s.take_tx().is_none(), "a refused send parks nothing");

        // A row whose key will not decode is listed but not usable.
        s.note_tx_channels(vec![ArmedChannel {
            protocol: "meshtastic",
            name: "broken".into(),
            hash: None,
            key_ok: false,
            is_default: true,
            builtin: false,
        }]);
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "channel": "broken"}),
        );
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "no_key");
    }

    /// A `Shared` the engine has not pushed rows to yet (a test, a run still
    /// arming) must not refuse a channel it cannot see. The engine's own error
    /// is the honest answer there.
    #[test]
    fn a_send_through_an_unpopulated_table_is_passed_to_the_loop() {
        let v = dispatch(
            &shared(),
            json!({"cmd": "send", "text": "hi", "channel": "whatever"}),
        );
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["channel"], Value::Null);
    }

    /// The `not_armed` refusal states the run's actual state (operator report,
    /// 2026-12-20): an identity that is enabled but dormant — no slot carries
    /// it — must be named, with the assignment as the remedy. Telling that
    /// operator to "enable [mc_advertise] and restart" is advice to do the one
    /// thing the file has already done.
    #[test]
    fn an_advert_request_names_the_dormant_identity_instead_of_advising_a_restart() {
        let s = shared();
        // The run armed nothing for MeshCore, and the scan loop recorded why.
        s.note_identity_dormant(None, Some("mc_advertise-2".into()));
        let v = dispatch(&s, json!({"cmd": "advert", "protocol": "meshcore"}));
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "not_armed");
        let err = v["error"].as_str().unwrap();
        assert!(err.contains("mc_advertise-2"), "{err}");
        assert!(err.contains("/slots"), "{err}");
        assert!(
            !err.contains("Enable [mc_advertise]"),
            "an already-enabled row must not be advised to enable itself: {err}"
        );
        assert!(s.take_advert().is_none(), "a refusal parks nothing");
    }

    /// With nothing enabled the old advice is the right advice — the refusal
    /// only changes shape when the run has a dormant fact to report.
    #[test]
    fn an_advert_request_with_nothing_enabled_still_says_enable_and_restart() {
        let s = shared();
        let v = dispatch(&s, json!({"cmd": "advert", "protocol": "meshcore"}));
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "not_armed");
        let err = v["error"].as_str().unwrap();
        assert!(err.contains("Enable [mc_advertise] and restart"), "{err}");
        assert!(s.take_advert().is_none());
    }

    /// The armed half of the same route: queued, and the loop takes it.
    #[test]
    fn an_advert_request_on_an_armed_run_is_queued() {
        let s = shared();
        s.set_identity(IdentityView {
            meshcore: IdentitySide {
                enabled: true,
                armed: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let v = dispatch(&s, json!({"cmd": "advert", "protocol": "meshcore"}));
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["queued"], true);
        assert_eq!(
            s.take_advert().map(|r| (r.which, r.local)),
            Some(("meshcore".to_string(), false))
        );
    }

    /// The zero-hop form is a different frame, not a different protocol name:
    /// the parked request says so, and the loop takes it as `advert.zerohop`.
    #[test]
    fn a_zero_hop_advert_is_parked_as_local() {
        let s = shared();
        s.set_identity(IdentityView {
            meshcore: IdentitySide {
                enabled: true,
                armed: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let v = dispatch(
            &s,
            json!({"cmd": "advert", "protocol": "meshcore", "local": true}),
        );
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["local"], true);
        let req = s.take_advert().expect("parked");
        assert_eq!(req.which, "meshcore");
        assert!(req.local, "the request names the zero-hop form");
    }

    #[test]
    fn status_shape() {
        let v = dispatch(&shared(), json!({"cmd": "status"}));
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["slots"][0]["name"], "longfast");
        assert_eq!(v["data"]["stats"]["rx"], 7);
        assert_eq!(v["data"]["slots"][0]["tx_ms"], 1937);
        assert_eq!(v["data"]["slots"][0]["active"], true);
        assert_eq!(v["data"]["duty"]["used_ms"], 1937);
        // The build facts are always on the wire — a string when the build
        // recorded them, `null` when it did not — so a page can tell "unknown"
        // from a field this daemon never answered. What the values *are*
        // depends on how the test binary was built, which is not this test's
        // fact; the shape is.
        assert!(v["data"]["version"].is_string());
        assert!(
            v["data"]["commit"].is_string() || v["data"]["commit"].is_null(),
            "commit: {}",
            v["data"]["commit"]
        );
        assert!(
            v["data"]["commit_full"].is_string() || v["data"]["commit_full"].is_null(),
            "commit_full: {}",
            v["data"]["commit_full"]
        );
        assert!(
            v["data"]["tag"].is_string() || v["data"]["tag"].is_null(),
            "tag: {}",
            v["data"]["tag"]
        );
        assert!(
            v["data"]["built_epoch"].is_number() || v["data"]["built_epoch"].is_null(),
            "built_epoch: {}",
            v["data"]["built_epoch"]
        );
    }

    #[test]
    fn nodes_lists_neighbours_newest_first() {
        let s = shared();
        let node = |id: &str, ts: u64| crate::neighbours::Neighbour {
            id: id.into(),
            proto: "meshcore".into(),
            name: Some("rep".into()),
            kind: Some("repeater".into()),
            heard: 1,
            last_seen: ts,
            rssi: Some(-70),
            snr4: Some(20),
            lat: None,
            lon: None,
            // Heard through one relay: not direct, and never direct before.
            hops: Some(1),
            direct_seen: 0,
        };
        let row = |n| crate::neighbours::NodeRow::new(n, crate::neighbours::NodeExtra::default());
        s.set_neighbours(vec![row(node("mc:b", 200)), row(node("mc:a", 100))]);
        let v = dispatch(&s, json!({"cmd": "nodes", "n": 5}));
        assert_eq!(v["data"]["count"], 2);
        assert_eq!(v["data"]["nodes"][0]["id"], "mc:b");
        assert_eq!(v["data"]["nodes"][0]["name"], "rep");
        // The neighbour page's "direct" column reads these two, so they have to
        // actually be on the wire — `hops: null` would render as a third state
        // the page has no wording for.
        assert_eq!(v["data"]["nodes"][0]["hops"], 1);
        assert_eq!(v["data"]["nodes"][0]["direct_seen"], 0);
        // Nothing was cut, so the page must not be told otherwise.
        assert_eq!(v["data"]["total"], 2);
        assert_eq!(v["data"]["known"], 2);
        assert_eq!(v["data"]["truncated"], false);
    }

    /// The map page's whole contract, graded on one route: coordinates leave this
    /// process in **degrees** (the row stores deg×1e-6, Meshtastic publishes
    /// deg×1e-7, and a consumer that divided by the wrong power of ten would plot
    /// a node 100 000× off the coast while every number still looked like a
    /// coordinate), and the packet a position arrived in is resolved against the
    /// ring **now** — a cursor from a previous process is `null`, not a link to
    /// somebody else's frame.
    #[test]
    fn a_position_leaves_as_degrees_with_the_packet_that_still_exists() {
        let s = shared();
        let base = crate::neighbours::Neighbour {
            id: "mc:b40142".into(),
            proto: "meshcore".into(),
            name: Some("Corruptedstack Rep".into()),
            kind: Some("repeater".into()),
            heard: 3,
            last_seen: 400,
            rssi: Some(-71),
            snr4: Some(28),
            lat: Some(37_123_456),
            lon: Some(-122_123_456),
            hops: Some(0),
            direct_seen: 400,
        };
        let entry = SnoopEntry {
            kind: "adv".into(),
            ..SnoopEntry::new("meshcore", "meshcore-us", 134).signal(Some(-71), Some(28))
        };
        let seq = s.push_snoop(entry);
        let extra = crate::neighbours::NodeExtra {
            pos_via: Some(crate::neighbours::Position::VIA_MC.into()),
            pos_ts: Some(400),
            pos_seq: Some(seq),
            ..Default::default()
        };
        s.set_neighbours(vec![
            crate::neighbours::NodeRow::new(base, extra),
            crate::neighbours::NodeRow::new(
                crate::neighbours::Neighbour {
                    id: "mc:350000".into(),
                    proto: "meshcore".into(),
                    name: Some("Deadc0de".into()),
                    kind: Some("repeater".into()),
                    heard: 1,
                    last_seen: 300,
                    rssi: None,
                    snr4: None,
                    // Never published a position: absent, and `/map` lists it.
                    lat: None,
                    lon: None,
                    hops: Some(1),
                    direct_seen: 0,
                },
                crate::neighbours::NodeExtra {
                    // A cursor from before this run: the ring does not hold it.
                    pos_seq: Some(seq + 10_000),
                    pos_via: Some(crate::neighbours::Position::VIA_MC.into()),
                    ..Default::default()
                },
            ),
        ]);

        let v = dispatch(&s, json!({"cmd": "nodes", "n": 5}));
        let rows = v["data"]["nodes"].as_array().unwrap();
        assert_eq!(rows[0]["id"], "mc:b40142");
        assert_eq!(rows[0]["lat"], 37.123456, "degrees, not 37123456");
        assert_eq!(rows[0]["lon"], -122.123456);
        assert_eq!(
            rows[0]["lat_e6"], 37_123_456,
            "the stored unit is still on the row, named as what it is"
        );
        assert_eq!(rows[0]["pos_via"], "meshcore advert");
        assert_eq!(
            rows[0]["pos_packet"]["seq"], seq,
            "and the advert that carried it is openable"
        );
        assert_eq!(rows[0]["pos_packet"]["kind"], "adv");

        let other = rows.iter().find(|r| r["id"] == "mc:350000").unwrap();
        assert_eq!(
            other["lat"],
            Value::Null,
            "a node that never published a position has no coordinate, not 0,0"
        );
        assert_eq!(
            other["pos_packet"],
            Value::Null,
            "and a cursor the ring evicted is no link"
        );
    }

    #[test]
    fn a_short_nodes_page_says_so_and_still_counts_what_matched() {
        // `total`/`truncated` are the only way the page can say "the daemon holds
        // more rows than it answered", and both were once computed *after* the
        // `take` — which made `truncated` structurally unable to be true. So:
        // three rows, ask for two, and grade that the answer admits the third.
        let s = shared();
        let node = |id: &str, ts: u64| crate::neighbours::Neighbour {
            id: id.into(),
            proto: "meshtastic".into(),
            name: None,
            kind: None,
            heard: 1,
            last_seen: ts,
            rssi: None,
            snr4: None,
            lat: None,
            lon: None,
            // Zero relays: these rows match every reading of "direct".
            hops: Some(0),
            direct_seen: 1,
        };
        let row = |n| crate::neighbours::NodeRow::new(n, crate::neighbours::NodeExtra::default());
        s.set_neighbours(vec![
            row(node("mt:1", 300)),
            row(node("mt:2", 200)),
            row(node("mt:3", 100)),
        ]);
        let v = dispatch(&s, json!({"cmd": "nodes", "n": 2}));
        assert_eq!(v["data"]["count"], 2, "the page is still cut to n");
        assert_eq!(v["data"]["total"], 3, "and still counts what matched");
        assert_eq!(v["data"]["known"], 3);
        assert_eq!(v["data"]["truncated"], true);
    }

    #[test]
    fn direct_only_is_one_decision_with_several_spellings() {
        // The REST layer rejects an unknown spelling with a 400, so `dispatch`
        // only ever sees these. They are the same three answers the page offers,
        // and `0` must mean "all" rather than being read as a bad filter: a
        // checkbox that unchecks sends `0`.
        let s = shared();
        let direct = crate::neighbours::Neighbour {
            id: "mt:direct".into(),
            proto: "meshtastic".into(),
            name: None,
            kind: None,
            heard: 2,
            last_seen: 200,
            rssi: None,
            snr4: None,
            lat: None,
            lon: None,
            hops: Some(0),
            direct_seen: 1,
        };
        let relayed = crate::neighbours::Neighbour {
            id: "mt:relayed".into(),
            // Heard direct earlier this run, but its last frame was a copy: the
            // two readings of "direct" disagree about exactly this row.
            hops: Some(2),
            direct_seen: 1,
            last_seen: 300,
            ..direct.clone()
        };
        let row = |n| crate::neighbours::NodeRow::new(n, crate::neighbours::NodeExtra::default());
        s.set_neighbours(vec![row(direct), row(relayed)]);

        let counted = |q: &str| {
            let v = dispatch(&s, json!({"cmd": "nodes", "direct_only": q}));
            (
                v["data"]["total"].as_u64().unwrap(),
                v["data"]["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["id"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>(),
            )
        };
        for off in ["0", "false", "all", ""] {
            let (total, ids) = counted(off);
            assert_eq!((total, ids.len() as u64), (2, 2), "`{off}` means all");
        }
        // Last-frame-at-zero-relays: only the row whose own antenna heard it.
        let (total, ids) = counted("1");
        assert_eq!((total, ids.len() as u64), (1, 1), "`1` means last frame");
        assert_eq!(ids[0], "mt:direct");
        // Ever: the relayed row counts, because it has been heard direct.
        let (total, _) = counted("ever");
        assert_eq!(total, 2, "`ever` includes the once-direct row");
        // And the daemon says which rule it applied, in words, so the page's
        // subtitle is the server's sentence and not a paraphrase of it.
        let v = dispatch(&s, json!({"cmd": "nodes", "direct_only": "1"}));
        assert!(v["data"]["direct_rule"]
            .as_str()
            .unwrap()
            .contains("with no relay"));
    }

    /// The protocol axis beside `direct_only`: one airframe's rows, the whole
    /// table's split by airframe reported whatever the filter is, and a
    /// misspelling read by the REST layer's 400 (dispatch falls back to all).
    #[test]
    fn nodes_filters_by_airframe_and_breaks_the_table_down() {
        let s = shared();
        let node = |id: &str, proto: &str, ts: u64| crate::neighbours::Neighbour {
            id: id.into(),
            proto: proto.into(),
            name: None,
            kind: None,
            heard: 1,
            last_seen: ts,
            rssi: None,
            snr4: None,
            lat: None,
            lon: None,
            hops: Some(0),
            direct_seen: 1,
        };
        let row = |n| crate::neighbours::NodeRow::new(n, crate::neighbours::NodeExtra::default());
        s.set_neighbours(vec![
            row(node("mt:1", crate::neighbours::PROTO_MT, 300)),
            row(node("mt:2", crate::neighbours::PROTO_MT, 200)),
            row(node("mc:b", crate::neighbours::PROTO_MC, 250)),
            row(node("mc:a", crate::neighbours::PROTO_MC, 100)),
        ]);

        // Unfiltered: everything, and the breakdown of the WHOLE table.
        let v = dispatch(&s, json!({"cmd": "nodes", "n": 10}));
        assert_eq!(v["data"]["total"], 4);
        assert_eq!(v["data"]["airframe"], "all");
        assert_eq!(v["data"]["by_airframe"]["meshtastic"], 2);
        assert_eq!(v["data"]["by_airframe"]["meshcore"], 2);

        // MeshCore only: the two MC rows, and the breakdown still describes the
        // whole table — that is the point of reporting it unfiltered.
        let v = dispatch(&s, json!({"cmd": "nodes", "protocol": "mc"}));
        assert_eq!(v["data"]["total"], 2);
        assert_eq!(v["data"]["airframe"], "meshcore");
        assert_eq!(v["data"]["by_airframe"]["meshtastic"], 2);
        assert_eq!(v["data"]["by_airframe"]["meshcore"], 2);
        let ids: Vec<_> = v["data"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, vec!["mc:b", "mc:a"]);

        // The relay table moves with the rows. It is a second table — bytes, not
        // nodes — and it used to answer every protocol's bytes underneath a
        // filtered node list, which is precisely what the operator read as "I
        // select MeshCore and I see Meshtastic".
        let relay = |byte: &str, proto: &str| crate::neighbours::RelayView {
            byte: byte.into(),
            protocol: proto.into(),
            heard: 3,
            first_seen: 100,
            last_seen: 300,
            hops_positions: vec![1],
            rssi: Some(-60),
            snr4: Some(32),
            candidates: vec![],
            unnamed_matches: 0,
        };
        let bytes = |v: &serde_json::Value| -> Vec<String> {
            v["data"]["relays"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["byte"].as_str().unwrap().to_string())
                .collect()
        };
        s.set_relays(vec![
            relay("b4", crate::neighbours::PROTO_MC),
            relay("35", crate::neighbours::PROTO_MC),
            relay("9d", crate::neighbours::PROTO_MT),
        ]);
        let v = dispatch(&s, json!({"cmd": "nodes", "protocol": "mc"}));
        assert_eq!(
            bytes(&v),
            vec!["b4", "35"],
            "a MeshCore read answers MeshCore bytes"
        );
        let v = dispatch(&s, json!({"cmd": "nodes", "protocol": "meshtastic"}));
        assert_eq!(bytes(&v), vec!["9d"]);
        let v = dispatch(&s, json!({"cmd": "nodes"}));
        assert_eq!(bytes(&v).len(), 3);
        assert!(
            v["data"].get("relays_note").is_none(),
            "a table with rows is not given a note"
        );

        // And a narrowed read that finds none says which protocol it checked,
        // rather than an empty table that reads like a quiet air.
        s.set_relays(vec![relay("9d", crate::neighbours::PROTO_MT)]);
        let v = dispatch(&s, json!({"cmd": "nodes", "protocol": "mc"}));
        assert!(bytes(&v).is_empty());
        assert_eq!(
            v["data"]["relays_note"].as_str().unwrap(),
            "no MeshCore packet this run has carried a relay byte: no relay has repeated it in front of this antenna yet"
        );

        // Both axes at once: direct ∩ Meshtastic.
        let v = dispatch(
            &s,
            json!({"cmd": "nodes", "protocol": "meshtastic", "direct_only": "1"}),
        );
        assert_eq!(v["data"]["total"], 2);
        assert_eq!(
            v["data"]["airframe_rule"].as_str().unwrap(),
            "Meshtastic nodes only"
        );

        // An unknown spelling dispatch treats as all (the REST layer 400s it
        // before it gets here); the answer must still name the rule it applied.
        let v = dispatch(&s, json!({"cmd": "nodes", "protocol": "zigbee"}));
        assert_eq!(v["data"]["airframe"], "all");
    }

    #[test]
    fn packets_returns_recent_first() {
        let s = shared();
        s.push("rx-mc", "  mc ADVERT flood");
        let v = dispatch(&s, json!({"cmd": "packets", "n": 5}));
        let first = v["data"]["events"][0]["line"].as_str().unwrap();
        assert!(first.contains("mc ADVERT"));
    }

    #[test]
    fn ping_and_unknown() {
        let v = dispatch(&shared(), json!({"cmd": "ping"}));
        assert_eq!(v["data"]["pong"], true);
        let v = dispatch(&shared(), json!({"cmd": "wat"}));
        assert_eq!(v["ok"], false);
    }

    #[test]
    fn send_parks_request_between_engine_and_socket() {
        let s = shared();
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "protocol": "meshcore"}),
        );
        assert_eq!(v["data"]["queued"], true);
        let req = s.take_tx().expect("parked");
        assert_eq!(req.protocol, "meshcore");
        assert_eq!(req.text, "hi");
        assert!(s.take_tx().is_none(), "take clears");
        let v = dispatch(&s, json!({"cmd": "send", "text": "hi", "protocol": "lora"}));
        assert_eq!(v["ok"], false);
        let v = dispatch(&s, json!({"cmd": "send"}));
        assert_eq!(v["ok"], false);
    }

    #[test]
    fn signal_view_records_a_spread_and_a_failed_read_is_not_a_sample() {
        let mut s = SignalView::default();
        // A failed GetPacketStatus read (AGENTS §1.3-16) must not become 0 dBm.
        s.note(None, None);
        assert_eq!(s.samples, 0);
        assert_eq!(s.rssi_last, None);
        s.note(Some(-70), Some(48)); // +12.00 dB
        s.note(Some(-102), Some(-12)); // -3.00 dB
        assert_eq!(s.samples, 2);
        assert_eq!(
            (s.rssi_min, s.rssi_max, s.rssi_last),
            (Some(-102), Some(-70), Some(-102))
        );
        assert_eq!((s.snr_min, s.snr_max), (Some(-3.0), Some(12.0)));
        // -102 dBm → bucket (-102 + 124)/4 = 5; -70 → 13.
        assert_eq!(s.rssi_hist[5], 1);
        assert_eq!(s.rssi_hist[13], 1);
        assert_eq!(s.rssi_hist.iter().sum::<u32>(), 2);
        // Clamped, never out of bounds.
        s.note(Some(-128), None);
        s.note(Some(-20), None);
        assert_eq!(s.rssi_hist[0], 1);
        assert_eq!(s.rssi_hist[HIST_BUCKETS - 1], 1);
    }

    #[test]
    fn events_after_walks_the_cursor_and_says_when_it_wrapped() {
        let s = shared(); // one event already pushed by the fixture
        for i in 0..3 {
            s.push("rx-mt", &format!("later {i}"));
        }
        let all = s.event_count();
        let (rows, truncated) = s.events_after(0, 50, None);
        assert_eq!(rows.len(), 4);
        assert!(!truncated, "nothing was dropped");
        assert_eq!(rows[0].seq, 1);
        assert_eq!(rows.last().unwrap().seq, all);
        // A cursor in the middle resumes exactly there, oldest first.
        let (rows, _) = s.events_after(rows[1].seq, 50, None);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].line.contains("later 1"));
        // Kind filter, and a cap that leaves the rest for the next poll.
        let (rows, _) = s.events_after(0, 2, Some("rx-mc"));
        assert!(rows.is_empty());
        let (rows, _) = s.events_after(0, 2, Some("rx-mt"));
        assert_eq!(rows.len(), 2);
        // A cursor the ring has already evicted is reported, not hidden.
        let small = Shared::new("a", Vec::new());
        for i in 0..(LOG_CAP as u64 + 5) {
            small.push("rx-mt", &format!("e{i}"));
        }
        let (rows, truncated) = small.events_after(1, 50, None);
        assert!(
            truncated,
            "events 2..=5 are gone from a {LOG_CAP}-event ring"
        );
        assert_eq!(rows.first().unwrap().seq, 6);
    }

    #[test]
    fn a_restored_tail_keeps_the_rows_and_the_cursor() {
        // A restart must not show an empty log, and must not restart numbering:
        // `since=` is a client's cursor, and a renumbered ring makes a poller
        // silently re-read or skip events.
        let s = Shared::new("a", Vec::new());
        s.restore_log(vec![
            LogEvent {
                seq: 41,
                ts: 10,
                kind: "rx-mt".into(),
                line: "old 1".into(),
            },
            LogEvent {
                seq: 42,
                ts: 11,
                kind: "rx-mc".into(),
                line: "old 2".into(),
            },
        ]);
        assert_eq!(s.event_count(), 42);
        let (rows, truncated) = s.events_after(41, 50, None);
        assert!(!truncated);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].line, "old 2");
        s.push("rx-mt", "  rx new");
        let (rows, _) = s.events_after(42, 50, None);
        assert_eq!(rows.len(), 1, "the next event continues the sequence");
        assert_eq!(rows[0].seq, 43);

        // …and the restored part of that cursor is **not** this run's work. A
        // card captioned "captured this run" that printed `event_count` showed
        // 54 182 on a bench that had itself heard 977 frames: the other 51 900
        // lines were every earlier run's tail, carried back in by `[state]`.
        assert_eq!(
            s.events_this_run(),
            1,
            "one push after a 42-event restore is one event this run"
        );

        // A state file from before `seq` existed carries zeros: number them,
        // oldest first, instead of dropping history.
        let s = Shared::new("a", Vec::new());
        s.restore_log(vec![
            LogEvent {
                seq: 0,
                ts: 1,
                kind: "rx-mt".into(),
                line: "legacy 1".into(),
            },
            LogEvent {
                seq: 0,
                ts: 2,
                kind: "rx-mt".into(),
                line: "legacy 2".into(),
            },
        ]);
        let (rows, _) = s.events_after(0, 50, None);
        assert_eq!(
            rows.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2],
            "legacy rows get a cursor and stay in order"
        );
        assert_eq!(rows[0].line, "legacy 1");
    }

    #[test]
    fn live_fan_out_reaches_a_subscriber_and_absence_is_not_an_error() {
        use futures_util::FutureExt;
        let s = Shared::new("a", Vec::new());
        assert!(s.subscribe().is_none(), "no web server attached: no stream");
        let mut rx = s.attach_live(8).expect("first attach");
        assert!(s.attach_live(8).is_err(), "one fan-out per run");
        s.push("rx-mt", "  rx hello");
        let ev = rx.recv().now_or_never().expect("delivered").expect("recv");
        assert_eq!(ev.seq, 1);
        assert!(ev.line.contains("hello"));
    }

    #[test]
    fn socket_roundtrip() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(shared());
        let h = thread::spawn(move || spawn_on(listener, shared).ok());
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        writeln!(stream, "{}", json!({"cmd": "status"})).unwrap();
        let mut line = String::new();
        let mut reader = BufReader::new(stream);
        reader.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(v["data"]["slots"][0]["protocol"], "meshtastic");
        drop(h); // the accept loop runs forever; detach the test thread
    }

    #[test]
    fn survey_rows_accumulate_and_view_reports() {
        // Before the loop starts the survey the view must say idle, not
        // present an empty table as a run in progress.
        let s = Shared::new("a", vec![]);
        let v = s.survey_view();
        assert_eq!(v.phase, "idle");
        assert_eq!(v.started, None);
        assert!(v.rows.is_empty());
        assert!(v.note.contains("zero CAD detections"), "{}", v.note);

        s.survey_start(6, 920_000_000);
        let started = s.survey_view().started.expect("the loop stamped it");
        assert!(started <= unix_now());

        // Misses still count as visits, and the timeout verdict lands on its
        // own counter — this row is the evidence for "sampled and heard
        // nothing".
        s.note_survey_visit(906_875_000, 11, 250, "meshtastic", false, None, None);
        s.note_survey_visit(
            906_875_000,
            11,
            250,
            "meshtastic",
            false,
            None,
            Some(SurveyHitOutcome::Timeout),
        );
        // A different bandwidth of the same frequency is a different row.
        s.note_survey_visit(
            906_875_000,
            11,
            125,
            "meshtastic",
            true,
            Some(-72),
            Some(SurveyHitOutcome::Decoded),
        );
        let v = s.survey_view();
        assert_eq!(v.phase, "scanning");
        assert_eq!(v.targets, 6);
        assert_eq!(v.quiet_hz, 920_000_000);
        assert_eq!(v.rows.len(), 2);
        let dwell = &v.rows[0];
        assert_eq!(
            (dwell.freq_hz, dwell.sf, dwell.bw_khz),
            (906_875_000, 11, 250)
        );
        assert_eq!(dwell.visits, 2);
        assert_eq!(dwell.hits, 0);
        assert_eq!(dwell.timeouts, 1);
        assert_eq!(dwell.first_hit, None);
        assert_eq!(dwell.last_rssi_dbm, None);

        // A hit stamps the row and records the level it was heard at.
        let fast = &v.rows[1];
        assert_eq!(fast.bw_khz, 125);
        assert_eq!(fast.visits, 1);
        assert_eq!(fast.hits, 1);
        assert_eq!(fast.decoded, 1);
        assert_eq!(
            fast.first_hit, fast.last_hit,
            "first stamp is the only one so far"
        );
        assert_eq!(fast.last_rssi_dbm, Some(-72));

        // A CRC failure is still a hit (something was on the air) and lands
        // on its own counter; the newest stamp moves, the first one does not.
        let first = fast.first_hit;
        s.note_survey_visit(
            906_875_000,
            11,
            125,
            "meshtastic",
            true,
            None,
            Some(SurveyHitOutcome::CrcErr),
        );
        let v = s.survey_view();
        let fast = &v.rows[1];
        assert_eq!(fast.visits, 2);
        assert_eq!(fast.hits, 2);
        assert_eq!(fast.crc_err, 1);
        assert_eq!(fast.first_hit, first);
        assert!(fast.last_hit.unwrap_or(0) >= first.unwrap_or(0));
        // The same combination under a different airframe label is another
        // row, because `kind` is part of the key — and a header error is
        // still a hit, so the outcome counter can be exercised on it.
        s.note_survey_visit(
            906_875_000,
            11,
            250,
            "meshcore",
            true,
            Some(-80),
            Some(SurveyHitOutcome::HdrErr),
        );
        let v = s.survey_view();
        assert_eq!(v.rows.len(), 3);
        let mc = &v.rows[2];
        assert_eq!(mc.kind, "meshcore");
        assert_eq!(mc.hits, 1);
        assert_eq!(mc.hdr_err, 1);
        assert_eq!(mc.last_rssi_dbm, Some(-80));

        // Re-starting (the loop may re-report its shape each iteration) keeps
        // the table and the original start stamp.
        let (started, rows_before) = (v.started, v.rows.len());
        s.survey_start(6, 920_000_000);
        let v = s.survey_view();
        assert_eq!(v.started, started);
        assert_eq!(v.rows.len(), rows_before);
    }

    #[test]
    fn survey_send_refused() {
        let s = Shared::new("a", vec![]);
        s.set_survey(true);
        let v = dispatch(&s, json!({"cmd": "send", "text": "hi"}));
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "survey");
        assert_eq!(
            v["error"],
            "Survey mode is receive-only: transmitting is refused"
        );
        assert!(s.take_tx().is_none(), "refused at the door, not parked");
        // The monitor refusal keeps its own code and message.
        s.set_survey(false);
        s.set_monitor(true);
        let v = dispatch(&s, json!({"cmd": "send", "text": "hi"}));
        assert_eq!(v["code"], "monitor");
        assert_eq!(
            v["error"],
            "Monitor mode is receive-only: transmitting is refused"
        );
    }

    #[test]
    fn restart_parks_the_same_argv_and_is_taken_once() {
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        assert!(s.take_restart().is_none());
        let v = dispatch(&s, json!({"cmd": "restart"}));
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["queued"], true);
        assert_eq!(v["data"]["radio"], "a");
        assert!(
            v["data"]["note"]
                .as_str()
                .unwrap_or_default()
                .contains("restarting"),
            "{}",
            v["data"]["note"]
        );
        assert_eq!(s.take_restart(), Some(crate::restart::Target::Same));
        // Taken, not merely read: a loop-top refusal must not be able to fire
        // the same request twice.
        assert!(s.take_restart().is_none());
        // It parks the request; it does not stop the loop itself — the engine
        // hook owns the exit, the flush and the re-exec.
        assert!(!s.stop_requested());
    }

    #[test]
    fn the_mode_switch_note_claims_remembering_only_when_there_is_somewhere_to_remember() {
        // The memory is a `[state]` path: a run without one has nowhere to
        // write the confirmed mode, so its switch note must not promise it.
        let s = Shared::new("a", Vec::new());
        s.set_monitor(true); // from != to, or the switch parks nothing
        let v = dispatch(&s, json!({"cmd": "mode", "target": "run"}));
        assert_eq!(
            v["data"]["note"], "switching to relaying — a heard frame can leave by another slot",
            "no state file, no remembering claim: {v}"
        );
        s.note_mode_memory(true);
        let v = dispatch(&s, json!({"cmd": "mode", "target": "run"}));
        assert!(
            v["data"]["note"]
                .as_str()
                .is_some_and(|n| n.ends_with("the choice is remembered across restarts")),
            "the note says what the daemon will do: {v}"
        );
    }

    #[test]
    fn a_scan_start_parks_a_bounded_survey_that_returns_to_this_mode() {
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        s.note_survey_grid(true);
        let v = dispatch(&s, json!({"cmd": "scan", "action": "start", "minutes": 20}));
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["minutes"], 20);
        // A repeater run hands the radio back to `run`; the answer says so,
        // because "the repeater is off" is only honest with an end.
        assert_eq!(v["data"]["resumes"], "run");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::Survey {
                secs: 1200,
                resume: "run".into()
            })
        );
        // The monitor hands it back to the monitor: a scan started from a
        // passive run must not turn it into a transmitter afterwards.
        s.set_monitor(true);
        let v = dispatch(&s, json!({"cmd": "scan", "action": "start"}));
        assert_eq!(v["data"]["resumes"], "monitor");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::Survey {
                secs: DEFAULT_SCAN_MINUTES * 60,
                resume: "monitor".into()
            }),
            "no duration means the default window, not zero"
        );
    }

    #[test]
    fn a_scan_is_refused_before_the_repeater_is_stopped() {
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        // No grid in the file: the fresh image would fail on an empty grid
        // *after* the repeater had already stopped, so refuse while it still
        // runs and say what to write.
        let v = dispatch(&s, json!({"cmd": "scan", "action": "start"}));
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "no_survey");
        assert!(s.take_restart().is_none(), "refused, not parked");
        s.note_survey_grid(true);
        // A scan cannot nest: a survey run already holds the radio.
        s.set_survey(true);
        let v = dispatch(&s, json!({"cmd": "scan", "action": "start", "minutes": 5}));
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "scanning");
        assert!(s.take_restart().is_none());
        s.set_survey(false);
        // A mistyped duration is clamped, not obeyed: the ceiling is what keeps
        // `minutes: 99999` from parking a repeater for months.
        let v = dispatch(
            &s,
            json!({"cmd": "scan", "action": "start", "minutes": 99_999}),
        );
        assert_eq!(v["data"]["minutes"], MAX_SCAN_MINUTES);
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::Survey {
                secs: MAX_SCAN_MINUTES * 60,
                resume: "run".into()
            })
        );
        let v = dispatch(&s, json!({"cmd": "scan", "action": "start", "minutes": 0}));
        assert_eq!(v["data"]["minutes"], 1);
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::Survey {
                secs: 60,
                resume: "run".into()
            }),
            "a zero-minute scan is one minute, not an instant switch"
        );
        // An unknown action is a refusal that names the two that exist.
        let v = dispatch(&s, json!({"cmd": "scan", "action": "pause"}));
        assert_eq!(v["ok"], false);
        assert!(v["error"]
            .as_str()
            .unwrap_or_default()
            .contains("start|stop"));
    }

    #[test]
    fn stopping_a_scan_drops_the_window_it_would_otherwise_keep() {
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        // A run that is not scanning has no window to close; saying "ok" here
        // would park a mode switch nobody asked for.
        let v = dispatch(&s, json!({"cmd": "scan", "action": "stop"}));
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "not_scanning");
        assert!(s.take_restart().is_none());
        s.set_survey(true);
        let v = dispatch(&s, json!({"cmd": "scan", "action": "stop"}));
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["resumes"], "run");
        // `Mode`, never `Same`: the same-argv exec would keep the injected
        // `--seconds` and stop the resumed repeater on a timer nobody set.
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::Mode("run".into()))
        );
        s.set_survey(false);
        s.set_monitor(true);
        s.set_survey(true);
        let v = dispatch(&s, json!({"cmd": "scan", "action": "stop"}));
        assert_eq!(v["data"]["resumes"], "monitor");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::Mode("monitor".into()))
        );
    }

    #[test]
    fn the_scan_view_names_the_mode_and_whether_a_scan_can_start() {
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        let v = s.survey_view();
        assert_eq!(v.phase, "idle");
        assert_eq!(v.mode, "run");
        assert!(!v.can_start, "no grid has been reported to this run");
        assert_eq!(v.until, None);
        s.note_survey_grid(true);
        s.set_monitor(true);
        assert_eq!(s.survey_view().mode, "monitor");
        assert!(s.survey_view().can_start);
        // A survey run's view carries its own mode; `resumes`/`until` stay
        // unset here because only `main` can record a window this process was
        // actually started with.
        s.set_monitor(false);
        s.set_survey(true);
        s.survey_start(4, 920_000_000);
        let v = s.survey_view();
        assert_eq!(v.mode, "survey");
        assert_eq!(v.phase, "scanning");
        assert_eq!(v.resumes, None);
    }

    #[test]
    fn spectrum_is_rx_only_and_cannot_nest_another_passive_mode() {
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        s.set_monitor(true);
        let started = dispatch(&s, json!({"cmd": "spectrum", "action": "start"}));
        assert_eq!(started["ok"], true, "{started}");
        assert_eq!(started["data"]["resumes"], "monitor");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::Spectrum {
                resume: "monitor".into()
            })
        );

        s.set_monitor(false);
        s.set_spectrum(true);
        for request in [
            json!({"cmd": "send", "text": "must not air"}),
            json!({"cmd": "advert", "protocol": "both"}),
            json!({"cmd": "scan", "action": "start"}),
        ] {
            let refused = dispatch(&s, request);
            assert_eq!(refused["ok"], false, "{refused}");
            assert_eq!(refused["code"], "spectrum", "{refused}");
        }
        assert!(s.take_tx().is_none(), "a passive-mode send was parked");
        assert!(
            s.take_restart().is_none(),
            "a nested mode switch was parked"
        );
    }

    #[test]
    fn method_action_parks_each_requested_analyzer_method() {
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        let started = dispatch(
            &s,
            json!({"cmd": "spectrum", "action": "method", "method": "rssi"}),
        );
        assert_eq!(started["ok"], true, "{started}");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::SpectrumMethod {
                resume: "run".into(),
                method: "rssi".into(),
            })
        );

        s.set_spectrum(true);
        s.spectrum_start(crate::config::SpectrumConf {
            method: "rssi".into(),
            ..Default::default()
        });
        let already = dispatch(
            &s,
            json!({"cmd": "spectrum", "action": "method", "method": "rssi"}),
        );
        assert_eq!(already["data"]["queued"], false);
        assert!(s.take_restart().is_none());

        // An analyzer started without `main` recording a resume mode falls back
        // to monitor. Do not mutate the process-global here: tests run in
        // parallel, and another test would observe that value as its own run.
        let switched = dispatch(
            &s,
            json!({"cmd": "spectrum", "action": "method", "method": "cad"}),
        );
        assert_eq!(switched["ok"], true, "{switched}");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::SpectrumMethod {
                resume: "monitor".into(),
                method: "cad".into(),
            })
        );
        let both = dispatch(
            &s,
            json!({"cmd": "spectrum", "action": "method", "method": "both"}),
        );
        assert_eq!(both["ok"], true, "{both}");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::SpectrumMethod {
                resume: "monitor".into(),
                method: "both".into(),
            })
        );
        let refused = dispatch(
            &s,
            json!({"cmd": "spectrum", "action": "method", "method": "spectral-scan"}),
        );
        assert_eq!(refused["ok"], false);
        assert!(s.take_restart().is_none());
    }

    #[test]
    fn experimental_action_parks_a_one_off_override_and_refuses_a_survey() {
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        let started = dispatch(&s, json!({"cmd": "spectrum", "action": "experimental"}));
        assert_eq!(started["ok"], true, "{started}");
        assert_eq!(started["data"]["resumes"], "run");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::SpectrumExperimental {
                resume: "run".into()
            })
        );

        s.set_spectrum(true);
        s.spectrum_start(crate::config::SpectrumConf::default());
        let switched = dispatch(&s, json!({"cmd": "spectrum", "action": "experimental"}));
        assert_eq!(switched["ok"], true, "{switched}");
        assert_eq!(
            s.take_restart(),
            Some(crate::restart::Target::SpectrumExperimental {
                resume: "monitor".into()
            })
        );

        s.spectrum_start(crate::config::SpectrumConf {
            method: "spectral-scan".into(),
            ..Default::default()
        });
        let already = dispatch(&s, json!({"cmd": "spectrum", "action": "experimental"}));
        assert_eq!(already["ok"], true, "{already}");
        assert_eq!(already["data"]["queued"], false);
        assert!(s.take_restart().is_none());

        s.set_spectrum(false);
        s.set_survey(true);
        let refused = dispatch(&s, json!({"cmd": "spectrum", "action": "experimental"}));
        assert_eq!(refused["ok"], false, "{refused}");
        assert_eq!(refused["code"], "scanning");
        assert!(s.take_restart().is_none());
    }
}
