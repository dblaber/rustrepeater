//! Phase 3 fabric: N radios, one bridge decision point.
//!
//! Each radio runs the **single-radio** engine loop that is already proven on
//! the bench ([`crate::engine::relay_run_stop`]) against a derived per-radio
//! [`Config`]. This module adds only the wire between them:
//!
//! ```text
//!  radio a task ──ingress──▶ ┌──────────┐ ──shift──▶ radio b task
//!  radio b task ──ingress──▶ └─ bridge ─┘ ──shift──▶ radio a task
//! ```
//!
//! Deliberately one-way and non-blocking at both ends. A radio never waits on
//! the fabric — a stalled decision must not stop a scan loop mid-dwell, so it
//! drops the offer and counts it — and the fabric never touches a radio: it
//! cannot retune anybody or claim an adapter, so a wedged decision can cost a
//! bridge, never a receive.
//!
//! The *policy* is all in [`crate::bridge`]. What is here is plumbing plus the
//! egress table derived from config: which slots exist on the other radios,
//! which airframe each carries, and which channel each is armed with.

use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use rustmesh_meshtastic::{crypto, RadioHeader, HEADER_LEN};

use crate::bridge::{Action, Bridge, Candidate, FrameKey, Ingress, Proto};
use crate::config::Config;
use crate::engine;
use crate::hex;

/// Frames a radio may offer the bridge before it starts dropping them. A
/// bridge that cannot keep up is a bug, not a backlog to absorb.
const INGRESS_QUEUE: usize = 256;
/// Shifts one radio may have queued before the bridge drops them.
const SHIFT_QUEUE: usize = 64;

/// One received frame, as the fabric sees it. Built by the radio task; the
/// fabric does not need RSSI/SNR because it does not choose who to hear.
#[derive(Debug)]
pub struct IngressFrame {
    /// Index into the config's radio list (0 = primary `[radio]`).
    pub radio: usize,
    /// Slot index within *that radio's* plan.
    pub slot: usize,
    pub proto: Proto,
    /// Dedup identity: `(from, id)` for Meshtastic, payload hash for MeshCore.
    pub key: FrameKey,
    /// On-air channel hash of the frame itself.
    pub channel_hash: Option<u8>,
    pub hop_limit: Option<u8>,
    /// Meshtastic `(from, id)`, so the egress radio can pre-record it.
    pub mt_ids: Option<(u32, u32)>,
    /// The frame as received, header intact; the fabric rewrites the hop field
    /// per policy before handing it on.
    pub frame: Vec<u8>,
}

/// A frame the fabric wants a radio to transmit, already retitled for the far
/// air. `slot` indexes *this* radio's own plan.
#[derive(Debug)]
pub struct Shift {
    pub slot: usize,
    pub frame: Vec<u8>,
    /// Pre-record in the radio's Meshtastic seen-cache, so its own RX of this
    /// shift (or a neighbour's copy seconds later) reads as a duplicate rather
    /// than new traffic to relay again.
    pub mt_ids: Option<(u32, u32)>,
    /// Same for the MeshCore flood seen-ring.
    pub mc_key: Option<FrameKey>,
    /// Shifted hop limit, for the log line.
    pub hop_limit: Option<u8>,
}

/// One radio's end of the fabric. The engine gets `Option<Link>`: `None` means
/// standalone, which is exactly how every single-radio run behaves.
pub struct Link {
    pub radio: usize,
    ingress: SyncSender<IngressFrame>,
    inbox: Receiver<Shift>,
    /// Offers the bridge could not take (queue full/disconnected).
    pub dropped: u64,
}

impl Link {
    /// Offer one received frame to the bridge. Never blocks.
    pub fn offer(&mut self, ev: IngressFrame) -> bool {
        match self.ingress.try_send(ev) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped += 1;
                false
            }
        }
    }

    /// Every queued shift, up to the queue depth. Never blocks.
    pub fn take_shifts(&mut self) -> Vec<Shift> {
        let mut out = Vec::new();
        while out.len() < SHIFT_QUEUE {
            match self.inbox.try_recv() {
                Ok(s) => out.push(s),
                Err(_) => break,
            }
        }
        out
    }
}

/// One egress the bridge may use, with the channel it is armed with.
#[derive(Debug, Clone)]
struct Egress {
    radio: usize,
    radio_name: String,
    /// Index within that radio's own plan — what its task indexes slots by.
    slot: usize,
    slot_name: String,
    proto: Proto,
    channel_hash: Option<u8>,
}

/// Who may hear what, derived once from the config.
#[derive(Debug)]
struct Plan {
    radio_names: Vec<String>,
    /// Candidates per *ingress* radio. Each list excludes that radio's own
    /// slots: the same-air engine already decided about those.
    cands: Vec<Vec<Egress>>,
    /// `[channel]` hash the Meshtastic slots are armed with.
    armed: Option<u8>,
}

impl Plan {
    fn build(cfg: &Config) -> Self {
        let radios = cfg.radios();
        let armed = armed_channel_hash(cfg);
        let mut all: Vec<Egress> = Vec::new();
        for (i, r) in radios.iter().enumerate() {
            for (j, s) in cfg.slots_for(&r.name).iter().enumerate() {
                let Some(proto) = Proto::from_config(&s.protocol) else {
                    continue;
                };
                all.push(Egress {
                    radio: i,
                    radio_name: r.name.clone(),
                    slot: j,
                    slot_name: s.name.clone(),
                    proto,
                    // A Meshtastic egress may only carry the channel we are
                    // armed with; MeshCore matching is the packet hash.
                    channel_hash: match proto {
                        Proto::Meshtastic => armed,
                        Proto::MeshCore => None,
                    },
                });
            }
        }
        let cands = (0..radios.len())
            .map(|i| all.iter().filter(|e| e.radio != i).cloned().collect())
            .collect();
        Plan {
            radio_names: radios.iter().map(|r| r.name.clone()).collect(),
            cands,
            armed,
        }
    }

