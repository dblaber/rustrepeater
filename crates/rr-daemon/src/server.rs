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
use std::time::{SystemTime, UNIX_EPOCH};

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
    pub relayed: u64,
    pub tx_err: u64,
    pub crc_err: u64,
    pub budget_drops: u64,
    pub slot_switches: u64,
    pub neighbours: u64,
    /// Multi-radio fabric only: frames offered to the bridge, and shifts from
    /// another radio that this radio transmitted (or dropped for duty budget).
    pub bridge_offer: u64,
    pub bridge_tx: u64,
    pub bridge_drop: u64,
}

/// One frame the receiver heard, in the form the snoop view reads it.
///
/// This is deliberately *not* [`LogEvent`]: a log line is stamped prose, while
/// this is the structured thing a UI can sort and filter. It carries only what
/// the wire already made public — header fields, the channel hash, RSSI/SNR —
/// plus the plaintext **when an armed channel decrypted it**. A frame that no
/// channel can open is still an entry (`decoded: false`, no `text`), because
/// "heard but not decryptable here" is a different fact from "heard nothing".
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SnoopEntry {
    /// Monotonic snoop cursor, 1-based. Independent of [`LogEvent::seq`].
    pub seq: u64,
    pub ts: u64,
    pub protocol: String,
    pub slot: String,
    /// `text` | `advert` | `frame` — a frame that decrypted is still labelled by
    /// what it carried, so the UI does not have to infer it from `text.is_some`.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portnum: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// MeshCore advert: the advertised node id prefix and its claimed name.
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
    /// The ciphertext exactly as it was heard, for a Meshtastic frame with a
    /// header: the bytes after the 16-byte radio header. **Never served** — it
    /// is on the ring so the MQTT publisher can put the frame on the bus the way
    /// firmware does, as `ServiceEnvelope.packet.encrypted`. What the API carries
    /// is what we could read, not a blob nobody asked for.
    #[serde(skip_serializing)]
    pub raw: Option<Vec<u8>>,
    /// The bytes a channel key opened the frame to, when one did (the AES-CTR
    /// plaintext, before it is shown as lossy text). **Never served** for the
    /// same reason as [`SnoopEntry::raw`]: it exists for the bus's `decoded`
    /// variant, which an operator only gets by turning `encryption` off.
    #[serde(skip_serializing)]
    pub decoded_payload: Option<Vec<u8>>,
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

/// What one slot contributed to a minute.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SlotMinute {
    pub name: String,
    pub rx: u64,
    pub tx: u64,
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
    /// Frames heard in the minute, including repeats and frames that failed
    /// their CRC. Every hearing the PHY reported, per slot.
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
    /// Frames that arrived with a CRC error: counted by the PHY, never decoded.
    pub crc: u64,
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
            // Every frame the PHY delivered, CRC failures included: the slot
            // counters are what the scan loop increments per hearing.
            b.frames += cur.rx_total().saturating_sub(prev.rx_total());
            b.mt += cur.mt_only().saturating_sub(prev.mt_only());
            b.mc += cur.mc_raw.saturating_sub(prev.mc_raw);
            b.crc += cur.crc_err.saturating_sub(prev.crc_err);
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
                                },
                            )
                        })
                        .collect();
                b
            })
            .collect()
    }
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
    /// `"text"` | `"advert"` | `"frame"`.
    pub kind: Option<String>,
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
    pub node_id: Option<String>,
    pub name: Option<String>,
    pub short_name: Option<String>,
    /// Seconds between broadcasts.
    pub interval_s: u64,
    /// Broadcasts this run has put on air (across restarts: restored).
    pub sent: u64,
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
    /// Meshtastic only: the hex Curve25519 public key this node signs with. It
    /// is on air inside every `User` we send, so serving it discloses nothing;
    /// it is what `node_id` is derived from, which is the check that matters
    /// when a node id in a peer's list has to be traced to a key file.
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
    /// variable that is not set. `configured` becomes true because that is the
    /// difference an operator acts on: the file wants a bus and has none, so the
    /// symptom is missing rows, not a missing table.
    pub fn with_error(mut self, why: &str) -> Self {
        self.configured = true;
        self.last_error = Some(why.to_string());
        self.note = Some("the publisher did not start".into());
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
            note: Some("this run has not reported its bus state yet".into()),
            last_error: None,
            skipped: None,
        }
    }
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
    neighbours: Mutex<Vec<crate::neighbours::Neighbour>>,
    /// Which identities this run broadcasts (`[nodeinfo]`, `[mc_advertise]`).
    identity: Mutex<IdentityView>,
    /// What the MQTT publisher last said about its own connection.
    bus: Mutex<BusView>,
    bus_publishes: AtomicU64,
    duty_total: Mutex<(u64, u64)>,
    tx_req: Mutex<Option<TxRequest>>,
    events: AtomicU64,
    /// Structured RX view, kept apart from `log` on purpose: 200 prose lines is
    /// enough for a diagnostic tail, not enough for "show me every message".
    snoop: Mutex<VecDeque<SnoopEntry>>,
    snoop_events: AtomicU64,
    /// Live fan-out for `/api/snoop/events`, attached only when the API runs.
    snoop_live: OnceLock<tokio::sync::broadcast::Sender<SnoopEntry>>,
    /// One-minute aggregates for `/api/metrics`.
    metrics: Mutex<MetricsState>,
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
    /// When set, [`crate::engine::emit`] skips its `println!` because the
    /// caller (the offline replay harness) prints the captured lines itself.
    quiet: AtomicBool,
    /// Set by `shutdown`; the scan loop leaves at the top of its next
    /// iteration. A handle, not a thread signal: the loop owns the radio and
    /// must not be interrupted mid-command.
    stop: crate::engine::Stop,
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
            radio: radio.to_string(),
            slots: Mutex::new(slots),
            stop,
            ..Self::default()
        }
    }

    /// Ask the scan loop to finish its iteration and return.
    pub fn request_stop(&self) {
        self.stop.request();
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
    pub fn push_snoop(&self, mut e: SnoopEntry) {
        if e.ts == 0 {
            e.ts = unix_now();
        }
        let now = e.ts;
        e.seq = self.snoop_events.fetch_add(1, Ordering::Relaxed) + 1;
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

    /// The last `minutes` one-minute buckets, zeros included for quiet minutes,
    /// each listing the current plan's slots in plan order.
    pub fn metrics_series(&self, minutes: usize) -> Vec<MetricBucket> {
        let shapes: Vec<String> = self.slots().iter().map(|s| s.name.clone()).collect();
        self.metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .series(unix_now(), minutes, &shapes)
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

    /// Record what the publisher thread just observed. Written by that thread at
    /// each state change it actually sees — and once by the scan loop for the
    /// cases where there is no thread at all (`[mqtt]` absent, or a
    /// `password_env` that names an unset variable). A reader never infers it.
    pub fn set_bus(&self, view: BusView) {
        *self.bus.lock().unwrap_or_else(|p| p.into_inner()) = view;
    }

    /// The bus state, with `publishes` filled from the counter rather than the
    /// stored row: the publisher writes a row when its *connection* changes and
    /// bumps a counter on every PUBLISH, so a row read here is current about the
    /// socket as of the last change and exact about the count.
    pub fn bus(&self) -> BusView {
        let mut view = self.bus.lock().unwrap_or_else(|p| p.into_inner()).clone();
        view.publishes = self.bus_publishes.load(Ordering::Relaxed);
        view
    }

    /// One more PUBLISH written. Called on the publisher's own thread on the
    /// success path only — a publish that failed is not a publish.
    pub fn note_bus_publish(&self) {
        self.bus_publishes.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_neighbours(&self, rows: Vec<crate::neighbours::Neighbour>) {
        *self.neighbours.lock().unwrap_or_else(|p| p.into_inner()) = rows;
    }

    pub fn neighbours(&self) -> Vec<crate::neighbours::Neighbour> {
        self.neighbours
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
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
    pub fn event_count(&self) -> u64 {
        self.events.load(Ordering::Relaxed)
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
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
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
                    "version": env!("CARGO_PKG_VERSION"),
                    // The clock every countdown on a page is measured against. The
                    // daemon's `next_epoch` values are Unix seconds and a browser's
                    // clock is not guaranteed to agree with this host's, so a
                    // countdown has to be `next_epoch - now`, never
                    // `next_epoch - Date.now()/1000`.
                    "now": crate::state::unix_now(),
                    "radio": shared.radio,
                    "monitor": shared.is_monitor(),
                    "started": shared.started,
                    "events": shared.event_count(),
                    "stats": shared.stats(),
                    "slots": shared.slots(),
                    "identity": shared.identity(),
                    "mqtt": shared.bus(),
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
            let n = req.get("n").and_then(Value::as_u64).unwrap_or(50) as usize;
            let rows: Vec<_> = shared.neighbours().into_iter().take(n).collect();
            json!({"ok": true, "data": {"count": rows.len(), "nodes": rows}})
        }
        "send" => {
            if shared.is_monitor() {
                // Say no here, where the caller can see why, rather than
                // parking a request the scan loop throws away. `code` is what
                // the HTTP layer maps to a status code (409, not 400).
                return json!({"ok": false, "code": "monitor",
                              "error": "this is a monitor run (RX only): TX refused"});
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
            shared.park_tx(TxRequest {
                protocol: protocol.to_string(),
                text: text.to_string(),
            });
            json!({"ok": true, "data": {"queued": true}})
        }
        "shutdown" => {
            // Answer first, then stop: a client that gets no reply cannot tell
            // a refused command from a daemon that just exited.
            shared.request_stop();
            json!({"ok": true, "data": {"stopping": true, "radio": shared.radio}})
        }
        _ => {
            json!({"ok": false, "error": format!(
                "unknown cmd {cmd:?} (ping|status|packets|nodes|send|shutdown)")})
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
    /// `crc_err` moves the way the scan loop moves it: a frame that failed its
    /// CRC is still a hearing, so the slot's own counter counts it and `rx` does
    /// not. That is the whole reason `frames` is a slot sum and not `rx`.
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
        let minute = s.metrics_series(1).pop().expect("the current minute");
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
        assert_eq!(v["data"]["mqtt"]["configured"], false);
        assert_eq!(v["data"]["mqtt"]["connected"], false);
        assert_eq!(
            v["data"]["mqtt"]["note"],
            "this run has not reported its bus state yet"
        );
        assert!(
            v["data"]["mqtt"].get("broker").is_none(),
            "nothing to name before a connection: {}",
            v["data"]["mqtt"]
        );
        // And no format either: a run with no `[mqtt]` table deserialises to the
        // same defaults as one that asks for the firmware shape, so a row that
        // claimed a format would report a configuration that was never made.
        for field in ["format", "encryption", "gateway"] {
            assert!(
                v["data"]["mqtt"].get(field).is_none(),
                "`{field}` belongs to a run that configured a bus: {}",
                v["data"]["mqtt"]
            );
        }

        // A row pushed by the publisher, and a publish count that comes from the
        // counter rather than the stored row — the connection row is written on
        // state changes, the count on every PUBLISH.
        s.set_bus(BusView {
            configured: true,
            connected: true,
            broker: Some("127.0.0.1:1883".into()),
            client_id: Some("rustrepeater-primary".into()),
            topic_root: Some("rustrepeater/primary".into()),
            qos: 1,
            plaintext: false,
            since_epoch: Some(1_700_000_000),
            publishes: 0,
            note: None,
            skipped: None,
            // The firmware shape's own three fields: a row that says a publisher is
            // connected has to say what it is putting on the wire.
            format: Some("firmware".into()),
            encryption: Some(true),
            gateway: Some("!f00d1a2b".into()),
            last_error: Some(
                "broker refused the connection: bad user name or password (code 4)".into(),
            ),
        });
        s.note_bus_publish();
        s.note_bus_publish();
        let v = dispatch(&s, json!({"cmd": "status"}));
        assert_eq!(v["data"]["mqtt"]["connected"], true);
        assert_eq!(v["data"]["mqtt"]["publishes"], 2);
        assert_eq!(v["data"]["mqtt"]["topic_root"], "rustrepeater/primary");
        assert_eq!(v["data"]["mqtt"]["qos"], 1);
        assert_eq!(v["data"]["mqtt"]["plaintext"], false);
        assert_eq!(v["data"]["mqtt"]["format"], "firmware");
        assert_eq!(v["data"]["mqtt"]["encryption"], true);
        assert_eq!(v["data"]["mqtt"]["gateway"], "!f00d1a2b");
        assert!(
            v["data"]["mqtt"]["last_error"]
                .as_str()
                .unwrap()
                .contains("code 4"),
            "a refusal kept through the reconnect is the point: {}",
            v["data"]["mqtt"]["last_error"]
        );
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
        s.set_neighbours(vec![node("mc:b", 200), node("mc:a", 100)]);
        let v = dispatch(&s, json!({"cmd": "nodes", "n": 5}));
        assert_eq!(v["data"]["count"], 2);
        assert_eq!(v["data"]["nodes"][0]["id"], "mc:b");
        assert_eq!(v["data"]["nodes"][0]["name"], "rep");
        // The neighbour page's "direct" column reads these two, so they have to
        // actually be on the wire — `hops: null` would render as a third state
        // the page has no wording for.
        assert_eq!(v["data"]["nodes"][0]["hops"], 1);
        assert_eq!(v["data"]["nodes"][0]["direct_seen"], 0);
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
}