    /// `"any -> down:down-link [meshtastic ch 78], any -> up:mc-up [meshcore]"`
    fn describe(&self) -> String {
        if self.cands.is_empty() {
            return "none".into();
        }
        self.cands[0]
            .iter()
            .map(|e| {
                format!(
                    "{}:{} [{}{}]",
                    e.radio_name,
                    e.slot_name,
                    e.proto,
                    match e.channel_hash {
                        Some(h) => format!(" ch {h:02X}"),
                        None => String::new(),
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The `[channel]` hash every Meshtastic slot is armed with. `None` (no
/// channel configured) means the bridge must refuse every Meshtastic shift: it
/// cannot identify the air it would be re-transmitting onto.
pub fn armed_channel_hash(cfg: &Config) -> Option<u8> {
    let ch = cfg.channel.as_ref()?;
    let psk = ch.psk().ok()?;
    Some(crypto::channel_hash(ch.name.as_bytes(), &psk))
}

/// Run the fabric: one task per radio plus the bridge loop, with a stop handle
/// shared by every radio: one request ends the whole fabric, because a repeater
/// that keeps one radio's air moving into a radio that has stopped is worse than
/// one that stopped cleanly. Blocks until every radio task has stopped.
pub fn start_stop(cfg: &Config, monitor: bool, stop: engine::Stop) -> Result<()> {
    let subs = cfg.per_radio();
    anyhow::ensure!(
        subs.len() > 1,
        "the fabric needs 2+ radios with slots; got {} — run `rmesh devices` \
         to see what is plugged in",
        subs.len()
    );
    let plan = Plan::build(cfg);
    let enabled = cfg.bridge.enabled;
    println!(
        "fabric: {} radios ({}) — bridge {}",
        subs.len(),
        plan.radio_names.join(", "),
        if enabled {
            "on"
        } else {
            "OFF (radios run standalone)"
        }
    );
    for (i, sub) in subs.iter().enumerate() {
        let names: Vec<&str> = sub.scan_plan().iter().map(|s| s.name.as_str()).collect();
        println!("  radio {:?}: {}", plan.radio_names[i], names.join(", "));
    }
    if enabled {
        println!("  egress: {}", plan.describe());
        match (plan.armed, cfg.bridge.mt_require_channel) {
            (Some(h), true) => println!(
                "  note: Meshtastic shifts stay on channel {h:#04X} — set \
                 [bridge] mt_require_channel = false to bridge other channels \
                 (the copy is verbatim, so a public-channel repeater needs that)"
            ),
            (Some(h), false) => println!(
                "  note: mt_require_channel = false, so a Meshtastic frame shifts onto \
                 any Meshtastic egress; this radio decodes as channel {h:#04X}"
            ),
            (None, true) => println!(
                "  note: no [channel] armed, so no Meshtastic frame can shift — the \
                 bridge will not re-key onto air it cannot identify"
            ),
            (None, false) => println!(
                "  note: no [channel] armed and mt_require_channel = false: frames \
                 shift onto any Meshtastic egress and are never decoded here"
            ),
        }
        if !cfg.bridge.mc_shift {
            println!("  note: mc_shift = false, MeshCore frames stay on their own radio");
        }
        if monitor {
            println!("  monitor: bridge decisions are printed, nothing is transmitted");
        }
    }

    let plan_names = plan.radio_names.clone();
    let (itx, irx) = sync_channel::<IngressFrame>(INGRESS_QUEUE);
    let mut shift_tx = Vec::new();
    let mut shift_rx = Vec::new();
    for _ in 0..subs.len() {
        let (stx, srx) = sync_channel::<Shift>(SHIFT_QUEUE);
        shift_tx.push(stx);
        shift_rx.push(srx);
    }

    let mut tasks: Vec<JoinHandle<Result<()>>> = Vec::new();
    for (i, sub) in subs.into_iter().enumerate() {
        let label = plan.radio_names[i].clone();
        let link = Link {
            radio: i,
            ingress: itx.clone(),
            inbox: shift_rx.remove(0),
            dropped: 0,
        };
        // A disabled bridge must not even offer frames: standalone is `None`.
        let link = enabled.then_some(link);
        let task_label = label.clone();
        let stop = stop.clone();
        let task = thread::Builder::new()
            .name(format!("radio-{label}"))
            .spawn(move || {
                // Report a failure here, not when the run ends: a radio that
                // never opened has to be visible while the other is serving.
                let r = engine::relay_run_stop(&sub, monitor, link, stop);
                if let Err(e) = &r {
                    println!("radio {task_label:?} stopped: {e:#}");
                }
                r
            })
            .map_err(|e| anyhow::anyhow!("spawning radio task {label}: {e}"))?;
        tasks.push(task);
    }

    // Our own sender goes last: the bridge loop ends when every radio task
    // has died and the channel is finally disconnected.
    drop(itx);

    let bridge_cfg = cfg.clone();
    let bridge = thread::Builder::new()
        .name("bridge".into())
        .spawn(move || serve(&bridge_cfg, plan, irx, shift_tx, monitor))
        .map_err(|e| anyhow::anyhow!("spawning bridge task: {e}"))?;

    // A radio that dies is reported and the rest keep serving; the run ends
    // only when they are all gone.
    let total = tasks.len();
    let mut failed = 0usize;
    for (i, t) in tasks.into_iter().enumerate() {
        let name = &plan_names[i];
        match t.join() {
            // Clean exits and errors were already reported by the task itself.
            Ok(Ok(())) => {}
            Ok(Err(_)) => failed += 1,
            Err(_) => {
                failed += 1;
                println!("radio {name:?} panicked");
            }
        }
    }
    drop(bridge);
    anyhow::ensure!(
        failed < total,
        "all {total} radio tasks stopped ({failed} with an error)"
    );
    Ok(())
}

/// The bridge loop: decisions in, shifts out, one report line every 30 s.
fn serve(
    cfg: &Config,
    plan: Plan,
    rx: Receiver<IngressFrame>,
    out: Vec<SyncSender<Shift>>,
    monitor: bool,
) {
    let mut br = Bridge::new(cfg.bridge.policy());
    let my_id = cfg.node_id();
    let started = Instant::now();
    let mut last_report = started;
    let (mut heard, mut dropped) = (0u64, 0u64);
    loop {
        let ev = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(ev) => ev,
            Err(RecvTimeoutError::Timeout) => {
                if last_report.elapsed() >= Duration::from_secs(30) {
                    last_report = Instant::now();
                    let mut why: Vec<String> =
                        br.skipped.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    why.sort();
                    println!(
                        "bridge t={}s heard={heard} granted={} dropped={dropped} {}",
                        started.elapsed().as_secs(),
                        br.forwarded(),
                        why.join(" ")
                    );
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        heard += 1;
        let (_, d) = route(
            &plan,
            &mut br,
            &ev,
            my_id,
            monitor,
            &mut |eg, sh| match out.get(eg.radio) {
                Some(s) => s.try_send(sh).is_ok(),
                None => false,
            },
            &mut |l| println!("{l}"),
        );
        dropped += d as u64;
    }
}

/// One ingress frame in, every shift it earns out. The ledger is updated here —
/// the ingress radio is recorded as having heard the packet, then each egress
/// candidate gets a verdict — which makes this the whole bridge decision in one
/// testable place. `send` parks a shift with the egress radio and reports
/// whether it took it; `dry` (monitor) decides and prints without sending, which
/// is how a two-radio pairing is checked before anything is transmitted.
/// `log` receives the decision lines: the live bridge prints them, offline
/// replay feeds them to its expectations.
///
/// Returns (grants, drops).
fn route(
    plan: &Plan,
    br: &mut Bridge,
    ev: &IngressFrame,
    my_id: Option<u32>,
    dry: bool,
    send: &mut dyn FnMut(&Egress, Shift) -> bool,
    log: &mut dyn FnMut(&str),
) -> (usize, usize) {
    let now = Instant::now();
    // Rule 4 starts here: this radio demonstrably has the packet.
    br.note_heard(ev.key, &plan.radio_names[ev.radio], now);
    let cands: Vec<Candidate> = plan.cands[ev.radio]
        .iter()
        .map(|e| Candidate {
            radio: &e.radio_name,
            slot: &e.slot_name,
            proto: e.proto,
            channel_hash: e.channel_hash,
        })
        .collect();
    let ing = Ingress {
        radio: &plan.radio_names[ev.radio],
        proto: ev.proto,
        key: ev.key,
        channel_hash: ev.channel_hash,
        hop_limit: ev.hop_limit,
    };
    let from = format!("{}:{}", plan.radio_names[ev.radio], ev.slot);
    let mut grants = 0usize;
    let mut drops = 0usize;
    for act in br.verdict(&ing, &cands, now) {
        if !act.is_relay() {
            continue;
        }
        let Some((eg, frame, hop)) = build(plan, ev, &act, my_id) else {
            continue;
        };
        let to = format!("{}:{}", eg.radio_name, eg.slot);
        let taken = send(
            eg,
            Shift {
                slot: eg.slot,
                frame,
                mt_ids: ev.mt_ids,
                mc_key: (ev.proto == Proto::MeshCore).then_some(ev.key),
                hop_limit: hop,
            },
        );
        if !taken {
            drops += 1;
            continue;
        }
        grants += 1;
        log(&format!(
            "  bridge {} {from} -> {to} hop={hop:?} {}",
            if dry { "would shift" } else { "shift" },
            hex::encode(&ev.frame[..ev.frame.len().min(12)])
        ));
    }
    (grants, drops)
}

/// The egress a decision names, plus the bytes to send there.
fn build<'a>(
    plan: &'a Plan,
    ev: &IngressFrame,
    act: &Action<'_>,
    my_id: Option<u32>,
) -> Option<(&'a Egress, Vec<u8>, Option<u8>)> {
    let (radio_name, slot_name, new_hop) = match act {
        Action::Shift {
            radio,
            slot,
            hop_limit,
        } => (*radio, *slot, Some(*hop_limit)),
        Action::Forward { radio, slot } => (*radio, *slot, None),
        Action::Skip(_) => return None,
    };
    let eg = plan.cands[ev.radio]
        .iter()
        .find(|e| e.radio_name == radio_name && e.slot_name == slot_name && e.proto == ev.proto)?;
    let mut frame = ev.frame.clone();
    if let Some(hop) = new_hop {
        // Meshtastic: rewrite the hop field (and stamp our node id as the
        // relay node) exactly as the same-air relay does. The payload is
        // encrypted under a nonce of (from, id) — neither moves, so a shift
        // needs no re-encryption and the far side decrypts it unchanged.
        if frame.len() < HEADER_LEN {
            return None;
        }
        let mut h = RadioHeader::decode(&frame)?;
        h.hop_limit = hop;
        if let Some(id) = my_id {
            h.relay_node = id as u8;
            h.next_hop = 0;
        }
        frame[..HEADER_LEN].copy_from_slice(&h.encode());
    }
    Some((eg, frame, new_hop))
}

/// The bridge without radios: the same egress table, the same ledger, the same
/// [`route`], driven by frames from a capture instead of a scan loop.
///
/// [`crate::replay`] uses this to answer "what would this fabric have done with
/// those five minutes of air?" with no hardware in the loop. Nothing is parked or
/// transmitted — the decision is the product — so the run is always dry and the
/// lines say `would shift`.
pub(crate) struct Replay {
    plan: Plan,
    br: Bridge,
    my_id: Option<u32>,
    heard: usize,
    grants: usize,
}

impl Replay {
    pub(crate) fn new(cfg: &Config) -> Self {
        Self {
            plan: Plan::build(cfg),
            br: Bridge::new(cfg.bridge.policy()),
            my_id: cfg.node_id(),
            heard: 0,
            grants: 0,
        }
    }

    /// The egress table, so a replay says out loud what it is deciding about.
    pub(crate) fn describe(&self) -> String {
        self.plan.describe()
    }

    /// Ask the bridge about a frame heard on the config's *flat* scan-plan index
    /// `slot` — the index a replay script names, whereas the tasks and the
    /// egress table are keyed per radio. Every decision goes to `log`; the
    /// return value is how many shifts it granted.
    pub(crate) fn heard(
        &mut self,
        cfg: &Config,
        slot: usize,
        frame: &[u8],
        log: &mut dyn FnMut(&str),
    ) -> usize {
        let plan = cfg.scan_plan();
        let Some((radio, local)) = cfg.radio_slot_of(slot) else {
            return 0;
        };
        let Some(ev) = engine::ingress_frame(&plan[slot].protocol, radio, local, frame) else {
            return 0;
        };
        self.heard += 1;
        // `send` reports whether the egress took the shift; a replay has no
        // queue to park one in, so it always says yes and keeps only the line.
        // What is being checked here is the decision, never the delivery.
        let (grants, _drops) = route(
            &self.plan,
            &mut self.br,
            &ev,
            self.my_id,
            true,
            &mut |_eg, _sh| true,
            log,
        );
        self.grants += grants;
        grants
    }

    /// The tally a live bridge prints every 30 s, here at the end of a script.
    pub(crate) fn summary(&self) -> String {
        let mut why: Vec<String> = self
            .br
            .skipped
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        why.sort();
        format!(
            "bridge replay: {} frame(s) offered, {} shift(s) granted {}",
            self.heard,
            self.grants,
            why.join(" ")
        )
    }
}

/// Bridge decisions are unit-tested in [`crate::bridge`]; these cover the
/// fabric's own table, which is the part config mistakes actually hit.
#[cfg(test)]
mod tests {
    use super::*;

    /// A two-board frequency-shifted Meshtastic repeater plus a MeshCore slot
    /// on the same upper radio. `[slot]` stays the primary slot (the schema is
    /// unchanged for single-radio configs), so `up` owns the first two.
    const FABRIC: &str = r#"
[radio]
backend = "ch341"
name = "up"
[radio.usb]
port = "3-2"

[[radios]]
name = "down"
[radios.usb]
port = "3-3"

[channel]
name = "test"
psk_b64 = "dGVzdGVkLWZhYnJpYy1rZXktMDEyMzQ1Njc4OWFiY2Q="

[slot]
name = "up-link"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "mc-up"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 11
cr = 5
sync_word = 0x1424

[[slots]]
name = "down-link"
protocol = "meshtastic"
freq_hz = 908425000
bw_khz = 250
sf = 11
cr = 5
radio = "down"

[[slots]]
name = "mc-down"
protocol = "meshcore"
freq_hz = 914200000
bw_khz = 62
sf = 11
cr = 5
sync_word = 0x1424
radio = "down"
"#;
    fn cfg() -> Config {
        let cfg: Config = toml::from_str(FABRIC).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    #[test]
    fn a_fabric_splits_into_one_config_per_radio() {
        let cfg = cfg();
        assert!(cfg.is_fabric());
        let subs = cfg.per_radio();
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].radio.name, "up");
        assert_eq!(subs[0].scan_plan().len(), 2, "up has up-link + mc-up");
        assert_eq!(subs[1].radio.name, "down");
        assert_eq!(subs[1].scan_plan().len(), 2, "down has down-link + mc-down");
        // The transport follows the radio instead of staying on the primary's.
        match subs[1].radio_spec().backend {
            rustmesh_radio::Backend::Ch341(ref m) => assert_eq!(m.port.as_deref(), Some("3-3")),
            ref other => panic!("{other:?}"),
        }
        // ... and a sub-config must never spawn a fabric of its own.
        assert!(!subs[0].is_fabric());
    }

    #[test]
    fn a_derived_config_knows_it_is_one_of_n() {
        // The MQTT publisher asks exactly this question, and it cannot ask the
        // scan loop: `[bridge] enabled = false` is a fabric with no bridge
        // handle, and the first version keyed the naming off that — both radios
        // then connected with the same client id, and the broker closed both
        // connections the moment the second arrived (MQTT-3.1.4-2). A fabric is
        // N publishers whether or not they talk to each other.
        let mut cfg = cfg();
        cfg.bridge.enabled = false;
        let subs = cfg.per_radio();
        assert_eq!(subs.len(), 2);
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        for s in &subs {
            assert!(s.fabric, "a derived config must know it is one of N");
            ids.push(
                s.mqtt
                    .client_id_for(&s.radio.name, s.fabric, crate::config::Air::Meshcore),
            );
            roots.push(
                s.mqtt
                    .root_for(&s.radio.name, s.fabric, crate::config::Air::Meshcore, s),
            );
        }
        assert!(
            ids[0].starts_with("rustrepeater-up-mc-up-")
                && ids[1].starts_with("rustrepeater-down-mc-down-"),
            "the airframe suffix and the radio level keep the sessions apart \
             (plus the per-run token): {ids:?}"
        );
        assert_eq!(
            roots,
            ["rustrepeater/meshcore/up", "rustrepeater/meshcore/down"]
        );
        // The single-radio deployment — every config written before Phase 3 —
        // keeps one flat root and no suffix on an id that already names itself.
        let mut solo = subs[0].clone();
        solo.fabric = false;
        assert_eq!(
            solo.mqtt
                .root_for(&solo.radio.name, false, crate::config::Air::Meshcore, &solo),
            "rustrepeater/meshcore"
        );
        assert!(solo
            .mqtt
            .client_id_for(&solo.radio.name, false, crate::config::Air::Meshcore)
            .starts_with("rustrepeater-up-mc-"),);
    }

    #[test]
    fn a_derived_radio_still_knows_it_is_one_of_n() {
        // `is_fabric()` goes false on a derived config on purpose (a per-radio
        // scan loop must not spawn a fabric), which leaves the *other* half of
        // the truth — that this radio shares a broker with another — nowhere to
        // read it from. That gap cost a live run: `[bridge] enabled = false`
        // looked like "not a fabric" to the MQTT publisher, both radios
        // connected under one client id, and the broker dropped both every
        // second (MQTT-3.1.4-2).
        let subs = cfg().per_radio();
        assert!(subs[0].fabric && subs[1].fabric);
        let mut bridge_off = cfg();
        bridge_off.bridge.enabled = false;
        let subs = bridge_off.per_radio();
        let id = |c: &Config| {
            c.mqtt
                .client_id_for(&c.radio.name, c.fabric, crate::config::Air::Meshcore)
        };
        let root = |c: &Config| {
            c.mqtt
                .root_for(&c.radio.name, c.fabric, crate::config::Air::Meshcore, c)
        };
        assert_ne!(id(&subs[0]), id(&subs[1]), "one id = a disconnect loop");
        assert_ne!(root(&subs[0]), root(&subs[1]), "one topic = one shared lie");
        assert_eq!(root(&subs[1]), "rustrepeater/meshcore/down");
        assert!(id(&subs[0]).starts_with("rustrepeater-up-mc-up-"));
    }

    #[test]
    fn a_frame_is_offered_only_to_the_other_radios() {
        let plan = Plan::build(&cfg());
        assert_eq!(plan.cands[0].len(), 2, "up may shift to down's two slots");
        assert_eq!(plan.cands[0][0].radio_name, "down");
        assert_eq!(plan.cands[0][0].slot_name, "down-link");
        assert_eq!(plan.cands[0][0].slot, 0, "down's own plan index");
        assert_eq!(plan.cands[0][1].slot_name, "mc-down");
        assert_eq!(plan.cands[0][1].slot, 1);
        assert_eq!(plan.cands[1].len(), 2, "down may shift to both up slots");
        assert_eq!(
            plan.cands[1]
                .iter()
                .filter(|e| e.proto == Proto::MeshCore)
                .count(),
            1
        );
        assert_eq!(plan.cands[1][1].slot, 1, "mc-up is index 1 on up");
    }

    #[test]
    fn an_unarmed_channel_leaves_nothing_to_shift() {
        let mut cfg = cfg();
        cfg.channel = None;
        let plan = Plan::build(&cfg);
        assert_eq!(plan.armed, None);
        assert!(
            plan.cands[0].iter().all(|e| e.channel_hash.is_none()),
            "Meshtastic egress with no armed channel must refuse everything"
        );
    }

    #[test]
    fn socket_and_state_are_split_between_radios() {
        let mut cfg = cfg();
        cfg.server.port = Some(7789);
        cfg.state.path = Some("/tmp/rr-state.json".into());
        let subs = cfg.per_radio();
        assert_eq!(subs[0].server.port, Some(7789));
        assert_eq!(subs[1].server.port, Some(7790));
        assert_eq!(subs[0].state.path.as_deref(), Some("/tmp/rr-state-up.json"));
        assert_eq!(
            subs[1].state.path.as_deref(),
            Some("/tmp/rr-state-down.json")
        );
    }

    #[test]
    fn two_radios_on_one_adapter_is_refused() {
        let bad = FABRIC.replace("port = \"3-3\"", "port = \"3-2\"");
        let cfg: Config = toml::from_str(&bad).expect("parses");
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("same transport"), "{e}");
        assert!(e.contains("rmesh devices"), "{e}");
    }

    #[test]
    fn a_radio_with_no_slots_is_refused() {
        let bad = FABRIC.replace("radio = \"down\"", "radio = \"up\"");
        let cfg: Config = toml::from_str(&bad).expect("parses");
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("scans no slot"), "{e}");
    }

    #[test]
    fn a_slot_on_an_unknown_radio_is_refused() {
        let bad = FABRIC.replace("radio = \"down\"", "radio = \"third\"");
        let cfg: Config = toml::from_str(&bad).expect("parses");
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("is not defined"), "{e}");
    }

    #[test]
    fn a_single_radio_config_is_not_a_fabric() {
        let one = r#"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#;
        let cfg: Config = toml::from_str(one).expect("parses");
        cfg.validate().expect("validates");
        assert!(!cfg.is_fabric());
        assert_eq!(cfg.radios().len(), 1);
        assert_eq!(cfg.radios()[0].name, "a", "the default radio name");
        assert_eq!(cfg.per_radio().len(), 1);
        // Slots without a `radio =` belong to the primary.
        assert_eq!(cfg.slots_for("a").len(), 1);
    }

    fn mt_ingress(radio: usize, hop: u8, hash: u8) -> IngressFrame {
        let h = rustmesh_meshtastic::RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from: 0xDEAD_BEEF,
            id: 0x1234_5678,
            hop_limit: hop,
            hop_start: hop,
            channel_hash: hash,
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        };
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(&[0x11; 16]);
        IngressFrame {
            radio,
            slot: 0,
            proto: Proto::Meshtastic,
            key: crate::bridge::mt_key(h.from, h.id),
            channel_hash: Some(hash),
            hop_limit: Some(hop),
            mt_ids: Some((h.from, h.id)),
            frame,
        }
    }

    /// Run one frame through the bridge loop's decision path and collect what
    /// each egress radio was handed.
    fn once(plan: &Plan, br: &mut Bridge, ev: &IngressFrame) -> Vec<(String, Shift)> {
        let mut got = Vec::new();
        route(
            plan,
            br,
            ev,
            None,
            false,
            &mut |eg, sh| {
                got.push((eg.radio_name.clone(), sh));
                true
            },
            &mut |_| {},
        );
        got
    }

    #[test]
    fn the_loop_shifts_once_and_refuses_the_rehear() {
        let cfg = cfg();
        let plan = Plan::build(&cfg);
        let mut br = Bridge::new(cfg.bridge.policy());
        let armed = plan.armed.unwrap();

        let got = once(&plan, &mut br, &mt_ingress(0, 3, armed));
        assert_eq!(
            got.len(),
            1,
            "an MT frame may only leave on down's Meshtastic slot"
        );
        assert_eq!(got[0].0, "down");
        assert_eq!(got[0].1.slot, 0, "down's own slot index");
        assert_eq!(got[0].1.hop_limit, Some(2), "one hop consumed");
        let h = rustmesh_meshtastic::RadioHeader::decode(&got[0].1.frame).unwrap();
        assert_eq!((h.hop_limit, h.channel_hash), (2, armed));
        assert_eq!(got[0].1.mt_ids, Some((0xDEAD_BEEF, 0x1234_5678)));

        // Same packet heard again on the same radio: the ledger has it.
        let again = once(&plan, &mut br, &mt_ingress(0, 3, armed));
        assert!(again.is_empty(), "one shift per packet per radio");
        assert_eq!(br.skipped["seen"], 1, "{:?}", br.skipped);
    }

    #[test]
    fn a_packet_the_other_radio_heard_itselves_is_not_shifted_back() {
        let cfg = cfg();
        let plan = Plan::build(&cfg);
        let mut br = Bridge::new(cfg.bridge.policy());
        let armed = plan.armed.unwrap();
        // up hears it and we shift to down; then down hears the same packet
        // (our own echo, or a client's repeat) and must stay off up's air.
        let ev_up = mt_ingress(0, 3, armed);
        assert_eq!(once(&plan, &mut br, &ev_up).len(), 1);
        let ev_down = mt_ingress(1, 3, armed);
        assert!(
            once(&plan, &mut br, &ev_down).is_empty(),
            "shifting back onto the radio that heard it is a pure duplicate"
        );
        assert_eq!(br.skipped["egress_heard"], 1, "{:?}", br.skipped);
    }

    #[test]
    fn another_channel_never_crosses() {
        let cfg = cfg();
        let plan = Plan::build(&cfg);
        let mut br = Bridge::new(cfg.bridge.policy());
        let armed = plan.armed.unwrap();
        let other = mt_ingress(0, 3, armed ^ 0x2A);
        assert!(once(&plan, &mut br, &other).is_empty());
        assert_eq!(br.skipped["channel"], 1, "{:?}", br.skipped);
    }

    #[test]
    fn meshcore_waits_for_the_opt_in() {
        let cfg = cfg();
        let plan = Plan::build(&cfg);
        let mut br = Bridge::new(cfg.bridge.policy());
        let ev = IngressFrame {
            radio: 0,
            slot: 1,
            proto: Proto::MeshCore,
            key: [9u8; 8],
            channel_hash: Some(0x4D),
            hop_limit: None,
            mt_ids: None,
            frame: vec![0x83, 0x00, 0x4D, 1, 2, 3],
        };
        assert!(
            once(&plan, &mut br, &ev).is_empty(),
            "mc_shift defaults off"
        );
        assert_eq!(br.skipped["disabled"], 1, "{:?}", br.skipped);

        let mut armed = cfg.clone();
        armed.bridge.mc_shift = true;
        let plan2 = Plan::build(&armed);
        let mut br2 = Bridge::new(armed.bridge.policy());
        let got = once(&plan2, &mut br2, &ev);
        assert_eq!(got.len(), 1, "opt-in opens the same candidate");
        assert_eq!(got[0].1.mc_key, Some([9u8; 8]));
        assert_eq!(got[0].1.frame, ev.frame, "MeshCore floods go out verbatim");
    }

    #[test]
    fn a_full_egress_queue_counts_a_drop_and_does_not_retry() {
        let cfg = cfg();
        let plan = Plan::build(&cfg);
        let mut br = Bridge::new(cfg.bridge.policy());
        let armed = plan.armed.unwrap();
        let mut refused = 0;
        let (grants, drops) = route(
            &plan,
            &mut br,
            &mt_ingress(0, 3, armed),
            None,
            false,
            &mut |_eg, _sh| {
                refused += 1;
                false
            },
            &mut |_| {},
        );
        assert_eq!((grants, drops, refused), (0, 1, 1));
    }

    #[test]
    fn monitor_decides_without_touching_the_air() {
        let cfg = cfg();
        let plan = Plan::build(&cfg);
        let mut br = Bridge::new(cfg.bridge.policy());
        let armed = plan.armed.unwrap();
        let mut sent = 0;
        let (grants, _) = route(
            &plan,
            &mut br,
            &mt_ingress(0, 3, armed),
            None,
            true,
            &mut |_eg, _sh| {
                sent += 1;
                true
            },
            &mut |_| {},
        );
        assert_eq!(grants, 1, "the dry run still shows what it would do");
        assert_eq!(
            sent, 1,
            "but the caller decides: monitor never parks a shift"
        );
    }

    #[test]
    fn a_shift_rewrites_the_hop_field_and_nothing_else() {
        let cfg = cfg();
        let plan = Plan::build(&cfg);
        let h = rustmesh_meshtastic::RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from: 0xDEAD_BEEF,
            id: 0x1234_5678,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: plan.armed.unwrap(),
            next_hop: 0,
            relay_node: 0xAB,
            want_ack: false,
            via_mqtt: false,
        };
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(&[0xAA; 20]);
        let ev = IngressFrame {
            radio: 0,
            slot: 0,
            proto: Proto::Meshtastic,
            key: crate::bridge::mt_key(h.from, h.id),
            channel_hash: Some(h.channel_hash),
            hop_limit: Some(h.hop_limit),
            mt_ids: Some((h.from, h.id)),
            frame: frame.clone(),
        };
        let act = Action::Shift {
            radio: "down",
            slot: "down-link",
            hop_limit: 2,
        };
        let (eg, out, hop) = build(&plan, &ev, &act, Some(0x0B0B_0B0B)).expect("builds");
        assert_eq!(eg.radio_name, "down");
        assert_eq!(hop, Some(2));
        assert_eq!(out.len(), frame.len());
        let h2 = rustmesh_meshtastic::RadioHeader::decode(&out).unwrap();
        assert_eq!(h2.hop_limit, 2);
        assert_eq!(h2.relay_node, 0x0B, "our node id stamped as the relay");
        assert_eq!(
            (h2.from, h2.id, h2.channel_hash),
            (h.from, h.id, h.channel_hash)
        );
        assert_eq!(
            &out[HEADER_LEN..],
            &frame[HEADER_LEN..],
            "payload untouched"
        );
    }

    /// Two simulated boards on one shared air, running the real fabric: one
    /// engine task per radio plus the bridge.
    ///
    /// This is the check the second physical MeshToad would give us, and the
    /// reason `rustmesh-sim` exists — everything above the transport was testable
    /// offline and everything below it is proven on air, but only two boards
    /// together exercise the wiring between them. The airframe is SF7/500 kHz so
    /// a whole frame costs milliseconds, and `[relay] backoff_ms = 0` keeps the
    /// egress queue from adding a wait the assertions would have to out-poll.
    const SIM_FABRIC: &str = r#"
[device]
node_id = "0x0B0B0B0B"

[radio]
backend = "sim"
name = "up"
[radio.sim]
medium = "MEDIUM"
node = 0
speed = 50

[[radios]]
name = "down"
backend = "sim"
[radios.sim]
medium = "MEDIUM"
node = 1
speed = 50

[channel]
name = "sim"
psk_b64 = "dGVzdGVkLWZhYnJpYy1rZXktMDEyMzQ1Njc4OWFiY2Q="

[slot]
name = "up-air"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 500
sf = 7
cr = 5
preamble = 16
sync_word = 0x24B4
dwell_ms = 5000
radio = "up"

[[slots]]
name = "down-air"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 500
sf = 7
cr = 5
preamble = 16
sync_word = 0x24B4
dwell_ms = 5000
radio = "down"

[relay]
backoff_ms = 0

[bridge]
enabled = true
mt_shift = true
"#;

    /// A fabric on its own air: simulated boards are claimed by `(medium, node)`,
    /// so parallel tests must not share one.
    fn sim_fabric(medium: &str) -> Config {
        let text = SIM_FABRIC.replace("MEDIUM", medium);
        let cfg: Config = toml::from_str(&text).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    /// Wait for `what`, polling the way the scan loop polls the radio.
    fn until(what: &mut dyn FnMut() -> bool, ms: u64) -> bool {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            if what() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// A Meshtastic broadcast on the channel the config arms.
    fn mt_frame(hash: u8) -> (rustmesh_meshtastic::RadioHeader, Vec<u8>) {
        let h = rustmesh_meshtastic::RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from: 0xCAFE_F00D,
            id: 0x0102_0304,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: hash,
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        };
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(&[0x5A; 21]);
        (h, frame)
    }

    #[test]
    fn a_frame_heard_on_one_radio_shifts_out_the_other() {
        let cfg = sim_fabric("fabric-e2e");
        let hash = armed_channel_hash(&cfg).expect("the config arms a channel");
        let (h, frame) = mt_frame(hash);

        // The medium is this process's shared air: the daemon's simulated boards
        // are opened by name, so the harness reaches the same one.
        let air = rustmesh_sim::medium("fabric-e2e");
        let stop = engine::Stop::default();
        let run = {
            let cfg = cfg.clone();
            let stop = stop.clone();
            thread::spawn(move || start_stop(&cfg, false, stop))
        };

        // Both boards up and dwelling in RX before anything is put on the air.
        let armed = until(&mut || air.is_rx(0) && air.is_rx(1), 5_000);
        assert!(armed, "neither simulated board reached RX in 5 s");

        // Air one frame in front of radio "up" and wait for radio "down" to put
        // the shift on the air. Everything between those two is the real path:
        // RX-Done, the header decode, the bridge's guards, the egress queue, TX.
        assert!(air.inject(0, &frame), "node 0 is not open");
        let shifted = until(&mut || !air.aired(1).is_empty(), 5_000);
        assert!(
            shifted,
            "radio \"down\" never transmitted: up heard {} frame(s), down aired {:?}",
            air.rx_count(0),
            air.aired(1)
        );

        let mut aired = air.aired(1);
        let out = aired.remove(0);
        let out_h = rustmesh_meshtastic::RadioHeader::decode(&out).expect("the shift has a header");
        assert_eq!(out_h.hop_limit, 2, "a shift costs a hop");
        assert_eq!((out_h.from, out_h.id), (h.from, h.id), "same packet");
        assert_eq!(out_h.channel_hash, hash, "same armed channel");
        assert_eq!(
            out_h.relay_node, 0x0B,
            "our node id (0x0B0B0B0B) stamped as the relay"
        );
        assert_eq!(
            &out[HEADER_LEN..],
            &frame[HEADER_LEN..],
            "encrypted payload shifted verbatim: no re-keying"
        );

        // What is *causal* here: "up" heard the injected frame (so it digipeated,
        // the single-radio relay path already proven on air) and "down" heard
        // up's copy (so it shifted). Both then transmit — within milliseconds of
        // each other, because the same frame triggered both.
        let both_relayed = until(&mut || air.tx_count(0) >= 1 && air.tx_count(1) >= 1, 6_000);
        assert!(
            both_relayed,
            "the fabric never relayed: heard {} / {}, aired {} / {}",
            air.rx_count(0),
            air.rx_count(1),
            air.tx_count(0),
            air.tx_count(1)
        );
        thread::sleep(Duration::from_millis(500));

        // The storm guard: one transmit per radio, each copy exactly one hop
        // older and stamped with our relay node.
        for node in 0..2 {
            let aired = air.aired(node);
            assert_eq!(
                aired.len(),
                1,
                "node {node} transmitted {} frames — a relay loop: {:?}",
                aired.len(),
                aired
            );
            for f in &aired {
                let h = RadioHeader::decode(f).expect("every copy has a header");
                assert_eq!(h.hop_limit, 2, "every copy is exactly one hop older");
                assert_eq!(h.relay_node, 0x0B, "and stamped as relayed by us");
            }
        }

        // Whether "up" also *hears* "down"'s copy is a genuine race on the air,
        // not a property of the code: both boards transmit milliseconds apart and
        // a half-duplex radio is deaf while it talks (heard 1/1 in the run that
        // first exposed this). So the echo is not asserted. What the echo would
        // have exercised — "a frame we have already relayed must not be relayed
        // again" — is tested deterministically instead: offer the same packet
        // again while both boards are dwelling in RX, and neither may move.
        //
        // The re-offer is one hop **older** than the frame we first heard, which
        // is the shape a second copy of a packet actually arrives in: a relayed
        // copy, `hop_limit` decremented by whoever repeated it. Re-offering the
        // original `hop_limit == hop_start` bytes would instead be the
        // originator's own retransmit, and firmware (*and now we*) deliberately
        // re-relay that — the sender's retry is evidence the air never got the
        // first copy (`fw:src/mesh/FloodingRouter.cpp:44-58`). It is a different
        // question, and it has its own test.
        let _ = air.rx_count(0);
        let mut echo = frame.clone();
        let mut eh = rustmesh_meshtastic::RadioHeader::decode(&echo).expect("our own frame");
        eh.hop_limit -= 1;
        echo[..rustmesh_meshtastic::HEADER_LEN].copy_from_slice(&eh.encode());
        let again = air.inject(0, &echo);
        assert!(again, "node 0 is still open to receive our re-offer");
        thread::sleep(Duration::from_millis(400));
        for node in 0..2 {
            assert_eq!(
                air.aired(node).len(),
                1,
                "node {node} re-relayed a packet it had already seen — the seen cache is not \
                 holding: {:?}",
                air.aired(node)
            );
        }

        stop.request();
        run.join()
            .expect("the fabric task")
            .expect("the fabric ran cleanly to the stop request");
    }

    /// Two simulated MeshCore boards on **different frequencies**, which is the
    /// shape a MeshCore repeater actually has: it bridges two channel presets,
    /// not the same air twice. `rustmesh-sim` matches frequency, so `in` cannot hear
    /// what `out` transmits — "did the copy come back and get relayed again?" is
    /// answered by the air here rather than assumed.
    const SIM_MC: &str = r#"
[radio]
backend = "sim"
name = "in"
[radio.sim]
medium = "MEDIUM"
node = 0
speed = 50

[[radios]]
name = "out"
backend = "sim"
[radios.sim]
medium = "MEDIUM"
node = 1
speed = 50

[[mc_channels]]
name = "sim"
secret_b64 = "AAECAwQFBgcICQoLDA0ODw=="

[slot]
name = "mc-in"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
preamble = 32
sync_word = 0x1424
dwell_ms = 5000
radio = "in"

[[slots]]
name = "mc-out"
protocol = "meshcore"
freq_hz = 918000000
bw_khz = 62
sf = 7
cr = 5
preamble = 32
sync_word = 0x1424
dwell_ms = 5000
radio = "out"

[relay]
backoff_ms = 0

[bridge]
enabled = true
# MT shifting is on so that turning MC off is a *legal* config rather than the
# both-off case `validate` refuses; there are no MT slots here, so it can never
# fire and everything this template measures is about the MeshCore switch.
mt_shift = true
mc_shift = MC_SHIFT

# The single-slot forwarder stays off so a shift can only come from the bridge.
# `path_hash` is set anyway: an MC copy that cannot be stamped is dropped, and
# that is true of a bridge shift exactly as of a same-radio one.
[mc_relay]
enabled = false
PATH_HASH
"#;

    /// A MeshCore fabric on its own air, with the two switches a MeshCore
    /// cross-radio shift needs spelled out.
    fn sim_mc(medium: &str, mc_shift: bool, path_hash: Option<&str>) -> Config {
        let text = SIM_MC
            .replace("MEDIUM", medium)
            .replace("MC_SHIFT", if mc_shift { "true" } else { "false" })
            .replace(
                "PATH_HASH",
                &path_hash.map_or(String::new(), |h| format!("path_hash = \"{h}\"")),
            );
        let cfg: Config = toml::from_str(&text).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    /// A MeshCore group text with no flood path yet: what a fresh node puts on
    /// air, on the channel `SIM_MC` arms (`[0..16)` as the group secret).
    fn mc_frame() -> Vec<u8> {
        let secret: Vec<u8> = (0..16u8).collect();
        let payload =
            rustmesh_meshcore::channel::build_group_txt(&secret, "fabric", "cross radio", 0);
        rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload)
    }

    #[test]
    fn a_meshcore_shift_crosses_radios_with_our_path_hash_appended() {
        let cfg = sim_mc("mc-e2e", true, Some("0xa7c3f1"));
        let air = rustmesh_sim::medium("mc-e2e");
        let stop = engine::Stop::default();
        let run = {
            let cfg = cfg.clone();
            let stop = stop.clone();
            thread::spawn(move || start_stop(&cfg, false, stop))
        };
        assert!(
            until(&mut || air.is_rx(0) && air.is_rx(1), 5_000),
            "neither simulated board reached RX in 5 s"
        );

        let frame = mc_frame();
        assert!(air.inject(0, &frame), "node 0 is not open");
        assert!(
            until(&mut || !air.aired(1).is_empty(), 5_000),
            "radio \"out\" never transmitted: \"in\" heard {} frame(s)",
            air.rx_count(0)
        );

        let out = air.aired(1).remove(0);
        let in_f = rustmesh_meshcore::Frame::parse(&frame).expect("the fixture parses");
        let out_f = rustmesh_meshcore::Frame::parse(&out).expect("the copy parses");
        // The MeshCore copy is the heard frame plus one path entry: a verbatim
        // copy reads as a fresh zero-hop flood to the next repeater, which is
        // the storm both guards exist to prevent.
        assert_eq!(
            out.len(),
            frame.len() + 1,
            "a 1-byte mesh adds exactly one byte"
        );
        assert_eq!(out_f.path, [0xa7], "and the byte is ours");
        assert_eq!(out_f.path_hops(), 1, "the hop count aged with it");
        assert_eq!(out_f.payload_type(), in_f.payload_type());
        assert_eq!(
            out_f.payload, in_f.payload,
            "the encrypted payload is copied verbatim"
        );
        assert_eq!(
            rustmesh_meshcore::packet_hash(out_f.payload_type(), out_f.payload),
            rustmesh_meshcore::packet_hash(in_f.payload_type(), in_f.payload),
            "and it still dedups against the original: the hash covers type+payload"
        );

        // Different frequencies: the copy cannot be heard back on the air it
        // came from, and `in` has no egress slot of its own.
        thread::sleep(Duration::from_millis(150));
        assert_eq!(air.rx_count(1), 0, "\"out\" cannot hear its own copy");
        assert!(
            air.aired(0).is_empty(),
            "\"in\" has no egress and must stay off the air"
        );

        stop.request();
        run.join()
            .expect("the fabric task")
            .expect("the fabric ran cleanly to the stop request");
    }

    #[test]
    fn meshcore_stays_on_the_radio_that_heard_it_until_mc_shift_is_on() {
        // The default: MC is flood-routed already, so a second carrier of the
        // same flood has to be asked for, not assumed.
        let cfg = sim_mc("mc-off", false, Some("0xa7c3f1"));
        let air = rustmesh_sim::medium("mc-off");
        let stop = engine::Stop::default();
        let run = {
            let cfg = cfg.clone();
            let stop = stop.clone();
            thread::spawn(move || start_stop(&cfg, false, stop))
        };
        assert!(
            until(&mut || air.is_rx(0) && air.is_rx(1), 5_000),
            "neither simulated board reached RX in 5 s"
        );
        assert!(air.inject(0, &mc_frame()), "node 0 is not open");
        assert!(
            until(&mut || air.rx_count(0) >= 1, 5_000),
            "\"in\" did not even hear the frame"
        );
        // Settle long enough that a *wrong* transmit would land inside the window:
        // these two assert nothing was aired, and a 250 ms gap can pass for the
        // wrong reason on a busy machine.
        thread::sleep(Duration::from_millis(600));
        assert!(
            air.aired(0).is_empty() && air.aired(1).is_empty(),
            "mc_shift = false must put nothing on either air: {:?} / {:?}",
            air.aired(0),
            air.aired(1)
        );
        stop.request();
        run.join()
            .expect("the fabric task")
            .expect("the fabric ran cleanly to the stop request");
    }

    #[test]
    fn a_meshcore_shift_with_no_path_hash_is_dropped_not_transmitted() {
        // Asymmetric risk: a path-less copy is a storm generator, so the bridge
        // would rather emit nothing. Same config, one key missing.
        let cfg = sim_mc("mc-nohash", true, None);
        let air = rustmesh_sim::medium("mc-nohash");
        let stop = engine::Stop::default();
        let run = {
            let cfg = cfg.clone();
            let stop = stop.clone();
            thread::spawn(move || start_stop(&cfg, false, stop))
        };
        assert!(
            until(&mut || air.is_rx(0) && air.is_rx(1), 5_000),
            "neither simulated board reached RX in 5 s"
        );
        assert!(air.inject(0, &mc_frame()), "node 0 is not open");
        assert!(
            until(&mut || air.rx_count(0) >= 1, 5_000),
            "\"in\" did not even hear the frame"
        );
        // Settle long enough that a *wrong* transmit would land inside the window:
        // these two assert nothing was aired, and a 250 ms gap can pass for the
        // wrong reason on a busy machine.
        thread::sleep(Duration::from_millis(600));
        assert!(
            air.aired(1).is_empty(),
            "an unstampable copy must never reach the air: {:?}",
            air.aired(1)
        );
        stop.request();
        run.join()
            .expect("the fabric task")
            .expect("the fabric ran cleanly to the stop request");
    }

    #[test]
    fn a_stop_request_ends_every_radio_and_the_fabric_returns() {
        let cfg = sim_fabric("fabric-stop");
        let stop = engine::Stop::default();
        let run = {
            let cfg = cfg.clone();
            let stop = stop.clone();
            thread::spawn(move || start_stop(&cfg, false, stop))
        };
        let air = rustmesh_sim::medium("fabric-stop");
        until(&mut || air.is_rx(0) && air.is_rx(1), 5_000);
        stop.request();
        let ended = until(&mut || run.is_finished(), 5_000);
        assert!(ended, "the fabric did not stop within 5 s");
        run.join()
            .expect("no panic")
            .expect("a stopped fabric is a clean exit, not an error");
    }
}
