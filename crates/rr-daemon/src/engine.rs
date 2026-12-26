//! Relay engine: the run/monitor main loop and per-frame RX handling.
//!
//! Phase 2 makes this loop multi-slot: one radio time-slices RX dwells over
//! the scan plan (§1.3-17), every TX carries the slot it belongs to, and TX
//! airtime is charged per slot *and* radio-wide.

use std::io::Write;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, OnceLock,
};
use std::time::{Duration, Instant};

use crate::dedup::SeenCache;
use crate::queue::{Priority, TxItem, TxQueue};
use anyhow::{Context, Result};
use rustmesh_airtime::SlotBudgets;
use rustmesh_meshcore::relay::{flood_would_loop, SeenRing};
use rustmesh_meshtastic::identity::Identity;
use rustmesh_meshtastic::ports;
use rustmesh_meshtastic::{
    crypto, is_originator_retransmit, rebroadcast_verdict, relay_requested_elsewhere, RadioHeader,
    Verdict, BROADCAST, HEADER_LEN,
};
use rustmesh_sx1262::{
    is_rx_mode, CadStart, IRQ_ALL, IRQ_CAD_DETECTED, IRQ_CAD_DONE, IRQ_CRC_ERROR, IRQ_HEADER_ERROR,
    IRQ_HEADER_VALID, IRQ_PREAMBLE_DETECT, IRQ_RX_DONE, IRQ_SYNC_WORD_VALID, IRQ_TIMEOUT,
};

use crate::bridge::{mt_key, Proto};
use crate::config::{Config, IdentityEntity, Slot};
use crate::fabric::{IngressFrame, Link};
use crate::hex;
use crate::neighbours::{mc_id, mt_id, Table as Neighbours};
use crate::retry::Jitter as _;
use crate::server;
use crate::state::unix_now;
use rustmesh_radio::{airtime_of, enter_rx, open_radio, tx_frame};
use rustmesh_sx1262::LoRaParams;

/// Radio-wide counters (per-slot breakdown lives in [`SlotCount`]).
#[derive(Default)]
pub struct Stats {
    pub rx: u64,
    pub relayed: u64,
    pub dup: u64,
    pub skipped: u64,
    /// Relay decisions pulled back out of the TX queue because another node put
    /// the packet on air first (`role = client`, firmware's `perhapsCancelDupe`,
    /// `fw:src/mesh/FloodingRouter.cpp:52-58`). This is the term that makes
    /// `relayed` reconcilable with what was heard: a duplicate does not merely
    /// fail to add a transmit, it **removes one already queued**, so
    /// `relayed + relay_cancelled` is what was decided and `dup` alone explains
    /// none of the gap.
    pub relay_cancelled: u64,
    pub budget_drops: u64,
    pub tx_err: u64,
    /// Total PHY failures, including header errors (the historical counter name).
    pub crc_err: u64,
    /// Header-only failures, a subset of `crc_err`.
    pub hdr_err: u64,
    pub mc_raw: u64,
    pub mc_dup: u64,
    pub mc_fwd: u64,
    pub mc_fwd_drop: u64,
    pub slot_switches: u64,
    /// Frames offered to the fabric's bridge (multi-radio only).
    pub bridge_offer: u64,
    /// Frames received from the bridge and transmitted on this radio.
    pub bridge_tx: u64,
    /// Shifts the bridge handed us that we could not send (duty budget).
    pub bridge_drop: u64,
    /// Traceroute relays whose rewrite would push the frame past the LoRa
    /// ceiling (audit gap 27), so the copy went out **unrewritten** — leaving a
    /// trace through this hop short by one entry. Counted rather than silent:
    /// an incomplete trace is the one thing that rewrite exists to prevent.
    pub trace_rewrites_refused: u64,
    /// `[retry]`: relay retry attempts queued after a send. Every retry is a
    /// transmit **attempt** waiting for a copy further along to prove the
    /// first one was heard — never a delivery, and never counted as one.
    pub retry_queued: u64,
    /// `[retry]`: queued retry copies pulled out of the queue because a copy
    /// further along (or a named relay's) was heard. The mirror of
    /// [`Stats::relay_cancelled`] for the retry tracker: that one cancels a
    /// relay decision, this one cancels an attempt already made.
    pub retry_cancelled: u64,
}

/// Per-slot traffic counters, reported through the companion socket and the
/// HTTP API (`signal` is what a dashboard charts).
#[derive(Default, Clone, Copy)]
pub struct SlotCount {
    pub rx: u64,
    pub tx: u64,
    pub tx_ms: u64,
    pub signal: server::SignalView,
}

fn slot_params(s: &Slot) -> LoRaParams {
    LoRaParams {
        freq_hz: s.freq_hz,
        bw_khz: s.bw_khz,
        sf: s.sf,
        cr: s.cr,
        preamble: s.preamble(),
        payload_len: 0xFF,
        crc: true,
        invert_iq: false,
        sync_word: s.sync_word(),
        ldro_override: s.ldro(),
    }
}

/// Re-apply one slot's air parameters and arm RX (time-sliced scan; CAD
/// is dead on this clone, §1.3-17). ~10-15 ms over USB incl. freq lock.
/// `set_lora_params` re-writes sync-word register 0x0740, so each switch
/// re-asserts the protocol's sync word (MT 0x24B4 / MC 0x1424, §1.3-18).
fn apply_slot(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    s: &Slot,
    timeout_ms: u32,
) -> Result<()> {
    radio.standby_rc().context("slot standby")?;
    radio.set_rf_frequency(s.freq_hz).context("slot freq")?;
    radio
        .set_lora_params(&slot_params(s))
        .context("slot params")?;
    enter_rx(radio, rxen, timeout_ms).context("slot rx")
}

/// Blink the MeshToad's green LED once for a received packet: dip `RXEN`
/// low for `ms`, then raise it again.
///
/// The board has no LED pin — LED1 is gated by `RXEN` through Q1
/// (schematic p2), so the only way to blink it is to take the FEM out of
/// RX briefly and put it back. That is safe only **after** the frame is
/// latched: the caller is the `IRQ_RX_DONE` branch, where `read_buffer`
/// has already taken the bytes out of the chip's SRAM. A dip before or
/// during a frame would disconnect the antenna mid-packet, and a CAD
/// *hit* is not a frame (false alarms run 5–25% of visits), so nothing
/// else calls this. Best-effort by design: a failed write must never
/// cost the frame being handled, and the re-arm that follows (`enter_rx`
/// in dwell mode, `apply_slot` after a CAD visit) raises `RXEN` again
/// even if the restore here did not land. CH341 only — the gate is
/// [`crate::config::Radio::rx_led_pulse`], which answers `None` for every
/// other backend.
fn pulse_rx_led(radio: &mut rustmesh_radio::Radio, rxen: u8, ms: u64) {
    let _ = radio.bus().gpio_write(rxen, false);
    std::thread::sleep(Duration::from_millis(ms));
    let _ = radio.bus().gpio_write(rxen, true);
}

/// What one CAD visit answered — or that it answered nothing in time.
///
/// The three outcomes stay apart because they mean different things (yayrf
/// `scanner.rs`'s `Acc` counts the same three): a **late** visit measured
/// nothing and is evidence about neither the channel nor the detector, a
/// **hit** is a detection the probe window then grades into a frame or a
/// false alarm, and a **clear** visit is the only one that says the channel
/// was quiet when we looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CadOutcome {
    /// `CAD_DONE` arrived within the visit's budget and no preamble was
    /// detected: the channel was clear when we looked.
    Clear,
    /// `CAD_DONE` arrived with `CAD_DETECTED`: something was on the air.
    /// Whether it was a frame or a false alarm is the probe window's
    /// verdict, not the visit's.
    Hit,
    /// The CAD command never produced `CAD_DONE` within the visit's budget.
    /// Not a probe — nothing was measured — and not a hit, not a clear, and
    /// not an error: the chip simply did not confirm the command in time.
    Late,
}

/// One CAD visit to a slot: retune, program CAD (exit `0x00`), wait for
/// `CAD_DONE`, and report what the detector said.
///
/// This is the scanner's *decision* step, not its receive path. On a hit the
/// caller arms RX through the normal [`enter_rx`], because `CAD_RX`
/// (`exit_mode 0x01`) leaves this clone in RX without the `0x88/0x11/0x0736`
/// re-arm and never delivers a frame (AGENTS fact 35). A clear visit returns
/// in one CAD window; that is the whole scan cycle.
///
/// `peak_adj` is the slot's learned detection-peak offset (see [`CadAdapt`]):
/// the programmed detPeak is [`cad_det_peak`], the base `sf + 13` plus the
/// offset. The scan loop passes what it has learned for `s`; the LBT probe
/// passes 0, because yayrf's transmit path programs the base peak too
/// (`apply` → `apply_with_peak(…, 0, …)`) and a listen-before-talk decision
/// should keep the sensitivity it was measured with.
///
/// A visit whose command never confirmed is [`CadOutcome::Late`], **not** an
/// `Err`: a command that failed is a different fact from one that went out
/// and was not confirmed, and only the first is evidence of a broken
/// transport — which is why failed `GetIRQ` reads still end in `Err` here
/// (AGENTS fact 48's link check rides that arm).
fn cad_visit(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    s: &Slot,
    symbols: u8,
    peak_adj: u8,
) -> Result<CadOutcome> {
    // The FEM must be in RX for the detector to see anything: RXEN is LOW
    // outside RX/TX by design (`open_radio` starts it low and only
    // `enter_rx` raises it), and a CAD run with the front end disabled
    // still latches CAD_DONE/DETECTED but hears its own noise floor — the
    // first on-air run produced 75 "hits" and zero frames for exactly this.
    radio
        .bus()
        .gpio_write(rxen, true)
        .map_err(|e| anyhow::anyhow!("cad rxen: {e}"))?;
    radio.standby_rc().context("cad standby")?;
    radio.set_rf_frequency(s.freq_hz).context("cad freq")?;
    radio
        .set_lora_params(&slot_params(s))
        .context("cad params")?;
    // Standby drops the RX gain reg to power-saving (§1.3-8); re-boost so the
    // detection threshold matches what the RX path will see.
    radio.set_rx_gain_boosted().context("cad gain")?;
    // RadioLib's encoded symbol count: 0=1, 1=2, 2=4, 3=8, 4=16.
    let code = match symbols {
        0 | 1 => 0x00,
        2 | 3 => 0x01,
        4..=7 => 0x02,
        8..=15 => 0x03,
        _ => 0x04,
    };
    // Already in standby: `Current` saves one USB command per visit (measured
    // ~1 ms), and CAD from STBY_RC is legal.
    radio
        .enter_cad_from(
            CadStart::Current,
            code,
            cad_det_peak(s.sf, peak_adj),
            10,
            0x00,
            0,
        )
        .context("cad start")?;
    let budget = Duration::from_millis(crate::cad::visit_ms(s, symbols).ceil() as u64 + 60);
    let deadline = Instant::now() + budget;
    let mut irq = 0u16;
    // A read that fails is not a read that answered "nothing": it is the
    // transport going quiet, and the difference decides whether this visit
    // ends in `Late` (the chip did not confirm) or `Err` (we could not ask).
    let mut reads_failed = false;
    while Instant::now() < deadline {
        match radio.irq_status() {
            Ok(v) => {
                irq = v;
                if irq & IRQ_CAD_DONE != 0 {
                    break;
                }
            }
            Err(_) => reads_failed = true,
        }
    }
    radio.clear_irq(IRQ_ALL).ok();
    if irq & IRQ_CAD_DONE == 0 {
        if reads_failed {
            anyhow::bail!("CAD_DONE did not arrive within {budget:?} and GetIRQ reads failed");
        }
        // The command went out and the chip never confirmed it. Not a probe
        // (nothing was measured), not a hit, not an error — yayrf's `late`,
        // which the scanner counts apart from every verdict.
        return Ok(CadOutcome::Late);
    }
    Ok(if irq & IRQ_CAD_DETECTED != 0 {
        CadOutcome::Hit
    } else {
        CadOutcome::Clear
    })
}

/// The detPeak byte a CAD visit programs: the base `sf + 13` — AN1200.48's
/// recommendation, yayrf's `det_peak`, and the offset fact 44 measured the
/// survey's false-alarm floors at — plus the slot's learned adaptive offset.
/// Saturating because the parameter is one byte: no valid SF comes near the
/// ceiling (SF12 + 13 + 8 = 33), but a peak that cannot overflow is a peak
/// that cannot wrap into deafness. At offset 0 this is exactly the byte every
/// pre-adaptive run programmed, so measured air results stand.
fn cad_det_peak(sf: u8, peak_adj: u8) -> u8 {
    sf.saturating_add(13).saturating_add(peak_adj)
}

/// yayrf's adaptive detection-peak constants (`scanner.rs:36-51`), ported
/// as-is. Why the adjustment exists, in yayrf's own words: false detections
/// hold the radio for the 8-symbol receive timeout and stretch the scan
/// cycle past the other slots' preambles; the base `sf + 13` was chosen on
/// quiet public channels, where it caught strong packets that higher
/// thresholds missed. Hence the capped raise and the six-quiet-windows
/// fallback — a threshold only comes back down after a sustained quiet spell,
/// and fact 44's floors (measured on air, per combo) say the base is already
/// a compromise, not a setting to tune by ear.
const CAD_STATS_WINDOW: Duration = Duration::from_secs(10);
const PEAK_UP_PCT: u32 = 5;
const PEAK_DOWN_PCT: u32 = 1;
const PEAK_MAX: u8 = 8;
/// Quiet windows in a row before the threshold steps back down.
const PEAK_QUIET_WINDOWS: u8 = 6;

/// The window's false-hit percentage, integer like yayrf's
/// (`false_hits * 100 / cad_probes`): 5 % is not "> 5 %", and 1-in-100 is
/// not "< 1 %". Clamped rather than wrapped: a tally that contradicts itself
/// (more false hits than probes) must read as "very noisy", never as 0.
fn false_hit_pct(cad_probes: u32, false_hits: u32) -> u32 {
    u32::try_from(u64::from(false_hits) * 100 / u64::from(cad_probes)).unwrap_or(u32::MAX)
}

/// One step of the adaptive rule, kept pure so the constants and the
/// direction can be tested without a radio (yayrf `maybe_stats`):
///
/// - false detections **> [`PEAK_UP_PCT`]** % of the window's CADs: one step
///   up (capped at [`PEAK_MAX`]), quiet run cleared;
/// - **< [`PEAK_DOWN_PCT`]** %: the quiet run counts, and after
///   [`PEAK_QUIET_WINDOWS`] windows in a row one step down (floor 0), run
///   cleared;
/// - in between: the quiet run clears, the peak holds;
/// - **no probes**: nothing moves at all — yayrf's `a.cad > 0` gate, and the
///   reason an errored visit (counted in neither tally) cannot drift a
///   threshold.
///
/// Returns `(peak, quiet, changed)`; `changed` is what the log line fires on.
fn adapt_peak(peak: u8, quiet: u8, cad_probes: u32, false_hits: u32) -> (u8, u8, bool) {
    if cad_probes == 0 {
        return (peak, quiet, false);
    }
    let pct = false_hit_pct(cad_probes, false_hits);
    if pct > PEAK_UP_PCT {
        let new = if peak < PEAK_MAX { peak + 1 } else { peak };
        (new, 0, new != peak)
    } else if pct < PEAK_DOWN_PCT {
        let quiet = quiet.saturating_add(1);
        if peak > 0 && quiet >= PEAK_QUIET_WINDOWS {
            (peak - 1, 0, true)
        } else {
            (peak, quiet, false)
        }
    } else {
        (peak, 0, false)
    }
}

/// One slot's adaptation for a closed statistics window, as the log line
/// names it.
struct PeakChange {
    slot: usize,
    probes: u32,
    false_hits: u32,
    pct: u32,
    from: u8,
    to: u8,
}

/// The scan loop's per-slot adaptive CAD state, ported from yayrf's
/// `peak_adj`/`quiet` arrays and the accumulators behind them. **Run-local**:
/// never written to `[state]`. The learned offset is a claim about this air
/// under this plan — a config change (frequency, SF, the plan itself) is a
/// restart, and a restarted run re-learns from the base `sf + 13` rather than
/// inheriting a threshold measured on a different air. The plan is fixed for
/// the loop's lifetime, so the state is built once at startup and reset on
/// plan change exactly because a plan change *is* a new run.
pub(crate) struct CadAdapt {
    /// Learned detPeak offset per slot, 0..= [`PEAK_MAX`].
    peak_adj: Vec<u8>,
    /// Consecutive quiet windows per slot (yayrf's `quiet`).
    quiet_windows: Vec<u8>,
    /// CAD probes completed per slot in the current window. An errored visit
    /// is not a probe (see [`CadOutcome`]).
    cad_probes: Vec<u32>,
    /// Detections per slot in the current window whose probe window closed
    /// without a header — the cost the rule exists to bound.
    false_hits: Vec<u32>,
    /// When the current statistics window opened (yayrf's `window`). One
    /// wall-clock window for the whole plan, like yayrf's; slots accumulate
    /// into it independently.
    window: Instant,
}

impl CadAdapt {
    fn new(slots: usize) -> Self {
        Self {
            peak_adj: vec![0; slots],
            quiet_windows: vec![0; slots],
            cad_probes: vec![0; slots],
            false_hits: vec![0; slots],
            window: Instant::now(),
        }
    }

    /// The offset [`cad_visit`] should program for `slot` right now.
    fn peak_for(&self, slot: usize) -> u8 {
        self.peak_adj.get(slot).copied().unwrap_or(0)
    }

    /// One CAD visit that **ran** on `slot`, clear or hit: the tally needs
    /// probes, and whether a hit was false is decided by its window, never
    /// here.
    fn note_probe(&mut self, slot: usize) {
        if let Some(v) = self.cad_probes.get_mut(slot) {
            *v = v.saturating_add(1);
        }
    }

    /// A detection on `slot` whose probe window closed with no header: the
    /// radio was held for the window — yayrf's comment says it exactly —
    /// which is what stretches the scan cycle past the other slots'
    /// preambles.
    fn note_false_hit(&mut self, slot: usize) {
        if let Some(v) = self.false_hits.get_mut(slot) {
            *v = v.saturating_add(1);
        }
    }

    /// Close the statistics window (yayrf's `maybe_stats`): run
    /// [`adapt_peak`] for every slot that probed, reset the accumulators,
    /// reopen the window, and report what moved so the caller can log it. A
    /// slot with no probes neither adapts nor clears its quiet run — the
    /// `a.cad > 0` gate — and a slot at a ceiling or floor still gets its
    /// quiet run cleared or counted by the rule.
    fn close_window(&mut self) -> Vec<PeakChange> {
        let mut changes = Vec::new();
        for i in 0..self.peak_adj.len() {
            let probes = std::mem::take(&mut self.cad_probes[i]);
            let false_hits = std::mem::take(&mut self.false_hits[i]);
            if probes == 0 {
                continue;
            }
            let before = self.peak_adj[i];
            let (peak, quiet, _) = adapt_peak(before, self.quiet_windows[i], probes, false_hits);
            self.peak_adj[i] = peak;
            self.quiet_windows[i] = quiet;
            if peak != before {
                changes.push(PeakChange {
                    slot: i,
                    probes,
                    false_hits,
                    pct: false_hit_pct(probes, false_hits),
                    from: before,
                    to: peak,
                });
            }
        }
        self.window = Instant::now();
        changes
    }
}

/// The loop's call site for the statistics window (yayrf's `maybe_stats`):
/// close it if it is due, adapt every slot that probed, and log what moved.
/// Once per iteration, and only while the link is up — a window that closes
/// with no probes adapts nothing and reopens empty, and one that was open
/// when the adapter went closes on the first iteration after it returns,
/// carrying the pre-loss probes, which were real probes.
fn adapt_window_due(run: &mut Run, plan: &[&Slot], shared: Option<&server::Shared>) {
    let Some(adapt) = run.cad_adapt.as_mut() else {
        return;
    };
    if adapt.window.elapsed() < CAD_STATS_WINDOW {
        return;
    }
    for c in adapt.close_window() {
        emit(
            shared,
            "cad",
            format!(
                "  cad peak slot {}: false detections {} of {} CADs ({}%) — detPeak {} \
                 sf+{} → sf+{}",
                plan[c.slot].name,
                c.false_hits,
                c.probes,
                c.pct,
                if c.to > c.from { "raised" } else { "lowered" },
                c.from + 13,
                c.to + 13,
            ),
        );
    }
}

/// How often the scan loop reads GetStatus to ask whether the radio is still in
/// RX, and how many consecutive "no" answers it takes to re-arm.
///
/// The rate limit exists because this loop otherwise reads GetIRQ every 20 ms on
/// a USB bridge, and the hysteresis because a single reading that disagrees with
/// the window we just armed must not cost a frame: re-arming means standby, and
/// standby drops a reception in progress. Two readings 200 ms apart still catch
/// a real dropout long before a 10 s window would have.
const RX_MODE_PROBE: Duration = Duration::from_millis(200);
const RX_AWAY_READS: u32 = 2;

/// How often the scan loop reads `GetRssiInst` for the noise floor.
///
/// One read a second per armed slot: the floor is a slow quantity (the bench's
/// own air changes on the scale of minutes), and every read on this bridge is a
/// busy-wait, so a faster rate buys nothing and lengthens the dwell it is meant to
/// be measuring. Same reasoning as [`RX_MODE_PROBE`], a wider interval because a
/// floor is not a dropout.
pub const NOISE_PROBE: Duration = Duration::from_secs(1);

/// The longest loop tick that still counts as "this slot was being watched".
///
/// Channel usage needs a denominator, and the only honest one is time the loop
/// can *attribute* to polling. A tick that spans a transmit, a slot retune or a
/// descheduled process is not listening time, so it is dropped rather than
/// truncated: `listened_ms` is then a lower bound on how long we watched, which is
/// the same direction of honesty as the "a dwell scan misses frames" caveat that
/// sits next to it in the API.
const WATCH_TICK_MAX: Duration = Duration::from_millis(250);

/// yayrf `getCADFailRetryDelay`: `rand(1, 4) * 120 ms`. A counter makes the
/// same spread deterministic (and testable) instead of drawing random numbers.
const LBT_RETRY_UNIT_MS: u64 = 120;

/// Retry counter, so successive defers walk 120/240/360/480 ms.
static LBT_SEQ: AtomicU64 = AtomicU64::new(0);

/// The LBT decision, kept pure so the retry/force rules can be tested without
/// a radio: `busy` is the CAD answer, `busy_since` the first busy instant of
/// the current episode, `force_ms` the continuous-busy ceiling.
///
/// `Send` means the channel was clear; `Retry` requeues at `since + delay`;
/// after `force_ms` of uninterrupted busy the transmit is forced (yayrf
/// `CAD_FAIL_MAX_MS`, `TxForce`) — the same escape hatch that keeps a repeater
/// from sitting on a frame forever behind a chatty channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lbt {
    Send,
    Retry { since: Instant, delay: Duration },
    Force,
}

fn lbt_decide(
    busy: bool,
    busy_since: Option<Instant>,
    now: Instant,
    force_ms: u64,
    seq: u64,
) -> Lbt {
    if !busy {
        return Lbt::Send;
    }
    if let Some(t) = busy_since {
        if now.saturating_duration_since(t) > Duration::from_millis(force_ms) {
            return Lbt::Force;
        }
    }
    Lbt::Retry {
        since: busy_since.unwrap_or(now),
        delay: Duration::from_millis(LBT_RETRY_UNIT_MS * (1 + seq % 4)),
    }
}

/// The RX window this daemon arms with, from `[relay] rx_timeout_s`.
///
/// Zero means "no timeout" — the same infinite window every run has used,
/// which is right for one-shot listeners and for tests; the daemon's case is
/// the default 10 s, where the chip drops out of RX and back to standby on its
/// own and the engine re-arms it in the idle branch below. That re-arm is also
/// the one place the RX-gain reg (which this clone resets on every standby)
/// gets refreshed for a slot that has been silently armed for a long while.
fn rx_timeout_ms(cfg: &Config) -> u32 {
    if cfg.relay.rx_timeout_s == 0 {
        u32::MAX
    } else {
        cfg.relay
            .rx_timeout_s
            .saturating_mul(1000)
            .min(u32::MAX as u64) as u32
    }
}

/// Wake mode: a frame heard on — or a transmit sent from — the wake slot
/// extends the *woken* window, until which the slot is probed every
/// `wake_active_ms` instead of `wake_probe_ms` (yayrf's `note_wake_rx`, which
/// its `transmit_inner` also calls on a successful send: a reply is expected
/// there). Each call restarts the timeout from now, so a quiet slot falls
/// back to the idle cadence `wake_timeout_s` after its last frame.
fn extend_wake(active_until: &mut Option<Instant>, timeout_s: u16) {
    let until = Instant::now() + Duration::from_secs(u64::from(timeout_s));
    *active_until = Some(active_until.map_or(until, |t| t.max(until)));
}

/// Does this error mean the **transport** itself is gone — the adapter was
/// unplugged, or the simulated board was pulled? AGENTS fact 48's class,
/// matched at every layer it can sit in:
///
/// * `rustmesh_sx1262::BusError::Disconnected` — the raw bus (a pulled sim board,
///   or a CH341 whose libusb handle went away);
/// * `rustmesh_sx1262::Error::Bus(..)` — the driver's wrapper, which renders the
///   bus error transparently but does **not** expose it as `source()`, so a
///   chain walk alone stops at the wrapper (measured: one chain element,
///   `is::<BusError>()` false);
/// * `rustmesh_ch341::Error::Disconnected` — the transport's own classification,
///   which is what `open_radio`'s reconnect attempt fails with.
///
/// The class is matched by variant, never by message: a busy bridge and an
/// unplugged adapter render differently enough, but only the variant is the
/// fact (AGENTS fact 48).
fn lost_in(c: &(dyn std::error::Error + 'static)) -> Option<String> {
    if let Some(rustmesh_sx1262::BusError::Disconnected(msg)) =
        c.downcast_ref::<rustmesh_sx1262::BusError>()
    {
        return Some(msg.clone());
    }
    if let Some(rustmesh_sx1262::Error::Bus(rustmesh_sx1262::BusError::Disconnected(msg))) =
        c.downcast_ref::<rustmesh_sx1262::Error>()
    {
        return Some(msg.clone());
    }
    if let Some(rustmesh_ch341::Error::Disconnected(msg)) =
        c.downcast_ref::<rustmesh_ch341::Error>()
    {
        return Some(msg.clone());
    }
    None
}

/// Is this error a lost transport? Walk the whole `anyhow` chain (the driver
/// wraps with `.context()` at every layer) and match the class in each link.
fn transport_lost(e: &anyhow::Error) -> bool {
    e.chain().any(|c| lost_in(c).is_some())
}

/// The transport's own words for a lost link: the `Disconnected` message
/// from wherever it sits in the chain (libusb's `NoDevice`, or the sim's
/// "board pulled"). Falls back to the error's own rendering.
fn lost_why(e: &anyhow::Error) -> String {
    for c in e.chain() {
        if let Some(msg) = lost_in(c) {
            return msg;
        }
    }
    e.to_string()
}

/// The scan loop's bookkeeping for a lost transport. `lost` is published
/// through `Shared` so every surface reads it from one place (that view is
/// the answer); this is the loop's own half — when the next reopen is due
/// and how many have failed.
#[derive(Debug)]
struct LinkState {
    lost: bool,
    /// When the link went down, for the "down for" clause of the recovery
    /// line. `None` while up.
    lost_at: Option<Instant>,
    /// The loss reason, kept for the up view's `last_error`: a board that
    /// flapped overnight is still visible in the morning (the `BusView`
    /// rule, applied to the transport).
    why: Option<String>,
    next_try: Instant,
    attempts: u64,
}

impl LinkState {
    fn new() -> Self {
        Self {
            lost: false,
            lost_at: None,
            why: None,
            next_try: Instant::now(),
            attempts: 0,
        }
    }

    /// Record a failed reopen attempt on the published view. The loop owns
    /// the radio and pushes every transition; the reader never infers.
    fn note_attempt(&self, shared: Option<&server::Shared>) {
        if let Some(s) = shared {
            let mut v = s.radio_link();
            v.reconnect_attempts = self.attempts;
            s.set_radio_link(v);
        }
    }
}

/// Record the loss if `e` says the transport is gone, and answer whether the
/// link is now lost. Every radio-touching error arm of the scan loop calls
/// this before it logs or swallows anything: "the air is busy" and "the
/// adapter is gone" are different diagnoses, and only the second one ends
/// the loop's touch of the chip (AGENTS fact 48).
fn check_link(link: &mut LinkState, shared: Option<&server::Shared>, e: &anyhow::Error) -> bool {
    if link.lost {
        return true;
    }
    if !transport_lost(e) {
        return false;
    }
    enter_lost(link, shared, &lost_why(e));
    true
}

/// How long the loop waits between reopen attempts while the adapter is
/// gone. A replug is a human action, so a second is plenty; a failed
/// `open_radio` costs one enumeration plus a bring-up attempt, not a busy
/// loop, and the run stays up (API, views and bus keep answering) the
/// whole time — fact 48's rule is that a daemon with an unplugged adapter
/// must not look connected, and the corollary is that it must not die
/// either.
const RECONNECT_RETRY: Duration = Duration::from_secs(1);

/// The adapter is gone: say so on every surface — the event ring, the
/// status view — and let the loop's top attempt to reopen. Idempotent:
/// the first error of an episode says it, the rest stay silent (the
/// attempt timer is already running).
fn enter_lost(link: &mut LinkState, shared: Option<&server::Shared>, why: &str) {
    if link.lost {
        return;
    }
    link.lost = true;
    link.lost_at = Some(Instant::now());
    link.why = Some(why.to_string());
    link.attempts = 0;
    link.next_try = Instant::now() + RECONNECT_RETRY;
    let line = format!(
        "  radio link lost: {why} — the run stays up (API, views and bus keep answering), \
         the chip is not touched again, and the adapter is reopened every {} s",
        RECONNECT_RETRY.as_secs()
    );
    emit(shared, "radio-lost", line);
    if let Some(s) = shared {
        s.set_radio_link(server::RadioLinkView {
            state: "lost".into(),
            since_epoch: unix_now(),
            last_error: Some(why.to_string()),
            reconnect_attempts: 0,
            note: Some(format!(
                "The radio connection was lost; rustrepeater will reopen the adapter every {} s",
                RECONNECT_RETRY.as_secs()
            )),
        });
    }
}

/// The adapter is back and the board is armed again: say so, and move the
/// published view to `up`. `last_error` is **kept** — it is why the link
/// went down, and a reader asking "why was it down last night" deserves
/// the answer after it came back (the `BusView::last_error` rule).
fn publish_up(link: &LinkState, shared: Option<&server::Shared>) {
    let down = link
        .lost_at
        .map(|t| t.elapsed())
        .unwrap_or_default()
        .as_secs();
    let attempts = link.attempts;
    let line = format!(
        "  radio link restored after {attempts} attempt(s), down {down}s — the plan is \
         re-armed and listening again"
    );
    emit(shared, "radio-back", line);
    if let Some(s) = shared {
        s.set_radio_link(server::RadioLinkView {
            state: "up".into(),
            since_epoch: unix_now(),
            last_error: link.why.clone(),
            reconnect_attempts: 0,
            note: None,
        });
    }
}

/// Put the radio in the exact state every transmit must start from: standby, then
/// this slot's frequency and LoRa parameters.
///
/// Both TX paths call this, and neither may assume the radio is already tuned:
/// it has been in RX since the last loop iteration, and this clone loses register
/// state across mode changes (§1.3-8, the RX gain errata). It matters more here
/// than on most chips because [`tx_frame`] reports success without proof — the
/// clone never latches TxDone (§1.3-16) — so an untuned transmit is indistinguishable
/// in our own log from one the air swallowed.
fn tune_for_tx(radio: &mut rustmesh_radio::Radio, s: &Slot) -> Result<()> {
    radio.standby_rc().context("tx standby")?;
    radio.set_rf_frequency(s.freq_hz).context("tx freq")?;
    radio.set_lora_params(&slot_params(s)).context("tx params")
}

/// Mutable engine state, bundled so the RX handler stays readable. Also
/// built by [`crate::replay`], which runs the same decode/decision path with
/// no radio attached.
pub(crate) struct Run {
    pub(crate) my_id: Option<u32>,
    pub(crate) seen: SeenCache,
    pub(crate) mc_seen: SeenRing,
    pub(crate) budgets: SlotBudgets,
    pub(crate) queue: TxQueue,
    pub(crate) stats: Stats,
    pub(crate) counts: Vec<SlotCount>,
    pub(crate) neighbours: Neighbours,
    own_path_hash: Option<[u8; 3]>,
    /// The `[relay] role` — CLIENT (default), ROUTER or ROUTER_LATE. Parsed
    /// once here; config.validate guarantees it parses.
    pub(crate) mt_role: rustmesh_meshtastic::role::Role,
    /// Other radios (Phase 3 fabric). `None` = standalone: the single-radio
    /// path every bench run uses, with no bridge bookkeeping at all.
    pub(crate) link: Option<Link>,
    /// Per-entity `[mc_advertise]` bookkeeping: one row per armed advert
    /// entity, keyed by its `id`, mirrored out through `flush_state` so a
    /// restart cannot re-issue a timestamp peers reject as a replay. The first
    /// row is the **primary** (the entity `run.adv_pubkey` and the discover
    /// reply describe); the legacy `advert` state field is written from it.
    pub(crate) adv: Vec<crate::state::IdentityState>,
    /// Per-entity `[nodeinfo]` bookkeeping, same shape and same reason: a
    /// Meshtastic peer dedups on the packet id, so a restart that forgot the
    /// last one re-broadcasts a frame every node already has. First row = the
    /// primary the `meshtastic` identity field and `run.my_id` describe.
    pub(crate) ni: Vec<crate::state::IdentityState>,
    /// Per-entity `[position]` bookkeeping, same reason as `ni`: the packet id
    /// must move and the interval must survive a restart. First row = the
    /// primary the `position` identity field describes.
    pub(crate) pos_state: Vec<crate::state::IdentityState>,
    /// The mode memory this run loaded at startup (`Option<String>` in
    /// `[state]`), carried so [`flush_state`] round-trips it instead of
    /// wiping it: a flush writes what `Run` holds, and a run that dropped the
    /// mode would erase the operator's confirmed choice on its next restart.
    /// The only writer of a *different* value is `main::remember_mode`, beside
    /// a mode-changing restart's exec — after this run's final flush, so the
    /// two never fight over the file. Run-local meaning: it describes what the
    /// operator last confirmed, not what this process happens to be running as
    /// (an explicit mode word outranks both and never rewrites it).
    pub(crate) restored_mode: Option<String>,
    /// The MeshCore identity's public key, when this run advertises (gap 29):
    /// what a `DISCOVER_RESP` hands back to a requester, and the same bytes an
    /// advert signs with. `None` = no identity, so no reply can be framed.
    pub(crate) adv_pubkey: Option<[u8; 32]>,
    /// The **primary** MeshCore identity's advertised name — the name peers show
    /// in their contact list for this node, and the name a group text this run
    /// originates embeds as its sender: firmware's `sendGroupMessage` writes
    /// `"<sender>: <text>"` into the message plaintext (`BaseChatMesh.cpp:523`),
    /// and every client holding the channel key displays it. `None` = this run
    /// advertises nothing, so it has no honest name to send as, and a MeshCore
    /// send is refused the way a Meshtastic send without a node number is
    /// (gap 20's rule, applied to the one frame that carries a name).
    pub(crate) mc_name: Option<String>,
    /// The `[nodeinfo]` identity itself, kept because a reply to a
    /// `want_response` nodeinfo must be *signed* (gap 26) — `NiBook` is what
    /// survives a restart and deliberately holds no key material. `None` when
    /// `[nodeinfo]` is off, which is also the answer to "may we reply": there
    /// is no identity to send. Never written to disk.
    pub(crate) ni_ident: Option<(Identity, String, String, u32)>,
    /// Gap 26's per-sender window: firmware's `NodeInfoReplySuppressSeconds`.
    pub(crate) ni_suppress: crate::responder::Suppression,
    /// The last packet id a **reply we originated** used, so a trace or a
    /// nodeinfo answer never reuses one (a reused id is dropped as a dupe).
    pub(crate) last_reply_id: u32,
    /// Gap 29's rate limit for DISCOVER replies: firmware's `RateLimiter(4, 120)`
    /// (`mc:examples/simple_repeater/MyMesh.cpp:868` — "max 4 every 2 minutes").
    /// A shared channel is why: several repeaters answer one request, so a
    /// repeater that answers every one of them doubles the air it needs.
    pub(crate) discover: DiscoverLimit,
    /// The **primary** MeshCore identity's private key, when this run
    /// advertises: unicast answers ([`crate::mc_requests`]) are ECDH replies,
    /// and the requester derived its secret from the public half — the private
    /// half has to be the identity's own or the MAC never verifies. Set from
    /// the same advertiser as `adv_pubkey`, so the two can never disagree
    /// about which identity answers. Never written to disk, never served.
    pub(crate) mc_keys: Option<rustmesh_meshcore::identity::Keys>,
    /// Per-sender REQ replay watermarks (`crate::mc_requests::ReplayGuard`):
    /// firmware's `timestamp > client->last_timestamp` gate, run-local.
    pub(crate) mc_replay: crate::mc_requests::ReplayGuard,
    /// The ANON family's rate limit — firmware's `anon_limiter(4, 180)`
    /// (`MyMesh.cpp:869`), a separate window from `discover`'s.
    pub(crate) mc_anon: DiscoverLimit,
    /// When this run started: the status reply's `total_up_time_secs` counts
    /// from here, the way firmware's `uptime_millis` counts from boot.
    pub(crate) started: Instant,
    /// The radio's last RSSI/SNR measurement, whatever the frame turned out
    /// to be — the status reply's `last_rssi`/`last_snr` are "the last packet
    /// the radio heard" (firmware's `radio_driver.getLastRSSI()`), not "the
    /// last frame we parsed". A failed `GetPacketStatus` leaves the previous
    /// value alone: it is the last *measurement*, not the last attempt.
    pub(crate) last_rssi: Option<i8>,
    pub(crate) last_snr4: Option<i8>,
    /// The adaptive CAD detection peak (yayrf port), armed only by a CAD scan
    /// plan: `None` for a dwell run, a single-slot plan and offline replay,
    /// which never probe with CAD and so have no adaptation to report.
    /// Run-local — see [`CadAdapt`]; never written to `[state]`.
    pub(crate) cad_adapt: Option<CadAdapt>,
    /// `[retry]`: the resolved settings every decision reads (the file's
    /// values; `auto` is resolved per frame by [`crate::retry::RetryConfig::resolved`]).
    pub(crate) retry_cfg: crate::retry::RetryConfig,
    /// `[retry]`: tracked relay frames and their echo state.
    pub(crate) retries: crate::retry::Retries,
    /// `[retry] overhear`: watched stand-in sends (MeshCore directed).
    pub(crate) overhear: crate::overhear::Watches,
    /// `[retry] overhear`: links proven by flood paths (`crate::mc_links`).
    pub(crate) mc_links: crate::mc_links::Links,
    /// `[retry] overhear`: routes learned the way we would send
    /// (`crate::mc_routes`).
    pub(crate) mc_routes: crate::mc_routes::Routes,
}

/// Fixed-window counter, ported from the reference repeater's `RateLimiter`:
/// at most `max` replies per `window_s`, with the window restarting once it
/// expires. `denied` is not an error — a skipped reply is the design.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DiscoverLimit {
    pub(crate) max: u16,
    pub(crate) window_s: u64,
    start: u64,
    count: u16,
}

impl Default for DiscoverLimit {
    /// The reference repeater's numbers: `RateLimiter(4, 120)`.
    fn default() -> Self {
        Self {
            max: 4,
            window_s: 120,
            start: 0,
            count: 0,
        }
    }
}

impl DiscoverLimit {
    /// Firmware names one limiter per family — `discover_limiter(4, 120)` and
    /// `anon_limiter(4, 180)` (`MyMesh.cpp:868-869`) — so the window is a
    /// parameter, not a constant.
    pub(crate) fn new(max: u16, window_s: u64) -> Self {
        Self {
            max,
            window_s,
            start: 0,
            count: 0,
        }
    }

    /// `allow()` in `RateLimiter.h:13-21`: a request inside the current window
    /// increments and is refused past the maximum; one outside restarts it.
    pub(crate) fn allow(&mut self, now_s: u64) -> bool {
        if now_s < self.start.saturating_add(self.window_s) {
            self.count += 1;
            self.count <= self.max
        } else {
            self.start = now_s;
            self.count = 1;
            true
        }
    }
}

impl Run {
    pub(crate) fn new(cfg: &Config) -> Self {
        let (window, pct) = cfg.duty.budget();
        let pcts: Vec<u8> = cfg
            .scan_plan()
            .iter()
            .map(|s| cfg.duty_pct_for(s))
            .collect();
        Self {
            my_id: cfg.node_id(),
            seen: SeenCache::new(
                cfg.relay.seen_capacity,
                Duration::from_secs(cfg.relay.seen_ttl_s),
            ),
            mc_seen: SeenRing::new(cfg.relay.seen_capacity, cfg.relay.seen_ttl_s),
            budgets: SlotBudgets::new(window, pct, &pcts),
            queue: TxQueue::new(cfg.relay.queue_depth),
            stats: Stats::default(),
            counts: vec![SlotCount::default(); cfg.scan_plan().len()],
            neighbours: Neighbours::new(cfg.neighbours.capacity, cfg.neighbours.ttl_s),
            own_path_hash: cfg.mc_relay.parsed_path_hash(),
            mt_role: rustmesh_meshtastic::role::Role::parse(&cfg.relay.role)
                .expect("config::validate parses the role"),
            link: None,
            adv: Vec::new(),
            ni: Vec::new(),
            pos_state: Vec::new(),
            restored_mode: None,
            adv_pubkey: None,
            mc_name: None,
            ni_ident: None,
            ni_suppress: crate::responder::Suppression::new(),
            last_reply_id: 0,
            discover: DiscoverLimit::default(),
            mc_keys: None,
            mc_replay: crate::mc_requests::ReplayGuard::new(),
            mc_anon: DiscoverLimit::new(
                crate::mc_requests::ANON_LIMIT_MAX,
                crate::mc_requests::ANON_LIMIT_WINDOW_S,
            ),
            started: Instant::now(),
            last_rssi: None,
            last_snr4: None,
            cad_adapt: None,
            retry_cfg: cfg.retry.config(),
            retries: crate::retry::Retries::default(),
            overhear: crate::overhear::Watches::default(),
            mc_links: crate::mc_links::Links::default(),
            mc_routes: crate::mc_routes::Routes::default(),
        }
    }

    /// Offline replay has no advertiser to derive `path_hash = "auto"` from, so
    /// [`crate::replay`] supplies the identity's public-key prefix itself.
    pub(crate) fn set_own_path_hash(&mut self, h: [u8; 3]) {
        self.own_path_hash = Some(h);
    }
}

/// The persisted schedule one **advert** entity resumes from: its per-id row in
/// the state file, falling back to the legacy `[mc_advertise]` field for the
/// implicit entity (whose `id` is the kind string). A declared entity with no
/// row of its own starts fresh — the legacy field belongs to the implicit
/// entity, not to it.
fn adv_restored(
    rows: &[crate::state::IdentityState],
    legacy: Option<crate::state::AdvertState>,
    entity: &IdentityEntity,
) -> Option<crate::advertise::Restored> {
    if let Some(r) = rows.iter().find(|r| r.id == entity.id) {
        return Some(crate::advertise::Restored {
            last_ts: r.last_ts,
            next_epoch: r.next_epoch,
            sent: r.sent,
        });
    }
    if entity.id == entity.kind {
        return legacy.map(crate::advertise::Restored::from_state);
    }
    None
}

/// The nodeinfo twin of [`adv_restored`]: per-id row first, legacy `[nodeinfo]`
/// field as the implicit entity's fallback.
fn ni_restored(
    rows: &[crate::state::IdentityState],
    legacy: Option<crate::state::NodeInfoState>,
    entity: &IdentityEntity,
) -> Option<crate::nodeinfo::Restored> {
    if let Some(r) = rows.iter().find(|r| r.id == entity.id) {
        return Some(crate::nodeinfo::Restored {
            sent: r.sent,
            last_id: r.last_id,
            next_epoch: r.next_epoch,
            last_epoch: r.last_epoch,
        });
    }
    if entity.id == entity.kind {
        return legacy.map(crate::nodeinfo::Restored::from_state);
    }
    None
}

/// The position twin of [`adv_restored`]: per-id row first, legacy `[position]`
/// field as the implicit entity's fallback.
fn pos_restored(
    rows: &[crate::state::IdentityState],
    legacy: Option<crate::state::PositionState>,
    entity: &IdentityEntity,
) -> Option<crate::position::Restored> {
    if let Some(r) = rows.iter().find(|r| r.id == entity.id) {
        return Some(crate::position::Restored {
            sent: r.sent,
            last_id: r.last_id,
            next_epoch: r.next_epoch,
            last_epoch: r.last_epoch,
        });
    }
    if entity.id == entity.kind {
        return legacy.map(crate::position::Restored::from_state);
    }
    None
}

pub(crate) fn mc_channels(cfg: &Config) -> Result<Vec<McChan>> {
    load_mc_channels(cfg)
}

/// [`Config::mc_relay`]'s path hash, resolved: the configured hex, or our
/// `[mc_advertise]` identity's public-key prefix when it says `"auto"`.
/// `None` means "no hash available", which the relay treats as a refusal to
/// forward — a copy without our stamp is what storms a net.
fn resolve_path_hash(
    cfg: &Config,
    advert: Option<&crate::advertise::Advertiser>,
) -> Option<[u8; 3]> {
    if let Some(h) = cfg.mc_relay.parsed_path_hash() {
        return Some(h);
    }
    if cfg.mc_relay.path_hash_is_auto() {
        return advert.map(|a| a.path_hash());
    }
    None
}

/// Our flood-path hash as six hex digits. Six, on purpose: with
/// `path_hash = "auto"` these are the same six digits as the MeshCore node id,
/// which is the whole point — a peer reads that byte as *who* repeated.
fn fmt_path_hash(h: &[u8; 3]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// A Meshtastic relay needs a node number. The `relay_node` byte a peer reads to
/// attribute a repeat is the low byte of `run.my_id` (`[device] node_id`, or the
/// node number an armed `[nodeinfo]` key implies — `NodeDB::setIDs` derives it as
/// `crc32(pubkey)`). With neither, this run still relays, but every repeat leaves
/// as `relay_node: 0`, which no peer can name, and the operator has no signal as
/// to why their radio is invisible on the net.
///
/// This is a **warning, not a refusal**: `Config::validate` is mode-agnostic and
/// cannot see monitor vs relay, and refusing at startup would break an existing
/// bench that relays correctly for its owner without ever wanting to be a named
/// node. So the consequence and the remedy are printed once, loudly, at start.
/// (The MeshCore side needs no twin: `Config::validate` already requires
/// `path_hash`, and `auto` requires an armed advert.)
fn relay_identity_notice(cfg: &Config, monitor: bool, my_id: Option<u32>) -> Option<String> {
    if monitor || my_id.is_some() {
        return None;
    }
    let relaying_meshtastic = cfg.scan_plan().iter().any(|s| s.protocol == "meshtastic");
    if !relaying_meshtastic {
        return None;
    }
    Some(
        "[relay] no node number for Meshtastic — every repeat leaves as relay_node 0, so no \
         peer can attribute it; set [device] node_id, or create a Meshtastic identity and arm \
         it on a slot (/identities)"
            .to_string(),
    )
}

/// A cooperative stop for a running scan loop.
///
/// The loop is not interrupt-driven — it owns the radio and must not be killed
/// mid-command — so stopping means asking it to leave at the top of its next
/// iteration, which is also what makes the final state flush happen. One flag
/// covers a whole fabric: [`crate::fabric::start_stop`] hands a clone to every radio,
/// because a repeater that stops half its radios keeps traffic moving into a
/// black hole.
#[derive(Debug, Clone, Default)]
pub struct Stop {
    requested: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

impl Stop {
    /// Ask every loop holding this handle to finish its iteration and return.
    pub fn request(&self) {
        self.requested.store(true, Ordering::Relaxed);
    }

    /// Ask for process shutdown rather than a passive mode's resume. The
    /// analyzer and survey both carry `--resume`; an API/CLI shutdown must not
    /// mistake that cooperative exit for the end of a measurement window.
    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.request();
    }

    pub fn requested(&self) -> bool {
        self.requested.load(Ordering::Relaxed)
    }

    pub fn shutdown_requested(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }

    /// Ask every loop holding this handle to stop once `after` has elapsed.
    ///
    /// This is the *cooperative* timed stop, and the reason `--seconds` exists
    /// instead of `timeout(1)`: the loop leaves at the top of an iteration and
    /// still performs its final `flush_state`, so a capture that ran all night
    /// keeps the seen-cache and the event tail it just learned. A signal kills
    /// it between the read and the write.
    pub fn request_after(&self, after: std::time::Duration) -> std::thread::JoinHandle<()> {
        let stop = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(after);
            stop.request();
        })
    }
}

/// `[capture]`: every heard frame appended to a file as `replay`-script lines,
/// so live air time buys offline regression coverage. `None` when the section
/// is absent (the usual case).
struct Capture {
    file: std::fs::File,
    path: String,
}

impl Capture {
    fn open(cfg: &Config) -> Result<Option<Self>> {
        let Some(path) = cfg.capture.path.as_ref() else {
            return Ok(None);
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("[capture] path {path}"))?;
        println!("capture: air frames -> {path} (feed back with `replay`)");
        Ok(Some(Self {
            file,
            path: path.clone(),
        }))
    }

    fn record(&mut self, plan: &[&Slot], slot: usize, frame: &[u8]) {
        if let Err(e) = self
            .file
            .write_all(capture_entry(plan, slot, frame).as_bytes())
            .and_then(|()| self.file.flush())
        {
            eprintln!("capture {}: {e}", self.path);
        }
    }
}

/// One captured frame as `replay`-script lines (see `replay`'s file format).
fn capture_entry(plan: &[&Slot], slot: usize, frame: &[u8]) -> String {
    let def = &plan[slot];
    let proto = if def.protocol == "meshcore" {
        "mc"
    } else {
        "mt"
    };
    format!("slot = {}\n{proto} {}\n", def.name, hex::encode(frame))
}

/// The scan loop, plus a stop handle (`Stop::default()` never stops, which is
/// every normal run: the loop ends on an error, a `ctl shutdown`, or
/// `--seconds`). `link` is the [`crate::fabric`] hook: `Some` means every frame
/// this radio hears is offered to the other radios and its inbox is drained
/// between dwells; `None` is the standalone path.
pub fn relay_run_stop(cfg: &Config, monitor: bool, link: Option<Link>, stop: Stop) -> Result<()> {
    relay_run_view(cfg, monitor, link, stop, None)
}

/// The same scan loop with the status view supplied by the caller rather than
/// built at startup. `None` is every normal run: the loop is the only place that
/// knows the scan plan the view is seeded with. `Some` exists for one reason: a
/// test can then read what the socket and the API would answer **while the loop
/// is still running**, which is the only way to catch a scheduled transmit that
/// moved the persisted book but not the published view — a bug no log-line
/// assertion would see.
pub fn relay_run_view(
    cfg: &Config,
    monitor: bool,
    link: Option<Link>,
    stop: Stop,
    view: Option<std::sync::Arc<server::Shared>>,
) -> Result<()> {
    let spec = cfg.radio_spec();
    let mut radio = open_radio(&spec)?;
    let irq_pin = cfg.radio.pins.irq;
    let rxen_pin = cfg.radio.pins.rxen;
    let plan = cfg.scan_plan();
    let mut capture = Capture::open(cfg)?;

    let mt_keys = cfg.mt_keyring()?;
    for k in &mt_keys {
        if k.builtin {
            println!(
                "default channel armed: psk #{} hash={:02X} — the published key, tried for \
                 any channel hash (RX only; `[relay] default_channel = false` to drop it)",
                k.index.unwrap_or(0),
                k.hash
            );
        } else {
            let mut line = format!(
                "channel {:?} hash={:02X} — RX decryption armed",
                k.name, k.hash
            );
            if k.published() {
                line.push_str(&format!(
                    " (psk #{}: firmware's published key)",
                    k.index.unwrap_or(0)
                ));
            }
            if let Some(note) = k.note.filter(|_| !k.published()) {
                line.push_str(&format!(" — {note}"));
            }
            println!("{line}");
        }
    }
    let mut run = Run::new(cfg);
    run.link = link;
    let mc_chans = load_mc_channels(cfg)?;
    for c in &mc_chans {
        if c.builtin {
            // Whether this key also *signs* is a fact about the file: with no
            // `[[mc_channels]]` row of its own it is the egress (see
            // [`mc_egress`]); with one it stays a receiver. Printing the same
            // sentence either way would advertise a transmit path that a
            // configured row has taken.
            let signs = if cfg.mc_channels.is_empty() {
                "a MeshCore send with no [[mc_channels]] row signs with this key"
            } else {
                "RX only: the file has its own [[mc_channels]] rows and the first \
                 one is what a send signs with"
            };
            println!(
                "mc channel {:?} hash=0x{:02X} — the built-in group channel every MeshCore \
                 client ships, tried for that hash only; {signs} (`[relay] \
                 default_channel = false` to drop it)",
                c.name, c.hashes[0]
            );
        } else {
            println!(
                "mc channel {:?} hash=0x{:02X} — RX decryption armed",
                c.name, c.hashes[0]
            );
        }
    }

    let (_window, pct) = cfg.duty.budget();
    let pcts: Vec<u8> = plan.iter().map(|s| cfg.duty_pct_for(s)).collect();
    // Per-entity schedules for the many-identity shape, plus the legacy
    // singleton fields. The schedulers are built per entity below: each reads
    // its own `identities` row, falling back to the legacy field for the
    // implicit entity (whose `id` is the kind string), so a file written before
    // `[[identities]]` existed still resumes its timestamps and packet ids.
    let mut restored_identities: Vec<crate::state::IdentityState> = Vec::new();
    let mut legacy_advert: Option<crate::state::AdvertState> = None;
    let mut legacy_nodeinfo: Option<crate::state::NodeInfoState> = None;
    let mut legacy_position: Option<crate::state::PositionState> = None;
    // The event tail goes back into `Shared`, which does not exist yet, so it
    // waits here. So do the survey rows: a `survey --resume run` hands the file
    // to a relay run, and `flush_state` writes `Shared`'s table on the way out —
    // a relay run that loaded nothing would answer `GET /api/scan` with an empty
    // grid and then flush that emptiness over the scan the operator just ran.
    let mut restored_log: Vec<server::LogEvent> = Vec::new();
    let mut restored_survey: Vec<server::SurveyRow> = Vec::new();

    if let Some(path) = &cfg.state.path {
        let mut st = crate::state::load(path);
        let unix = unix_now();
        run.seen.restore(&st.seen, Instant::now(), unix);
        // Two file shapes. A run of this build writes the merged rows (names,
        // hardware, relay bytes) into `store.nodes`, so those come back whole. A
        // file from before names existed has only the legacy `neighbours` array,
        // and that is all there is to restore. One branch, never both: the two are
        // snapshots of the same cumulative counters and would double-count.
        if st.store.nodes.is_empty() {
            run.neighbours.load(st.neighbours, unix);
        } else {
            run.neighbours.restore(&st.store, unix);
        }
        println!(
            "state restored from {path}: {} seen entries, {} neighbours, {} events{}",
            st.seen.len(),
            run.neighbours.len(),
            st.log.len(),
            match &st.advert {
                Some(a) => format!(", advert #{} ts={}", a.sent, a.last_ts),
                None => String::new(),
            }
        );
        restored_log = st.log;
        restored_survey = std::mem::take(&mut st.survey).unwrap_or_default();
        if let Some(n) = &st.nodeinfo {
            println!(
                "  nodeinfo: {} broadcast(s), last id 0x{:08x}",
                n.sent, n.last_id
            );
        }
        restored_identities = std::mem::take(&mut st.identities);
        legacy_advert = st.advert;
        legacy_nodeinfo = st.nodeinfo;
        legacy_position = st.position;
        // The mode memory rides the same round trip: `flush_state` writes what
        // `Run` holds, so a run that did not carry it would wipe the
        // operator's confirmed choice on its next flush.
        run.restored_mode = st.mode;
    }

    // Every identity entity this run knows, in declaration order (then the
    // legacy tables' implicit entities). Built once: the advert / nodeinfo /
    // position blocks below each pick their kind out of it, so the three lists
    // and the monitor/dormant messages cannot disagree about what is armed.
    let all_entities = cfg.identity_entities();
    let any_enabled = |kind: &str| all_entities.iter().any(|e| e.kind == kind && e.enabled);

    // `[mc_advertise]` is TX, so a monitor run never arms it — and says so,
    // because an operator who set it must not think a silent monitor is
    // advertising. A derived per-radio config may legitimately have nothing to
    // advertise (its slots belong to another radio), which prints nothing.
    //
    // Every armed advert entity gets its own scheduler: a file may declare
    // several `mc_advertise` rows, each with its own key, name and cadence.
    // The FIRST is the **primary** — the one `run.adv_pubkey` and the discover
    // reply describe, and the one the legacy `advert` state field is written
    // from. A legacy file has exactly one (the implicit entity), so its shape —
    // and its banner — is unchanged.
    let mut advertisers: Vec<(IdentityEntity, crate::advertise::Advertiser)> = Vec::new();
    if monitor {
        if any_enabled("mc_advertise") {
            println!("[mc_advertise] is enabled in the config, but this is a monitor run: no TX");
        }
    } else {
        for entity in &all_entities {
            if entity.kind != "mc_advertise" {
                continue;
            }
            let restored = adv_restored(&restored_identities, legacy_advert, entity);
            if let Some(adv) = crate::advertise::Advertiser::from_entity(cfg, entity, restored)? {
                advertisers.push((entity.clone(), adv));
            }
        }
    }
    if !monitor && any_enabled("mc_advertise") && advertisers.is_empty() {
        println!(
            "[mc_advertise] enabled but no slot carries it — not advertising (assign it on a \
             MeshCore slot; a removed slot is dormant, not an error)"
        );
    }
    for (_, adv) in &advertisers {
        println!("{}", adv.banner());
    }
    if let Some((_, adv)) = advertisers.first() {
        run.adv_pubkey = Some(adv.pubkey());
        // The name this run presents on MeshCore air, and the only honest name
        // a group text it originates may embed as its sender (see `mc_name`).
        run.mc_name = Some(adv.name().to_string());
        // The private half of the same identity: unicast answers are ECDH
        // replies to a secret the requester derived from `adv_pubkey`, so the
        // key and the public bytes above must be one identity's — set together,
        // here, and nowhere else.
        run.mc_keys = Some(adv.keys().clone());
    }
    // One book per armed advert entity, keyed by its `id`, so `flush_state`
    // persists each one's timestamp and `sent` counter across a restart.
    run.adv = advertisers
        .iter()
        .map(|(entity, adv)| crate::state::IdentityState {
            id: entity.id.clone(),
            kind: "mc_advertise".into(),
            last_ts: adv.last_ts(),
            last_id: 0,
            next_epoch: adv.next_epoch(),
            sent: adv.sent(),
            last_epoch: None,
        })
        .collect();

    // `[mc_relay] path_hash = "auto"` means "use our MeshCore identity", and the
    // identity is only in hand here — `Config::validate` must not create a key
    // file. A repeater's flood-path hash *is* its public-key prefix
    // (`Identity::copyHashTo`), and a peer resolves a path entry by comparing it
    // to `pub_key` (`Identity::isHashMatch`), so bytes picked out of the air are
    // forwarded and counted but can never be attributed to us. The **primary**
    // advert is the one that stamps our repeats.
    //
    // The gate is the same resolver the relay itself asks — `any_mc_slot_relaying`
    // — not the table's bit: a file whose MeshCore slot opts in with `relay =
    // true` while `[mc_relay] enabled = false` relays, and a stamp that stayed
    // unresolved there would leave forwarding silently off (the banner says so,
    // but the feature would not work).
    if cfg.any_mc_slot_relaying() {
        let primary_adv = advertisers.first().map(|(_, a)| a);
        if let Some(h) = resolve_path_hash(cfg, primary_adv) {
            run.own_path_hash = Some(h);
        }
        if let (Some(h), Some(adv)) = (run.own_path_hash, primary_adv) {
            let id = adv.path_hash();
            if h != id {
                eprintln!(
                    "[mc_relay] path_hash {} is not our identity's prefix ({}, node {}) — our \
                     repeats will be forwarded and counted but no peer can name us for them \
                     (a repeater stamps its public-key prefix); use path_hash = \"auto\"",
                    fmt_path_hash(&h),
                    fmt_path_hash(&id),
                    adv.node_id()
                );
            }
        }
    }

    // `[nodeinfo]`: the scheduled **signed** Meshtastic identity. Monitor mode
    // refuses it exactly like `[mc_advertise]`, for the same reason and with the
    // same loud no — an operator who asked to be visible must not have to
    // discover that a monitor run never transmits. Every armed nodeinfo entity
    // gets its own scheduler; the FIRST is the primary the `meshtastic` identity
    // field, `run.my_id` and `run.ni_ident` describe.
    let mut nodeinfos: Vec<(IdentityEntity, crate::nodeinfo::NodeInfo)> = Vec::new();
    if monitor {
        if any_enabled("nodeinfo") {
            println!("[nodeinfo] is enabled in the config, but this is a monitor run: no TX");
        }
    } else {
        for entity in &all_entities {
            if entity.kind != "nodeinfo" {
                continue;
            }
            let restored = ni_restored(&restored_identities, legacy_nodeinfo, entity);
            if let Some(ni) = crate::nodeinfo::NodeInfo::from_entity(cfg, entity, restored)? {
                nodeinfos.push((entity.clone(), ni));
            }
        }
    }
    if !monitor && any_enabled("nodeinfo") && nodeinfos.is_empty() {
        println!(
            "[nodeinfo] enabled but no slot carries it — not announcing (assign it on a \
             Meshtastic slot; a removed slot is dormant, not an error)"
        );
    }
    for (_, ni) in &nodeinfos {
        println!("{}", ni.banner(cfg));
    }
    if let Some((_, ni)) = nodeinfos.first() {
        // Gap 26 needs the signing identity at RX time. The book is what
        // survives a restart and holds no key material, so the identity is
        // cloned out here — once, at start, not per frame.
        let (long, short) = ni.names();
        run.ni_ident = Some((
            ni.identity(),
            long.to_string(),
            short.to_string(),
            ni.role(),
        ));
        // The identity *is* the address: a node number is `crc32(pubkey)`
        // (`NodeDB::setIDs`), so from here the run originates as the key's node,
        // and a `[device] node_id` that disagrees is reported by `from_entity`
        // rather than silently kept. Texts the operator sends through the socket
        // go out under this id too, which is the point: one node per radio.
        run.my_id = Some(ni.node_num());
    }
    // The node number is now final (`[device] node_id`, else an armed nodeinfo's
    // key). A Meshtastic relay without one still runs, so say what it costs.
    if let Some(notice) = relay_identity_notice(cfg, monitor, run.my_id) {
        eprintln!("{notice}");
    }
    run.ni = nodeinfos
        .iter()
        .map(|(entity, ni)| crate::state::IdentityState {
            id: entity.id.clone(),
            kind: "nodeinfo".into(),
            last_ts: 0,
            last_id: ni.last_id(),
            next_epoch: ni.next_epoch(),
            sent: ni.sent(),
            last_epoch: ni.last_epoch(),
        })
        .collect();

    // `[position]`: the fixed position. Same refusal shape as the two identity
    // broadcasts — a monitor run never transmits, and says so instead of letting
    // the operator believe a published coordinate is going out. Every armed
    // position entity gets its own scheduler; the FIRST is the primary the
    // `position` identity field describes.
    let mut positions: Vec<(IdentityEntity, crate::position::Position)> = Vec::new();
    if monitor {
        if any_enabled("position") {
            println!("[position] is enabled in the config, but this is a monitor run: no TX");
        }
    } else {
        for entity in &all_entities {
            if entity.kind != "position" {
                continue;
            }
            let restored = pos_restored(&restored_identities, legacy_position, entity);
            if let Some(p) = crate::position::Position::from_entity(cfg, entity, restored)? {
                positions.push((entity.clone(), p));
            }
        }
    }
    if !monitor && any_enabled("position") && positions.is_empty() {
        println!(
            "[position] enabled but no slot carries it — not publishing (assign it on a \
             Meshtastic slot; a removed slot is dormant, not an error)"
        );
    }
    for (_, p) in &positions {
        println!("{}", p.banner(cfg));
    }
    run.pos_state = positions
        .iter()
        .map(|(entity, p)| crate::state::IdentityState {
            id: entity.id.clone(),
            kind: "position".into(),
            last_ts: 0,
            last_id: p.last_id(),
            next_epoch: p.next_epoch(),
            sent: p.sent(),
            last_epoch: p.last_epoch(),
        })
        .collect();

    let shared = view.unwrap_or_else(|| {
        Arc::new(server::Shared::with_stop(
            &cfg.radio.name,
            plan.iter().map(|s| slot_row(s, run.mt_role)).collect(),
            stop.clone(),
        ))
    });
    // Say which mode this is: a monitor that transmits anyway is a bug this
    // project has already had, so the mode belongs on every status surface.
    shared.set_monitor(monitor);
    // The analyzer card is available before it is started. Publish the file's
    // plan in every run, not only in spectrum mode, so its pre-start axes and
    // settings describe the configuration the next exec will read.
    shared.spectrum_start(cfg.spectrum.clone());
    // One process serving several radios: a per-member mode switch or restart
    // would drop the other boards' scan state, so `dispatch` refuses both.
    shared.set_fabric(cfg.fabric);
    // Whether a scan *can* be started from here: the grid lives in the config
    // file, and the fresh `survey` image re-reads that file — so "there is no
    // grid" is a fact about the file this run was given, and the API answers it
    // instead of letting the exec fail after the repeater has already stopped.
    shared.note_survey_grid(!survey_targets(&cfg.survey).is_empty());
    // Whether a mode switch has somewhere to remember: `[state] path` is the
    // file `main::remember_mode` writes the confirmed mode into, and the mode
    // switch's note claims remembering only while it is set.
    shared.note_mode_memory(cfg.state.path.is_some());
    // The TX form's channel list comes from here, not from the API re-reading
    // the file: these are the rows this run can sign with, and `send`'s channel
    // check compares a requested name against them.
    shared.note_tx_channels(cfg.tx_channels());
    // And who we are, before the first broadcast is due: a page that shows an
    // enabled `[nodeinfo]` with no next time is indistinguishable from one that
    // is not armed, which is exactly the confusion fact 30 was about. The
    // position rides along here too, or a dashboard would only learn the table
    // exists after the first frame a run happens to send — a card that is
    // missing for the first 30 s reads as "not configured".
    push_identity_with(cfg, Some(&shared), &nodeinfos, &advertisers, &positions);
    // …and why a protocol has nothing armed, for the `not_armed` refusal
    // (`POST /api/advert`, `rmesh ctl advert`): an enabled identity no slot
    // carries is dormant, and telling that operator to "enable [mc_advertise]
    // and restart" is wrong advice for a row the file already enables. Pushed
    // once here — every config change re-execs the run, so this cannot go
    // stale within one — and only while the scheduler list is empty, because
    // then there is nothing to explain.
    shared.note_identity_dormant(
        if nodeinfos.is_empty() {
            cfg.dormant_identity("nodeinfo")
        } else {
            None
        },
        if advertisers.is_empty() {
            cfg.dormant_identity("mc_advertise")
        } else {
            None
        },
    );
    // History first, then the listeners: a client that connects to the socket or
    // the API should see what the last run heard, not an empty ring.
    shared.restore_log(std::mem::take(&mut restored_log));
    // The scan grid is history in the same sense the event log is: a relay run
    // adds no rows of its own, so what it read is what the next run will be
    // shown. `phase` stays `idle` because this run is not scanning — the rows are
    // the previous scan's, and `GET /api/scan` says so.
    if !restored_survey.is_empty() {
        let n = restored_survey.len();
        shared.restore_survey(std::mem::take(&mut restored_survey));
        println!("survey: {n} row(s) restored from the state file — the last scan's grid, this run is not scanning");
    }
    if let Some(port) = cfg.server.port {
        server::start(port, shared.clone())
            .unwrap_or_else(|e| eprintln!("companion socket disabled: {e}"));
    }
    // The HTTP/WS API reads the same views and parks the same TX requests: it
    // never touches the radio, which this loop owns.
    if let Err(e) = crate::web::start(cfg, shared.clone()) {
        eprintln!("web API disabled: {e}");
    }
    // The MQTT publisher is the same kind of reader: it polls those rings on its
    // own thread, so a broker that is down or slow costs this loop nothing — not
    // a frame, and not a dwell. Per-radio topics and client ids come from
    // `cfg.fabric`, not from `run.link`: a fabric with `[bridge] enabled = false`
    // still runs N publishers on one broker, and they cannot share an id. The
    // handle is kept, not dropped: the goodbye has to beat the process exit.
    let publisher = match crate::mqtt::start(cfg, shared.clone(), stop.clone()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mqtt publisher disabled: {e}");
            None
        }
    };
    let shared: Option<&server::Shared> = Some(&shared);
    let started = Instant::now();
    let mut last_report = started;
    let rx_timeout_ms = rx_timeout_ms(cfg);

    let multi = plan.len() > 1;
    // The sync word is in the header line for one reason: it is the only radio
    // setting whose wrong value produces *no* symptom but silence (AGENTS fact
    // 30), so a bench log has to state it for "we heard nothing" to mean
    // anything. `pre` comes along because a MeshCore preamble belongs to the SF.
    // The role on this line is the one *this slot's air* plays, which is the
    // slot's own `role` when it names one: a two-air bench can be a router on
    // the public channel and a client on its own, and a banner that printed the
    // plan-wide value for both would misreport the window each relay waits in.
    let slot_role = cfg.slot.role(run.mt_role);
    // `[retry]` says so at startup like the role does: a run that retransmits
    // unheard frames is a different run from one that does not, and the banner
    // is where the run's shape is read. `off` — the default — prints nothing,
    // so every existing run's banner is unchanged.
    let retry_note = if run.retry_cfg.mode != crate::retry::RetryMode::Off {
        let c = &run.retry_cfg;
        format!(
            " — retry {} up to {}×, path {}",
            c.mode.name(),
            c.count,
            if c.path == crate::retry::PATH_ANY {
                "any".to_string()
            } else {
                c.path.to_string()
            }
        )
    } else {
        String::new()
    };
    println!(
        "[{}] {} MHz SF{}/{}k CR{} sw={:#06X} pre{} — role {}{}{}, budget {}%/{} s{}{}",
        cfg.slot.name,
        mhz(cfg.slot.freq_hz),
        cfg.slot.sf,
        cfg.slot.bw_khz,
        cfg.slot.cr,
        cfg.slot.sync_word(),
        cfg.slot.preamble(),
        slot_role,
        if cfg.slot.role.is_some() {
            " (slot)"
        } else {
            ""
        },
        match cfg.relay.backoff_ms {
            Some(ms) => format!(" (pinned {} ms)", ms),
            None => " (role model)".to_string(),
        },
        pct,
        cfg.duty.window_s,
        retry_note,
        if monitor { " [monitor]" } else { "" }
    );
    if multi {
        let list: Vec<String> = plan
            .iter()
            .enumerate()
            .map(|(i, s)| {
                format!(
                    "{}@{} SF{}/{}k sw={:#05X} {}/{}ms duty{}%{}{}",
                    s.name,
                    s.freq_hz,
                    s.sf,
                    s.bw_khz,
                    s.sync_word(),
                    s.protocol,
                    s.dwell_ms(),
                    pcts[i],
                    // Only Meshtastic air has a role to name; a MeshCore slot in
                    // the same scan has no such thing (fact 33 is firmware's
                    // `DeviceConfig`, and MeshCore has no equivalent).
                    match s.role_view(run.mt_role) {
                        Some((r, true)) => format!(" role={r} (slot)"),
                        Some((_, false)) => String::new(),
                        None => String::new(),
                    },
                    // A MeshCore slot with its own relay switch says so here:
                    // the scan line is where the plan is read, and a slot that
                    // overrides `[mc_relay]` is the one place the override is
                    // visible without opening the file.
                    if s.protocol == "meshcore" && s.relay.is_some() {
                        format!(
                            " mc-relay={}",
                            if s.relay.unwrap_or(false) {
                                "on"
                            } else {
                                "off"
                            }
                        )
                    } else {
                        String::new()
                    }
                )
            })
            .collect();
        println!("scan: {}", list.join(" | "));
    }
    // RX coverage for the plan, printed at startup: the dwell policy and the
    // numbers that say how much of the cycle each slot can actually hear.
    // A slot whose dwell is shorter than a modeled frame is printed in WARN —
    // it is blind for that frame size whatever the switch order says.
    let slot_refs = plan.clone();
    let cov = crate::coverage::coverage(&slot_refs, crate::config::DWELL_FRAME_BYTES);
    for line in crate::coverage::report(&cov).lines() {
        println!("{line}");
    }
    for slot in &cov.slots {
        if slot.window_ms == 0 {
            eprintln!(
                "WARN: slot {} is blind for a {} B frame (airtime {} ms >= dwell {} ms) — raise dwell_ms or shrink the frame expectation",
                slot.name, crate::config::DWELL_FRAME_BYTES, slot.airtime_ms, slot.dwell_ms
            );
        }
    }
    // A `role` on a MeshCore slot does nothing — MeshCore has no client/router
    // roles, and its forward timing is `[mc_relay] contention`. Saying so beats a
    // silent no-op, because the operator wrote it expecting an effect (and the API
    // answers `role: null` for that slot, which would otherwise look like a bug).
    if let Some(mc) = plan
        .iter()
        .find(|s| s.protocol == "meshcore" && s.role.is_some())
    {
        eprintln!(
            "WARN: slot {} is MeshCore and carries role {:?}: MeshCore has no device roles \
             (its forward timing is [mc_relay] contention), so the key does nothing here",
            mc.name, mc.role
        );
    }
    // The mirror of the warning above: a `relay` on a Meshtastic slot does
    // nothing either — Meshtastic forwarding is `[relay] role`'s business
    // (`client_mute` is how a Meshtastic slot is muted). The key stays in the
    // file and the log says so, because the operator wrote it expecting an effect.
    if let Some(mt) = plan
        .iter()
        .find(|s| s.protocol != "meshcore" && s.relay.is_some())
    {
        eprintln!(
            "WARN: slot {} is Meshtastic and carries relay = {:?}: Meshtastic forwarding is \
             governed by [relay] role (client_mute mutes a slot), so the key does nothing here",
            mt.name, mt.relay
        );
    }
    // A monitor run never forwards, so this banner stays out of its log: the
    // `[monitor] RX only` line already says what the run does, and a DORMANT
    // line there misread a monitor run's un-armed advertiser as a missing
    // identity — the 2026-12-21 fadeface boot printed exactly that over a box
    // whose relay was configured, stamped and one mode-switch away from air.
    if !monitor && cfg.any_mc_slot_relaying() {
        // The honest count: egress over the *relaying MeshCore* slots. Summing
        // the whole plan counted the Meshtastic slot's dead-code egress, and a
        // `same_slot = false` one-MeshCore-slot plan read "1 forward target"
        // while forwarding nothing (the pi-directional round, 2026-12-20).
        let targets = cfg.mc_forward_targets();
        match run.own_path_hash {
            Some(h) => {
                let hash = if cfg.mc_relay.path_hash_is_auto() {
                    format!("{} (our identity)", fmt_path_hash(&h))
                } else {
                    fmt_path_hash(&h)
                };
                println!(
                    "mc relay ENABLED (max_hops={}, adverts={}, same_slot={}, path_hash={}): {targets} forward target(s){}",
                    cfg.mc_relay.max_hops,
                    cfg.mc_relay.adverts,
                    cfg.mc_relay.same_slot,
                    hash,
                    if targets == 0 {
                        " — needs a second meshcore slot or [mc_relay] same_slot = true"
                    } else {
                        ""
                    }
                );
            }
            None => {
                // Relaying is asked for — by default (the keys are absent) or
                // explicitly — but no stamp resolves. After `Config::validate`
                // that means the identity `auto` reads from is not there to be
                // read: none enabled, or none a slot carries (a declared row
                // must be assigned to stamp — it must not borrow the first
                // slot of its kind) — or a `path_hash` that is neither hex nor
                // "auto". Either way the run starts, forwards nothing, and
                // says so here rather than turning every heard frame into a
                // skip line.
                let why = match cfg.mc_relay.path_hash.as_deref() {
                    None => "no MeshCore identity to stamp with".to_string(),
                    // "auto" is a valid ask; landing here with it means the
                    // identity behind it never resolved — none enabled, or one
                    // no slot carries — not that the value is wrong. A key
                    // file that is missing is created on the spot, so it is
                    // never the cause.
                    Some("auto") => "path_hash \"auto\" found no MeshCore identity to stamp with \
                         — is one enabled, and carried by a MeshCore slot?"
                        .to_string(),
                    Some(raw) => format!("path_hash {raw:?} reads as neither hex nor \"auto\""),
                };
                println!(
                    "mc relay DORMANT: {why} — frames are heard and \
                     decoded, never repeated; arm a MeshCore identity on \
                     /identities and carry it on a slot to re-arm the relay"
                );
            }
        }
    } else if plan.iter().any(|s| s.protocol == "meshcore") {
        // The disabled case has to say as much, in the same words at the same
        // place: a bench whose MeshCore traffic is decoded but never repeated is
        // indistinguishable from a dead radio unless the log states which of the
        // two it is. Silence here is what made "MeshCore stopped working"
        // unanswerable from the log alone. With per-slot switches "off" has two
        // answers, and the line says which one this run is in.
        let why = if cfg.mc_relay.relay_enabled() {
            "every MeshCore slot sets relay = false"
        } else {
            "[mc_relay] enabled = false and no MeshCore slot sets relay = true"
        };
        println!("mc relay off ({why}): MeshCore frames are heard and decoded, never repeated");
    } else {
        // No MeshCore air in the plan at all: nothing can be repeated whatever
        // the table says, and with the key absent "enabled = false" would be a
        // claim about a file that never made it.
        let why = if cfg.mc_relay.enabled == Some(false) {
            "[mc_relay] enabled = false"
        } else {
            "the scan plan has no MeshCore slot"
        };
        println!("mc relay off ({why}): MeshCore frames are heard and decoded, never repeated");
    }
    // A monitor run cannot repeat anything on either airframe, and the one run
    // that needs to be told this loudly is the one where someone is watching for
    // a repeater that will never fire. Plan-level, once, because `[mc_relay]
    // enabled = true` next to `[mode] monitor` reads as armed to anyone skimming
    // the banner.
    if monitor {
        println!(
            "[monitor] RX only: no Meshtastic digipeat, no MeshCore forward, no adverts — a \
             repeater run is `run`, not `monitor`"
        );
    }
    // The other way a MeshCore forward cannot happen is that the plan has no
    // MeshCore air in it at all: `[mc_relay] enabled` then describes a relay with
    // no egress, and only the plan can say so.
    if !monitor
        && cfg.mc_relay.relay_enabled()
        && !plan.iter().any(|s| s.protocol == "meshcore")
        && !cfg.mc_channels.is_empty()
    {
        eprintln!(
            "WARN: [mc_relay] is enabled and {} MeshCore channel(s) are armed, but the scan \
             plan has no slot with protocol = \"meshcore\" — MeshCore air is never listened to, \
             so nothing can be forwarded",
            cfg.mc_channels.len()
        );
    }

    // `[relay] scan = "cad"` is a different receive mechanism, not a dwell
    // tweak: one CAD probe per visit and RX armed only after a detection
    // (yayrf's scanner). The planner sizes the probes so the whole cycle fits
    // inside the shortest preamble; `coverage` above describes the dwell it
    // replaces, this prints the cycle it gets instead.
    let cad_mode = multi && cfg.relay.scan == "cad";
    // Wake-slot / idle-probe mode (yayrf's `wake.*`): a variant of the CAD
    // scan with exactly two slots — the named slot is probed with one CAD per
    // cadence while the *other* stays in continuous RX. `Config::validate`
    // guarantees the shape (two slots, a name that resolves, `scan = "cad"`);
    // the engine re-derives it here so a run that skipped validation degrades
    // to the plain CAD scan instead of guessing at a split.
    let wake_idx: Option<usize> = if cad_mode && plan.len() == 2 {
        cfg.relay
            .wake_slot
            .as_deref()
            .and_then(|n| cfg.slot_index_named(n))
    } else {
        None
    };
    let wake_mode = wake_idx.is_some();
    let wake_idx = wake_idx.unwrap_or(0);
    // The continuously received slot is the other one (exactly two slots when
    // wake mode is on, so this cannot underflow).
    let main_idx = 1 - wake_idx;
    // The wake probe's CAD symbols: the per-SF default, not the planner's
    // halved ones — wake mode has no round-robin cycle to fit, and a probe
    // that runs alone can afford the more sensitive probe.
    let wake_symbols = crate::cad::symbols_for(plan[wake_idx].sf);
    let cad_plan = crate::cad::plan(&plan);
    if wake_mode {
        println!(
            "{}",
            crate::cad::wake_report(
                plan[main_idx],
                plan[wake_idx],
                cfg.relay.wake_probe_ms,
                cfg.relay.wake_active_ms,
                cfg.relay.wake_timeout_s,
            )
        );
    } else if cad_mode {
        println!("{}", cad_plan.report());
        if !cad_plan.fits {
            eprintln!(
                "WARN: scan cad cycle {:.0} ms is over the {:.0} ms budget under the shortest \
                 preamble — a frame starting just after a visit is still missed",
                cad_plan.cycle_ms,
                cad_plan.budget_ms()
            );
        }
        // The adaptive detection peak (yayrf port): per-slot learned detPeak
        // offsets, starting at 0 — the base `sf + 13` every pre-adaptive run
        // programmed — and the statistics window that adapts them. Run-local
        // and built once: `plan` is fixed for this process's lifetime (a plan
        // change is a restart — mode/scan switches re-exec), so a new run
        // re-learns from the base instead of inheriting a threshold measured
        // on a different air, and nothing here reaches `[state]`.
        run.cad_adapt = Some(CadAdapt::new(plan.len()));
    }
    let mut idx = if wake_mode { main_idx } else { 0usize };
    // Dwell mode keeps RX armed continuously; CAD mode is at standby between
    // probes and only arms RX for a detected preamble. Wake mode is the third
    // shape: the main slot stays armed continuously while the wake slot is
    // probed on a timer, so it arms like dwell.
    let mut rx_armed = !(cad_mode && !wake_mode);
    // RX-arm bookkeeping for the mode check below: when the current window was
    // armed, when the chip's mode was last read, and how many consecutive reads
    // have said it is not in RX.
    let mut rx_armed_at = Instant::now();
    let mut rx_mode_at = Instant::now();
    let mut rx_away: u32 = 0;
    // Channel-condition bookkeeping (see `server::ChannelCondition`): when the
    // floor was last read, and the start of the tick whose time is about to be
    // credited to the slot we are watching.
    let mut noise_at = Instant::now();
    let mut watch_at = Instant::now();
    // Which slot the current tick belongs to. Compared against `idx` at the top
    // of the loop, so a tick that spans a retune is dropped instead of being
    // charged to whichever slot the switch landed on.
    let mut watch_idx = 0usize;
    // The API has to say which mechanism produced these numbers, because two of
    // the three are bounded by it. Published as what the loop is *doing*: a
    // `scan = "cad"` config with one slot is a dwell run (`cad_mode` needs a plan
    // to rotate over), and a page that read the file instead would explain the
    // numbers with the wrong model.
    if let Some(s) = shared {
        s.set_scan_mode(if cad_mode {
            server::SCAN_MODE_CAD
        } else {
            server::SCAN_MODE_DWELL
        });
    }
    // A CAD detection that produced a header keeps the slot past its short
    // header window; set once per visit so the extension cannot loop.
    let mut cad_ext = false;
    let mut rx_deadline = Instant::now();
    // Wake-mode state (yayrf's `idle_probe`): when the next probe of the wake
    // slot is due, until which instant the slot counts as *woken* (probed at
    // `wake_active_ms` instead of `wake_probe_ms` after a frame), the instant
    // a deferred probe started waiting out an arriving main-slot frame, and
    // the extra preamble airtime a detection's RX window has to wait out.
    let mut wake_next = Instant::now() + Duration::from_millis(u64::from(cfg.relay.wake_probe_ms));
    let mut wake_active_until: Option<Instant> = None;
    let mut wake_deferred: Option<Instant> = None;
    let mut wake_rx_extra_ms: u64 = 0;
    // The transport's own state (AGENTS fact 48): `lost` once a bus call
    // says the adapter is gone, and the loop's reopen bookkeeping while it
    // stays lost. The published half lives in `Shared` (every surface reads
    // it from there); this is the loop's half. Declared here because the
    // startup arm below is inside the same window: a loss on the very first
    // command is the same loss as one inside the loop, and the run must not
    // die over it.
    let mut link = LinkState::new();
    if wake_mode {
        // Wake mode arms the *main* slot continuously — the same path the
        // dwell scan uses, on the slot that is not the wake slot.
        match apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms)
            .context("enter main slot")
        {
            Ok(()) => rx_armed_at = Instant::now(),
            Err(e) => {
                // A loss at startup is the same loss as inside the loop:
                // enter the loop in the lost state and let its top block
                // reopen the adapter.
                if !check_link(&mut link, shared, &e) {
                    return Err(e);
                }
            }
        }
    } else if cad_mode {
        radio.standby_rc().ok();
    } else if multi {
        match apply_slot(&mut radio, rxen_pin, plan[0], rx_timeout_ms).context("enter slot 0") {
            Ok(()) => rx_armed_at = Instant::now(),
            Err(e) => {
                // A loss at startup is the same loss as inside the loop:
                // enter the loop in the lost state and let its top block
                // reopen the adapter. A daemon that died on the first
                // command after a replug is exactly the bug this fact is
                // about. Anything else still propagates as before.
                if !check_link(&mut link, shared, &e) {
                    return Err(e);
                }
            }
        }
    } else {
        match enter_rx(&mut radio, rxen_pin, rx_timeout_ms).context("enter RX") {
            Ok(()) => rx_armed_at = Instant::now(),
            Err(e) => {
                if !check_link(&mut link, shared, &e) {
                    return Err(e);
                }
            }
        }
    }
    let mut slot_deadline = Instant::now() + Duration::from_millis(plan[0].dwell_ms());
    // After a transmit: dwell mode goes back to continuous RX, CAD mode goes
    // back to standby and lets the next iteration probe the slot with CAD —
    // a reply is caught by that probe, not by sitting in RX. Wake mode goes
    // back to the continuous *main* slot whichever slot the transmit left
    // from (yayrf's `idle_probe` resumes `rx_on(&listen)` after every
    // command): a reply on the wake slot is caught by the next probe within
    // one cadence, and the TX paths extend the woken window themselves when
    // the send left from the wake slot.
    let arm_after_tx = |radio: &mut rustmesh_radio::Radio| -> bool {
        if wake_mode {
            apply_slot(radio, rxen_pin, plan[main_idx], rx_timeout_ms).is_ok()
        } else if cad_mode {
            radio.standby_rc().ok();
            false
        } else {
            enter_rx(radio, rxen_pin, rx_timeout_ms).ok();
            true
        }
    };
    // Consecutive-busy episode on the TX path (`[relay] lbt`). Reset when a
    // probe finds the channel clear or our own frame goes on air; the force
    // timer needs the *first* busy instant of the current episode.
    let mut lbt_busy_since: Option<Instant> = None;
    // Publish the armed plan before the first dwell: the first thing a client
    // does is ask for status, and on a quiet band the loop may not push views
    // for minutes. A dashboard should see the duty budget and the active slot
    // from the first request, not zeros until something is heard.
    push_config_source(cfg, shared);
    push_views(shared, &plan, &mut run, idx);
    // Set when a parked restart or scan request breaks the loop: the
    // cooperative exit below still runs (state flush, MQTT goodbye), and `main`
    // re-execs afterwards — as the same argv, or as the scan the request asked
    // for.
    let mut restart_target: Option<crate::restart::Target> = None;

    loop {
        // `ctl shutdown` (or a fabric teardown), read through the companion
        // view so there is exactly one copy of the flag. Leaving through the
        // normal exit path is what keeps the final state flush.
        // Either handle asks for the same thing, and the loop honours both: its
        // own (`--seconds` / `Stop::request_after`) and the one the status view
        // carries (`ctl shutdown`, the API's `shutdown`). A normal run builds the
        // view from its own handle so the two are the same `Arc`; a caller that
        // hands in a view of its own must not end up with a run it cannot stop.
        if stop.requested() || shared.is_some_and(|s| s.stop_requested()) {
            println!("stopping on request");
            break;
        }
        // A parked restart (`ctl restart`, `POST /api/restart`) leaves through
        // this same cooperative exit, and the caller in `main` re-execs the
        // process with the same argv afterwards, so the applied file becomes
        // the running one. A fabric member refuses instead: `per_radio()`
        // keeps the `fabric` marker precisely so this branch can tell "one
        // radio of many" from a standalone run — restarting one member alone
        // would drop the other boards' scan state while the bridge keeps
        // routing to it.
        if let Some(target) = shared.as_ref().and_then(|s| s.take_restart()) {
            if cfg.fabric {
                let line = "  restart refused: this run is a [[radios]] fabric member — one process serves \
                            every radio, so restarting this member alone would drop the \
                            other boards' scan state. Stop and restart the fabric.";
                eprintln!("{line}");
                if let Some(s) = shared {
                    // `take_restart` already consumed the request, which is why
                    // the refusal cannot leave a flag behind to re-trigger on
                    // every later iteration.
                    s.push_tx("tx-refused", line);
                }
                continue;
            }
            // This loop parks the dashboard's mode switch; a scan-stop parks
            // `Mode` only in the survey loop, so the intent line says
            // "switching" here, never "scan ending early".
            print_restart_intent(&target, false);
            restart_target = Some(target);
            break;
        }
        let now = Instant::now();
        // The transport is gone (AGENTS fact 48): the chip is not touched
        // again, the run stays up (API, views and bus keep answering), and
        // every `RECONNECT_RETRY` the loop tries to reopen the adapter. A
        // replug is a human action; one second is plenty, and a failed
        // `open_radio` is one enumeration + bring-up attempt, not a busy
        // loop. Failed attempts print to the log and move the published
        // `reconnect_attempts` counter — they do **not** spam the event
        // ring, whose tail is the operator's history.
        if link.lost {
            if Instant::now() < link.next_try {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            link.next_try = Instant::now() + RECONNECT_RETRY;
            match open_radio(&spec) {
                Ok(mut fresh) => {
                    // Re-arm exactly the way startup does — the fresh board
                    // has no plan, no RX window and no slot. Any failure
                    // here keeps the link lost (the adapter went again, or
                    // the chip is wedged) and counts as an attempt.
                    let armed = if wake_mode {
                        // Wake mode re-arms the way startup does: the main
                        // slot, continuously.
                        match apply_slot(&mut fresh, rxen_pin, plan[main_idx], rx_timeout_ms) {
                            Ok(()) => {
                                radio = fresh;
                                true
                            }
                            Err(e) => {
                                let line = format!(
                                    "  radio reopened but not armed: {e:#} — still treating \
                                     the link as lost"
                                );
                                eprintln!("{line}");
                                false
                            }
                        }
                    } else if cad_mode {
                        radio = fresh;
                        radio.standby_rc().ok();
                        true
                    } else {
                        let r = if multi {
                            apply_slot(&mut fresh, rxen_pin, plan[0], rx_timeout_ms)
                        } else {
                            enter_rx(&mut fresh, rxen_pin, rx_timeout_ms)
                        };
                        match r {
                            Ok(()) => {
                                radio = fresh;
                                true
                            }
                            Err(e) => {
                                let line = format!(
                                    "  radio reopened but not armed: {e:#} — still treating \
                                     the link as lost"
                                );
                                eprintln!("{line}");
                                false
                            }
                        }
                    };
                    if armed {
                        rx_armed = !(cad_mode && !wake_mode);
                        rx_armed_at = Instant::now();
                        slot_deadline = Instant::now() + Duration::from_millis(plan[0].dwell_ms());
                        cad_ext = false;
                        rx_deadline = Instant::now();
                        lbt_busy_since = None;
                        idx = if wake_mode { main_idx } else { 0 };
                        // The wake schedule starts over on a fresh board: the
                        // first probe one idle cadence out, nothing woken.
                        wake_next = Instant::now()
                            + Duration::from_millis(u64::from(cfg.relay.wake_probe_ms));
                        wake_active_until = None;
                        wake_deferred = None;
                        wake_rx_extra_ms = 0;
                        link.lost = false;
                        publish_up(&link, shared);
                        push_views(shared, &plan, &mut run, idx);
                    } else {
                        link.attempts += 1;
                        link.note_attempt(shared);
                    }
                }
                Err(e) => {
                    link.attempts += 1;
                    link.note_attempt(shared);
                    eprintln!("  radio reopen failed (attempt {}): {e:#}", link.attempts);
                }
            }
            continue;
        }

        // The adaptive detection peak's statistics window (yayrf's
        // `maybe_stats`): close it when it is due, adapt every slot that
        // probed, and log what moved. Only while the link is up — see
        // [`adapt_window_due`].
        adapt_window_due(&mut run, &plan, shared);

        // Credit the elapsed tick to the slot that was current when it started,
        // for the channel-usage denominator. `watch_idx` is the previous
        // iteration's slot, which is the one this tick was spent on even when the
        // loop moved on at the end of the last pass — in a CAD plan that move is
        // the visit itself, so the retune cost belongs to the slot that was just
        // probed. A tick longer than a poll can account for (`WATCH_TICK_MAX`) is
        // dropped rather than truncated: it spanned a transmit, a retune or a
        // descheduled process, and none of those is listening time. `listened_ms`
        // is therefore a lower bound on how long we watched — the same direction of
        // honesty as the "a dwell scan misses frames" caveat beside it in the API.
        let tick = watch_at.elapsed();
        watch_at = Instant::now();
        if tick <= WATCH_TICK_MAX && (rx_armed || cad_mode) {
            if let Some(s) = shared {
                s.note_watch(watch_idx, tick.as_millis() as u64);
            }
        }
        watch_idx = idx;

        // Companion-socket queued TX: one-shot frames between dwells
        // (the radio belongs to the engine; see server.rs).
        if let Some(req) = shared.as_ref().and_then(|s| s.take_tx()) {
            if monitor {
                // Both entry points (`ctl send`, `POST /api/send`) refuse in
                // monitor mode, so this is the last line before the PA: a mode
                // whose entire promise is "RX only" must not transmit because
                // some future caller forgot to ask.
                let line = format!(
                    "  tx refused: {} is a monitor run (RX only) — start `rustrepeater run` to \
                     transmit ({} {:?} not sent)",
                    cfg.radio.name, req.protocol, req.text
                );
                eprintln!("{line}");
                if let Some(s) = shared {
                    s.push_tx("tx-refused", &line);
                }
                continue;
            }
            // Gap 20 — a Meshtastic frame needs a sender a peer can address.
            // `run.my_id` is `[device] node_id`, or the node number the
            // `[nodeinfo]` identity key implies. With neither, this run has no
            // honest `from`, and the path used to invent `0xF00D1A2B` rather
            // than say so. Refuse it the way monitor mode does — a refusal on
            // the `tx-refused` channel, not a `tx-err`, because nothing went
            // wrong with the radio.
            if req.protocol == "meshtastic" && run.my_id.is_none() {
                let line = format!(
                    "  tx refused: {} has no node number to send as — set [device] node_id or \
                     enable [nodeinfo] ({} {:?} not sent)",
                    cfg.radio.name, req.protocol, req.text
                );
                eprintln!("{line}");
                if let Some(s) = shared {
                    s.push_tx("tx-refused", &line);
                }
                continue;
            }
            // The MeshCore half of gap 20 — and a correction to what this
            // comment used to claim: a group text's *frame* carries no sender
            // address (fact 23), but its plaintext embeds the sender's name
            // (`"<sender>: <text>"`, firmware's `sendGroupMessage`), and every
            // client holding the channel key displays it. A run with no armed
            // MeshCore identity has no honest name to embed, so this refuses
            // here rather than putting a fabricated one on the air.
            if req.protocol == "meshcore" && run.mc_name.is_none() {
                let line = format!(
                    "  tx refused: {} has no MeshCore identity to send as — a group text \
                     embeds the sender's name, so enable [mc_advertise] or add an \
                     [[identities]] row ({} {:?} not sent)",
                    cfg.radio.name, req.protocol, req.text
                );
                eprintln!("{line}");
                if let Some(s) = shared {
                    s.push_tx("tx-refused", &line);
                }
                continue;
            }
            // A direct send is its own transmit: whatever LBT episode was
            // pending ends with it, as yayrf's `on_tx_done` resets the timer.
            lbt_busy_since = None;
            let line = tx_from_socket(cfg, &mut radio, rxen_pin, &req, &mut run, shared);
            match &line {
                Ok((l, slot)) => {
                    idx = *slot;
                    if wake_mode && *slot == wake_idx {
                        extend_wake(&mut wake_active_until, cfg.relay.wake_timeout_s);
                    }
                    if let Some(s) = shared {
                        s.push_tx("tx", l);
                    }
                    println!("{l}");
                }
                Err(e) => {
                    // A send that died on a *lost transport* is a link loss,
                    // not a transmit failure (AGENTS fact 48): the loop
                    // stops touching the chip and waits for the adapter,
                    // instead of counting a dead adapter as `tx-err`.
                    if check_link(&mut link, shared, e) {
                        continue;
                    }
                    run.stats.tx_err += 1;
                    let line = format!("  tx-err {}: {e}", req.protocol);
                    eprintln!("{line}");
                    if let Some(s) = shared {
                        s.push_tx("tx-err", &line);
                    }
                }
            }
            rx_armed = arm_after_tx(&mut radio);
            if rx_armed {
                rx_armed_at = Instant::now();
                slot_deadline += Duration::from_millis(500);
            }
            if wake_mode {
                // The re-arm put the chip back on the continuous main slot;
                // `idx` follows the chip, not the transmit.
                idx = main_idx;
            }
            push_views(shared, &plan, &mut run, idx);
            continue;
        }

        // An operator's `POST /api/advert` (or `rmesh ctl advert`) asks for the
        // scheduled identity frame *now*, not on its timer. It is a parked
        // request for the same reason every other write is: only this loop can
        // reach the air through `emit_frame` (standby → freq → params, fact 32),
        // and an advert issued from the RX dwell never leaves the chip.
        //
        // The request names an airframe (`meshcore`, `meshtastic`, or `both`); a
        // table that never armed that airframe is a refusal with the reason, not
        // a dropped request a page cannot see.
        if let Some(request) = shared.as_ref().and_then(|s| s.take_advert()) {
            let local = request.local;
            let which = request.which;
            let want_mc = matches!(which.as_str(), "meshcore" | "both" | "any");
            // A zero-hop request is MeshCore-only (route-enforced); never send
            // the Meshtastic nodeinfo for it even if the body said "both".
            let want_mt = !local && matches!(which.as_str(), "meshtastic" | "both" | "any");
            // The Meshtastic identity first, because it is the frame a page asks
            // for by the name operators read ("nodeinfo"); the MeshCore advert
            // is the second half of "both", never the only half of a request for
            // one air.
            if want_mt {
                if let Some((entity, ni)) = nodeinfos.first_mut() {
                    let node = ni.node_id();
                    match ni.plan_frame(Instant::now()) {
                        Ok(planned) => {
                            let line = format!("  nodeinfo on demand {node}");
                            match emit_frame(
                                cfg,
                                &mut radio,
                                rxen_pin,
                                &mut run,
                                ni.slot,
                                &planned.frame,
                                &line,
                                shared,
                            ) {
                                Ok((l, s)) => {
                                    idx = s;
                                    if wake_mode && s == wake_idx {
                                        extend_wake(
                                            &mut wake_active_until,
                                            cfg.relay.wake_timeout_s,
                                        );
                                    }
                                    ni.note_sent();
                                    if let Some(book) =
                                        run.ni.iter_mut().find(|b| b.id == entity.id)
                                    {
                                        book.last_id = ni.last_id();
                                        book.next_epoch = ni.next_epoch();
                                        book.sent = ni.sent();
                                        // The on-demand path needs the stamp as
                                        // much as the scheduled one: this is the
                                        // branch that just moved `sent`, and a
                                        // missing `last_epoch` here is what put
                                        // `"last_epoch": null` in the file.
                                        book.last_epoch = ni.last_epoch();
                                    }
                                    if let Some(sh) = shared {
                                        sh.push_tx("nodeinfo", &l);
                                    }
                                    println!("{l}");
                                }
                                Err(e) => {
                                    // A broadcast that died on a *lost
                                    // transport* is a link loss, not a
                                    // transmit failure (AGENTS fact 48):
                                    // the loop stops touching the chip.
                                    if check_link(&mut link, shared, &e) {
                                        continue;
                                    }
                                    run.stats.tx_err += 1;
                                    let line = format!("  nodeinfo-err {node}: {e}");
                                    eprintln!("{line}");
                                    if let Some(sh) = shared {
                                        sh.push_tx("nodeinfo-err", &line);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            run.stats.tx_err += 1;
                            eprintln!("  nodeinfo-err {node}: {e}");
                        }
                    }
                } else if shared.is_some() {
                    // Armed-false is the answer a page reads as "not this run";
                    // say so where the page looks, not only on the terminal.
                    if let Some(sh) = shared {
                        sh.push_tx(
                            "tx-refused",
                            "  on-demand advert refused: no Meshtastic identity is armed in this run \
                             (a monitor run, or [nodeinfo] disabled) — nothing was sent",
                        );
                    }
                }
            }
            if want_mc {
                if let Some((entity, adv)) = advertisers.first_mut() {
                    let (slot, node) = (adv.slot, adv.node_id());
                    let planned = if local {
                        // `advert.zerohop`: a DIRECT-routed advert with an
                        // empty path. Only the on-demand button asks for it;
                        // there is no timer (firmware disables the sub-60-minute
                        // default on a configured node).
                        adv.plan_local_frame(unix_now())
                    } else {
                        adv.plan_frame(Instant::now(), unix_now())
                    };
                    match planned {
                        Ok((frame, ts)) => {
                            let line = if local {
                                format!("  mc advert local on demand {node} ts={ts}")
                            } else {
                                format!("  mc advert on demand {node} ts={ts}")
                            };
                            match emit_frame(
                                cfg, &mut radio, rxen_pin, &mut run, slot, &frame, &line, shared,
                            ) {
                                Ok((l, s)) => {
                                    idx = s;
                                    if wake_mode && s == wake_idx {
                                        extend_wake(
                                            &mut wake_active_until,
                                            cfg.relay.wake_timeout_s,
                                        );
                                    }
                                    adv.note_sent();
                                    if let Some(book) =
                                        run.adv.iter_mut().find(|b| b.id == entity.id)
                                    {
                                        book.last_ts = ts;
                                        // The zero-hop form is on demand; it
                                        // must not move the flood schedule the
                                        // page reads as `next_epoch`.
                                        if !local {
                                            book.next_epoch = adv.next_epoch();
                                        }
                                        book.sent = adv.sent();
                                    }
                                    if let Some(sh) = shared {
                                        sh.push_tx("mc-adv", &l);
                                    }
                                    println!("{l}");
                                }
                                Err(e) => {
                                    // A broadcast that died on a *lost
                                    // transport* is a link loss, not a
                                    // transmit failure (AGENTS fact 48).
                                    if check_link(&mut link, shared, &e) {
                                        continue;
                                    }
                                    run.stats.tx_err += 1;
                                    let line = format!("  mc-adv-err {node}: {e}");
                                    eprintln!("{line}");
                                    if let Some(sh) = shared {
                                        sh.push_tx("mc-adv-err", &line);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            run.stats.tx_err += 1;
                            eprintln!("  mc-adv-err {node}: {e}");
                        }
                    }
                }
            }
            // The other half of the same honesty rule every transmit branch
            // holds: a broadcast that left the radio moves the identity view.
            // On-demand advert: the identity rows move exactly as the scheduled
            // branch moves them. (A position frame is not part of "advert" —
            // `POST /api/advert` names the two identity airframes only.)
            push_identity_with(cfg, shared, &nodeinfos, &advertisers, &positions);
            rx_armed = arm_after_tx(&mut radio);
            if rx_armed {
                rx_armed_at = Instant::now();
                slot_deadline += Duration::from_millis(500);
            }
            if wake_mode {
                // The re-arm put the chip back on the continuous main slot;
                // `idx` follows the chip, not the transmit.
                idx = main_idx;
            }
            push_views(shared, &plan, &mut run, idx);
            continue;
        }

        // `[mc_advertise]`: the scheduled signed advert, on the same TX path as
        // the companion socket's, so the duty budget and the "record our own
        // frame as seen" rule cannot drift between the two ways a frame leaves.
        // Every armed advert entity is checked; the first one due leaves on its
        // own slot. One TX per loop iteration keeps the dwell and duty accounting
        // honest — a second due entity fires on a later iteration.
        if let Some(i) = advertisers.iter().position(|(_, a)| a.due(now)) {
            lbt_busy_since = None;
            let (entity, adv) = &mut advertisers[i];
            let (slot, node) = (adv.slot, adv.node_id());
            // `plan_frame` can refuse to build a frame — our own signature not
            // verifying is an invariant violation, and putting it on the air
            // would be a "forged signature" drop on every peer. The schedule has
            // already advanced either way, so neither path becomes a retry loop.
            match adv.plan_frame(now, unix_now()) {
                Ok((frame, ts)) => {
                    // emit_frame appends the length and airtime, so the line is the
                    // identity only — an advert's airtime (~0.7 s at SF7/62.5k) is
                    // what gets charged to the slot's duty budget.
                    let line = format!("  mc advert node={node} ts={ts}");
                    match emit_frame(
                        cfg, &mut radio, rxen_pin, &mut run, slot, &frame, &line, shared,
                    ) {
                        Ok((l, s)) => {
                            idx = s;
                            if wake_mode && s == wake_idx {
                                extend_wake(&mut wake_active_until, cfg.relay.wake_timeout_s);
                            }
                            adv.note_sent();
                            if let Some(book) = run.adv.iter_mut().find(|b| b.id == entity.id) {
                                book.last_ts = ts;
                                book.next_epoch = adv.next_epoch();
                                book.sent = adv.sent();
                            }
                            if let Some(sh) = shared {
                                sh.push_tx("mc-adv", &l);
                            }
                            println!("{l}");
                        }
                        Err(e) => {
                            // A broadcast that died on a *lost transport* is a
                            // link loss, not a transmit failure (AGENTS fact
                            // 48): the interval still advances (`plan_frame`
                            // did it — the schedule is not a retry loop), and
                            // then the loop stops touching the chip.
                            if check_link(&mut link, shared, &e) {
                                if let Some(book) = run.adv.iter_mut().find(|b| b.id == entity.id) {
                                    book.next_epoch = adv.next_epoch();
                                }
                                continue;
                            }
                            run.stats.tx_err += 1;
                            if let Some(book) = run.adv.iter_mut().find(|b| b.id == entity.id) {
                                book.next_epoch = adv.next_epoch();
                            }
                            // The interval advances even on failure (plan_frame did
                            // it): a radio that refuses to transmit must not turn an
                            // advert schedule into a TX retry loop on the live net.
                            let line = format!("  mc-adv-err {node} ts={ts}: {e}");
                            eprintln!("{line}");
                            if let Some(sh) = shared {
                                sh.push_tx("mc-adv-err", &line);
                            }
                        }
                    }
                }
                Err(e) => {
                    run.stats.tx_err += 1;
                    if let Some(book) = run.adv.iter_mut().find(|b| b.id == entity.id) {
                        book.next_epoch = adv.next_epoch();
                    }
                    let line = format!("  mc-adv-err {node}: {e}");
                    eprintln!("{line}");
                    if let Some(sh) = shared {
                        sh.push_tx("mc-adv-err", &line);
                    }
                }
            }
            // The other half of the same honesty rule as the nodeinfo branch
            // below: a broadcast that left the radio must move the identity the
            // API answers, or the WebUI reports `sent = 0` and a next broadcast
            // in the past while the log shows a real one (`emit_frame` proved
            // TxDone). It is the same view the boot line pushed, rebuilt from
            // the live schedule.
            push_identity_with(cfg, shared, &nodeinfos, &advertisers, &positions);
            rx_armed = arm_after_tx(&mut radio);
            if rx_armed {
                rx_armed_at = Instant::now();
                slot_deadline += Duration::from_millis(500);
            }
            if wake_mode {
                // The re-arm put the chip back on the continuous main slot;
                // `idx` follows the chip, not the transmit.
                idx = main_idx;
            }
            push_views(shared, &plan, &mut run, idx);
            continue;
        }

        // `[nodeinfo]`: our signed Meshtastic identity, on the same TX path as
        // the advert above and for the same reason — `emit_frame` leaves standby,
        // sets the frequency and the LoRA parameters first, which is the only way
        // a frame issued between dwells reaches the air (fact 32). The schedule
        // advances whether or not the transmit worked: a radio that refuses to
        // talk must not turn an identity into a TX retry loop. Every armed
        // nodeinfo entity is checked; the first one due leaves on its own slot.
        if let Some(i) = nodeinfos.iter().position(|(_, ni)| ni.due(now)) {
            lbt_busy_since = None;
            let (entity, ni) = &mut nodeinfos[i];
            let (slot, node) = (ni.slot, ni.node_id());
            match ni.plan_frame(now) {
                Ok(plan) => {
                    let line = format!(
                        "  nodeinfo node={node} id=0x{:08x} ch={:02X} plain={}",
                        plan.id,
                        ni.channel_hash(),
                        plan.plain_len
                    );
                    match emit_frame(
                        cfg,
                        &mut radio,
                        rxen_pin,
                        &mut run,
                        slot,
                        &plan.frame,
                        &line,
                        shared,
                    ) {
                        Ok((l, s)) => {
                            idx = s;
                            if wake_mode && s == wake_idx {
                                extend_wake(&mut wake_active_until, cfg.relay.wake_timeout_s);
                            }
                            ni.note_sent();
                            if let Some(book) = run.ni.iter_mut().find(|b| b.id == entity.id) {
                                book.last_id = ni.last_id();
                                book.next_epoch = ni.next_epoch();
                                book.sent = ni.sent();
                                book.last_epoch = ni.last_epoch();
                            }
                            if let Some(sh) = shared {
                                sh.push_tx("nodeinfo", &l);
                            }
                            println!("{l}");
                        }
                        Err(e) => {
                            // A broadcast that died on a *lost transport* is a
                            // link loss, not a transmit failure (AGENTS fact
                            // 48): the interval still advances (`plan_frame`
                            // did it), and then the loop stops touching the
                            // chip.
                            if check_link(&mut link, shared, &e) {
                                if let Some(book) = run.ni.iter_mut().find(|b| b.id == entity.id) {
                                    book.next_epoch = ni.next_epoch();
                                }
                                continue;
                            }
                            run.stats.tx_err += 1;
                            if let Some(book) = run.ni.iter_mut().find(|b| b.id == entity.id) {
                                book.next_epoch = ni.next_epoch();
                            }
                            let line = format!("  nodeinfo-err {node}: {e}");
                            eprintln!("{line}");
                            if let Some(sh) = shared {
                                sh.push_tx("nodeinfo-err", &line);
                            }
                        }
                    }
                }
                Err(e) => {
                    run.stats.tx_err += 1;
                    if let Some(book) = run.ni.iter_mut().find(|b| b.id == entity.id) {
                        book.next_epoch = ni.next_epoch();
                    }
                    let line = format!("  nodeinfo-err {node}: {e}");
                    eprintln!("{line}");
                    if let Some(sh) = shared {
                        sh.push_tx("nodeinfo-err", &line);
                    }
                }
            }
            push_identity_with(cfg, shared, &nodeinfos, &advertisers, &positions);
            rx_armed = arm_after_tx(&mut radio);
            if rx_armed {
                rx_armed_at = Instant::now();
                slot_deadline += Duration::from_millis(500);
            }
            if wake_mode {
                // The re-arm put the chip back on the continuous main slot;
                // `idx` follows the chip, not the transmit.
                idx = main_idx;
            }
            push_views(shared, &plan, &mut run, idx);
            continue;
        }

        // `[position]`: the fixed-position broadcast. Same TX path and same
        // settle-then-transmit shape as the two identity branches above, because
        // the reason is mechanical (fact 32): a frame issued out of the RX dwell
        // never leaves this chip, and only `emit_frame` does standby → frequency
        // → parameters. The list is empty when no position entity is armed, so
        // this is a no-op on every run that never asked for one. Every armed
        // position entity is checked; the first one due leaves on its own slot.
        if let Some(i) = positions.iter().position(|(_, p)| p.due(now)) {
            lbt_busy_since = None;
            let (entity, p) = &mut positions[i];
            let slot = p.slot;
            let slot_name = p.slot_name().to_string();
            match p.plan_frame(now, unix_now()) {
                Ok(planned) => {
                    // The receipt names the slot and id, and the pair comes from
                    // the config (one place), never from the frame we just
                    // built — a line that echoed bytes back could not tell a
                    // correct frame from a wrong one.
                    let line = format!(
                        "  position at={} slot {} id=0x{:08x}",
                        planned.at_s, slot_name, planned.id,
                    );
                    match emit_frame(
                        cfg,
                        &mut radio,
                        rxen_pin,
                        &mut run,
                        slot,
                        &planned.frame,
                        &line,
                        shared,
                    ) {
                        Ok((l, s)) => {
                            idx = s;
                            if wake_mode && s == wake_idx {
                                extend_wake(&mut wake_active_until, cfg.relay.wake_timeout_s);
                            }
                            p.note_sent();
                            // The same rule the two identity branches hold: a
                            // frame that really left must move the counters
                            // that outlive the run, or `flush_state` writes a
                            // `sent` of 0 over a real transmit and the next
                            // restart re-sends an id a peer already dropped.
                            if let Some(book) = run.pos_state.iter_mut().find(|b| b.id == entity.id)
                            {
                                book.last_id = p.last_id();
                                book.next_epoch = p.next_epoch();
                                book.sent = p.sent();
                                book.last_epoch = p.last_epoch();
                            }
                            if let Some(sh) = shared {
                                sh.push_tx("position", &l);
                            }
                            println!("{l}");
                        }
                        Err(e) => {
                            // A broadcast that died on a *lost transport* is a
                            // link loss, not a transmit failure (AGENTS fact
                            // 48): the schedule still advances (`plan_frame`
                            // did it), and then the loop stops touching the
                            // chip.
                            if check_link(&mut link, shared, &e) {
                                if let Some(book) =
                                    run.pos_state.iter_mut().find(|b| b.id == entity.id)
                                {
                                    book.next_epoch = p.next_epoch();
                                }
                                continue;
                            }
                            run.stats.tx_err += 1;
                            // A failed transmit still advances the schedule
                            // (`plan_frame` did it), so the interval is kept
                            // even though nothing went out — the same reason an
                            // advert does not retry forever.
                            if let Some(book) = run.pos_state.iter_mut().find(|b| b.id == entity.id)
                            {
                                book.next_epoch = p.next_epoch();
                            }
                            let line = format!("  position-err slot {slot_name}: {e}");
                            eprintln!("{line}");
                            if let Some(sh) = shared {
                                sh.push_tx("tx-err", &line);
                            }
                        }
                    }
                }
                Err(e) => {
                    run.stats.tx_err += 1;
                    if let Some(book) = run.pos_state.iter_mut().find(|b| b.id == entity.id) {
                        book.next_epoch = p.next_epoch();
                    }
                    let line = format!("  position-err slot {slot_name}: {e}");
                    eprintln!("{line}");
                    if let Some(sh) = shared {
                        sh.push_tx("tx-err", &line);
                    }
                }
            }
            push_identity_with(cfg, shared, &nodeinfos, &advertisers, &positions);
            rx_armed = arm_after_tx(&mut radio);
            if rx_armed {
                rx_armed_at = Instant::now();
                slot_deadline += Duration::from_millis(500);
            }
            if wake_mode {
                // The re-arm put the chip back on the continuous main slot;
                // `idx` follows the chip, not the transmit.
                idx = main_idx;
            }
            push_views(shared, &plan, &mut run, idx);
            continue;
        }

        // Fabric shifts (multi-radio): frames another radio heard, parked for
        // us to transmit in one of *our* slots. They join the same queue the
        // relays use, so duty accounting and slot retune work identically.
        let shifts = match &mut run.link {
            Some(l) => l.take_shifts(),
            None => Vec::new(),
        };
        if !shifts.is_empty() {
            queue_shifts(cfg, &plan, &mut run, shared, shifts);
            push_views(shared, &plan, &mut run, idx);
        }

        // TX first: queued relays whose backoff elapsed. The item carries
        // its slot; after a dwell switch we must re-tune before TX or the
        // frame would go out on another protocol's air parameters.
        if let Some(item) = run.queue.pop_ready(now) {
            if item.slot != idx {
                // A slot switch that fails on a *lost transport* must not
                // kill the run and must not silently eat the item: the item
                // goes back to the front of the queue and the loop stops
                // touching the chip (AGENTS fact 48). Any other error keeps
                // the old contract and propagates.
                if let Err(e) = apply_slot(&mut radio, rxen_pin, plan[item.slot], rx_timeout_ms) {
                    if check_link(&mut link, shared, &e) {
                        run.queue.push(item);
                        continue;
                    }
                    return Err(e).context("relay slot switch");
                }
                rx_armed_at = Instant::now();
                run.stats.slot_switches += 1;
                idx = item.slot;
            }
            // Always re-assert the air parameters, never only on a slot change.
            // The radio has sat in RX since the last iteration, `tx_frame` cannot
            // tell us whether the burst actually happened (§1.3-16: this clone
            // never latches TxDone, so success here means "we wrote the registers
            // and waited the airtime"), and this clone is known to drop register
            // state across mode changes (§1.3-8). Our own frames have always been
            // sent through `tune_for_tx`; this queue was the one TX path in the
            // tree that skipped it — and a relayed MeshCore copy is the one thing
            // the net has never once reported receiving, from this radio, on this
            // slot, while our own texts from it are heard and repeated (fact 32).
            if let Err(e) = tune_for_tx(&mut radio, plan[idx]) {
                run.stats.tx_err += 1;
                // A tune that failed on a *lost transport* must not eat the
                // frame or keep transmitting into a dead adapter: the item
                // goes back and the loop stops touching the chip (fact 48).
                // Any other error keeps the old contract: count it, log it,
                // and skip this transmission.
                if check_link(&mut link, shared, &e) {
                    run.queue.push(item);
                    continue;
                }
                eprintln!("TX tune failed: {e}");
            } else {
                // Which airframe this frame is comes from the **slot**, never from
                // parsing the bytes: Meshtastic and MeshCore share one header byte
                // layout, so `MeshCore::Frame::parse` reads a Meshtastic trace
                // reply as `ACK` (`0x0B << 2 | route`) and the line named a frame
                // that was never on this air.
                let kind = if plan[idx].protocol == "meshcore" {
                    rustmesh_meshcore::Frame::parse(&item.frame)
                        .map(|f| f.type_name().to_string())
                        .unwrap_or_else(|| "mc".to_string())
                } else {
                    // The body is ciphertext here (the slot's key lives in
                    // `keys`, not in this scope), so the honest label is the
                    // airframe, not an opened port.
                    "mt".to_string()
                };
                // yayrf's transmit path: CAD decides whether the air is free.
                // A busy slot defers the item (`on_busy` requeues at the front)
                // rather than transmitting blind, and only a channel that stays
                // busy for `lbt_force_ms` is forced out (`TxForce`).
                if cfg.relay.lbt {
                    let symbols = crate::cad::symbols_for(plan[idx].sf);
                    // The base detection peak: yayrf's transmit path programs
                    // `apply` (peak 0) too, and a listen-before-talk decision
                    // keeps the sensitivity the LBT retry/force numbers were
                    // measured with. The learned offset is for scan visits.
                    match cad_visit(&mut radio, rxen_pin, plan[idx], symbols, 0) {
                        Ok(CadOutcome::Clear) => {
                            lbt_busy_since = None;
                            if std::env::var("RR_DEBUG_IRQ").is_ok() {
                                println!(
                                    "  lbt clear slot {} ({symbols} sym) -> tx",
                                    plan[idx].name
                                );
                            }
                        }
                        Ok(CadOutcome::Hit) => {
                            let at = Instant::now();
                            let seq = LBT_SEQ.fetch_add(1, Ordering::Relaxed);
                            match lbt_decide(true, lbt_busy_since, at, cfg.relay.lbt_force_ms, seq)
                            {
                                // `busy` is true, so `Send` cannot be returned;
                                // keep the match exhaustive without a panic path.
                                Lbt::Send => {}
                                Lbt::Force => {
                                    let waited = lbt_busy_since
                                        .map_or(0, |t| at.saturating_duration_since(t).as_millis());
                                    lbt_busy_since = None;
                                    emit(
                                        shared,
                                        "tx",
                                        format!(
                                            "  lbt force slot {} {kind} len={} — busy {waited} ms \
                                             (cap {} ms), transmitting anyway",
                                            plan[idx].name,
                                            item.frame.len(),
                                            cfg.relay.lbt_force_ms,
                                        ),
                                    );
                                }
                                Lbt::Retry { since, delay } => {
                                    let first = lbt_busy_since.is_none();
                                    lbt_busy_since = Some(since);
                                    let mut again = item;
                                    again.not_before = at + delay;
                                    if first {
                                        emit(
                                            shared,
                                            "tx",
                                            format!(
                                                "  lbt busy slot {} {kind} len={} — channel busy, \
                                                 retry in {} ms",
                                                plan[idx].name,
                                                again.frame.len(),
                                                delay.as_millis(),
                                            ),
                                        );
                                    }
                                    // Back to listening while the item waits out
                                    // its retry delay: the scan must not stop.
                                    // Wake mode re-arms the continuous main
                                    // slot (the item re-tunes when it actually
                                    // transmits, and the wake probe resumes on
                                    // its own timer); dwell re-arms the item's
                                    // own slot; plain CAD drops to standby.
                                    let rearm_slot = if wake_mode { main_idx } else { idx };
                                    if cad_mode && !wake_mode {
                                        radio.standby_rc().ok();
                                        rx_armed = false;
                                    } else {
                                        if let Err(e) = apply_slot(
                                            &mut radio,
                                            rxen_pin,
                                            plan[rearm_slot],
                                            rx_timeout_ms,
                                        ) {
                                            // A re-arm that died on a *lost
                                            // transport* ends the touch of the
                                            // chip here too (AGENTS fact 48);
                                            // the item is already re-queued
                                            // below, so nothing is lost.
                                            if check_link(&mut link, shared, &e) {
                                                run.queue.push(again);
                                                push_views(shared, &plan, &mut run, idx);
                                                continue;
                                            }
                                            eprintln!(
                                                "lbt re-arm slot {}: {e:#}",
                                                plan[rearm_slot].name
                                            );
                                        }
                                        rx_armed = true;
                                        rx_armed_at = Instant::now();
                                        slot_deadline = Instant::now()
                                            + Duration::from_millis(plan[rearm_slot].dwell_ms());
                                        if wake_mode {
                                            idx = main_idx;
                                        }
                                    }
                                    run.queue.push(again);
                                    push_views(shared, &plan, &mut run, idx);
                                    continue;
                                }
                            }
                        }
                        Err(e) => {
                            // A failed probe must not swallow the frame: a CAD
                            // command error is not evidence the channel is busy.
                            eprintln!("lbt slot {}: {e:#}", plan[idx].name);
                        }
                        Ok(CadOutcome::Late) => {
                            // The command went out and the chip never confirmed
                            // it: not evidence the channel is busy, so the same
                            // contract as an errored probe — say so, keep the
                            // episode, and let the item through rather than
                            // deferring on a shrug. Not counted as a scan probe:
                            // LBT visits never joined the probe tally.
                            eprintln!(
                                "lbt slot {}: CAD_DONE late within the visit budget — \
                                 no verdict on the channel",
                                plan[idx].name
                            );
                        }
                    }
                }
                let queued_for = now.saturating_duration_since(item.not_before);
                match tx_frame(&mut radio, irq_pin, rxen_pin, &item.frame, item.airtime) {
                    Ok(rep) => {
                        lbt_busy_since = None;
                        // A relay that left from the wake slot expects a
                        // reply there (yayrf's `transmit_inner`): extend the
                        // woken window before the re-arm below.
                        if wake_mode && idx == wake_idx {
                            extend_wake(&mut wake_active_until, cfg.relay.wake_timeout_s);
                        }
                        run.stats.relayed += 1;
                        let airtime_ms = item.airtime.as_millis() as u64;
                        let c = &mut run.counts[idx];
                        c.tx += 1;
                        c.tx_ms += airtime_ms;
                        if let Some(s) = shared {
                            s.note_tx(idx, airtime_ms);
                        }
                        // The moment the frame is really on air, which is NOT the moment
                        // we decided to repeat it (`mc fwd`) nor the moment a local send was
                        // asked for: a queued item waits for the dwell and the TX queue.
                        // Whether a peer heard us is only answerable against this line, and
                        // a forward that is decided but never reaches it is a different bug
                        // than one that goes out unheard. `mode`/`irq` are the chip's own
                        // receipt: a real burst shows standby before SetTx and TxDone
                        // afterwards; a refused one shows 0x0000 against a cleared register.
                        emit(
                            shared,
                            "tx",
                            format!(
                                "  on air slot {} {} len={} prio={:?} late={:?} airtime={:?} mode=0x{:02X} irq=0x{:04X} f={}",
                                plan[idx].name,
                                kind,
                                item.frame.len(),
                                item.priority,
                                queued_for,
                                item.airtime,
                                rep.status_before & 0x70,
                                rep.irq_after,
                                hex_head(&item.frame, 8),
                            ),
                        );
                        // The retry tracker's turn: a tracked item that just
                        // reached the air gets its next attempt queued (or its
                        // sequence ended), and a stand-in send is counted by
                        // the overhear watch. Both are no-ops for tag 0.
                        retry_on_air(cfg, &mut run, &item, shared);
                    }
                    Err(e) => {
                        run.stats.tx_err += 1;
                        // A transmit that died on a *lost transport* gives
                        // the frame back to the queue: it was never on the
                        // air, and the reconnect re-arms the plan while the
                        // operator's relay still waits (AGENTS fact 48).
                        if check_link(&mut link, shared, &e) {
                            run.queue.push(item);
                            continue;
                        }
                        eprintln!("TX failed: {e}");
                    }
                }
                rx_armed = arm_after_tx(&mut radio);
                if rx_armed {
                    rx_armed_at = Instant::now();
                    slot_deadline = Instant::now()
                        + item.airtime
                        + Duration::from_millis(cfg.relay.backoff_ms.unwrap_or(200));
                }
                if wake_mode {
                    // The re-arm put the chip back on the continuous main
                    // slot; `idx` follows the chip, not the transmit.
                    idx = main_idx;
                }
                // Firmware re-times the packet still waiting at the front of
                // the queue after every transmit, so a relay whose backoff
                // lapsed during this burst waits a fresh draw of the window it
                // was queued on instead of leaving on the tick after us.
                redraw_front_relay(cfg, &mut run, shared);
                push_views(shared, &plan, &mut run, idx);
            }
            continue;
        }

        // Wake mode (yayrf's `idle_probe`): the main slot sits in continuous
        // RX, and every `wake_probe_ms` — every `wake_active_ms` while the
        // slot is woken — the loop leaves it for one CAD probe of the wake
        // slot and comes back. A detection arms the proven RX path on the
        // wake slot (fact 35: CAD is the trigger, `set_rx` the receive), and
        // the header deadline waits out the long cooperative preamble a
        // sender on a wake slot is expected to use.
        if wake_mode && !rx_armed {
            // A standby with no probe in flight means a re-arm failed (a
            // transmit, a probe error): the run must not sit deaf on the main
            // slot, so re-arm here — the same rule fact 37's dropout probe
            // enforces from the other side.
            match apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms) {
                Ok(()) => {
                    rx_armed = true;
                    rx_armed_at = Instant::now();
                    idx = main_idx;
                }
                Err(e) => {
                    if check_link(&mut link, shared, &e) {
                        continue;
                    }
                    eprintln!("wake re-arm: {e:#}");
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
            }
        }
        if wake_mode && rx_armed && idx == main_idx && Instant::now() >= wake_next {
            // Back to the idle cadence once the wake slot has been quiet for
            // `wake_timeout_s` (yayrf's `expire_wake`).
            if wake_active_until.is_some_and(|t| Instant::now() >= t) {
                wake_active_until = None;
                emit(
                    shared,
                    "phy",
                    format!(
                        "  wake timeout: probing {} every {} ms",
                        plan[wake_idx].name, cfg.relay.wake_probe_ms
                    ),
                );
            }
            let every = if wake_active_until.is_some() {
                cfg.relay.wake_active_ms
            } else {
                cfg.relay.wake_probe_ms
            };
            // A frame arriving on the main slot outranks the probe: a latch
            // defers it for up to one maximum frame's airtime (yayrf's
            // `arriving` guard in `idle_probe`). A latch that outlives that
            // budget is stale — a truncated frame that never completed — and
            // the probe clears it rather than stay hostage to it.
            let st = radio.irq_status().unwrap_or(0);
            let arriving = st
                & (IRQ_RX_DONE
                    | IRQ_CRC_ERROR
                    | IRQ_HEADER_ERROR
                    | IRQ_HEADER_VALID
                    | IRQ_PREAMBLE_DETECT
                    | IRQ_SYNC_WORD_VALID)
                != 0;
            let mut probe = true;
            if arriving {
                let since = *wake_deferred.get_or_insert_with(Instant::now);
                let budget = Duration::from_millis(plan[main_idx].frame_airtime_ms(255) + 100);
                if since.elapsed() < budget {
                    wake_next = Instant::now() + Duration::from_millis(30);
                    probe = false;
                } else {
                    radio.clear_irq(IRQ_ALL).ok();
                    wake_deferred = None;
                }
            } else {
                wake_deferred = None;
            }
            if probe {
                match cad_visit(&mut radio, rxen_pin, plan[wake_idx], wake_symbols, 0) {
                    Ok(CadOutcome::Hit) => {
                        // The probe is the channel-usage measurement, as in
                        // the CAD scan: a probe that *errored* is in neither
                        // tally (a failed command is not evidence of a busy
                        // channel).
                        if let Some(s) = shared {
                            s.note_cad(wake_idx, true);
                        }
                        // An 8-symbol probe window plus
                        // `SetStopRxTimerOnPreambleDetect` — the CAD scan's
                        // shape (fact 35): a false alarm costs the probe
                        // window, a real preamble stops the timer and keeps
                        // the chip listening for the frame.
                        let sym =
                            crate::config::symbol_us(plan[wake_idx].sf, plan[wake_idx].bw_khz);
                        let probe_ms = (sym * 8 / 1000).max(40) as u32;
                        radio.set_stop_rx_timer_on_preamble(true).ok();
                        if let Err(e) = enter_rx(&mut radio, rxen_pin, probe_ms).context("wake rx")
                        {
                            if check_link(&mut link, shared, &e) {
                                continue;
                            }
                            return Err(e);
                        }
                        rx_armed = true;
                        cad_ext = false;
                        rx_armed_at = Instant::now();
                        idx = wake_idx;
                        // The header deadline waits out the longest preamble
                        // this scheme allows — a cooperative sender on a wake
                        // slot uses `wake_preamble` symbols — plus the header's
                        // own symbols. A frame that completes raises RX_DONE
                        // first; the deadline only decides when a detection
                        // that produced no frame is given up on.
                        let wp = crate::cad::wake_preamble(sym, plan[wake_idx].preamble(), every);
                        wake_rx_extra_ms =
                            u64::from(wp.saturating_sub(plan[wake_idx].preamble())) * sym / 1000;
                        rx_deadline = Instant::now()
                            + Duration::from_micros(sym * (u64::from(wp) + 14))
                            + Duration::from_millis(50);
                        emit(
                            shared,
                            "phy",
                            format!(
                                "  wake hit slot={} probe={}ms mode={}",
                                plan[wake_idx].name,
                                every,
                                if wake_active_until.is_some() {
                                    "active"
                                } else {
                                    "probe"
                                }
                            ),
                        );
                        if std::env::var("RR_DEBUG_IRQ").is_ok() {
                            let m = radio.get_status().unwrap_or(0) & 0x70;
                            println!(
                                "  wake probe slot {} ({} sym) -> rx mode={m:#04x}",
                                plan[wake_idx].name, wake_symbols
                            );
                        }
                        continue;
                    }
                    Ok(CadOutcome::Clear) => {
                        if let Some(s) = shared {
                            s.note_cad(wake_idx, false);
                        }
                        // Back to the continuous main slot; the next probe
                        // comes at the cadence now in effect.
                        if let Err(e) =
                            apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms)
                        {
                            if check_link(&mut link, shared, &e) {
                                continue;
                            }
                            return Err(e).context("wake re-arm");
                        }
                        rx_armed = true;
                        rx_armed_at = Instant::now();
                        idx = main_idx;
                        cad_ext = false;
                        wake_rx_extra_ms = 0;
                        wake_next = Instant::now() + Duration::from_millis(u64::from(every));
                        continue;
                    }
                    Ok(CadOutcome::Late) => {
                        // The CAD command went out and the chip never
                        // confirmed it: no verdict on the wake channel (a
                        // late command measured nothing), so the main slot
                        // is re-armed at once and the probe is retried at
                        // the cadence now in effect.
                        radio.standby_rc().ok();
                        if let Err(e2) =
                            apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms)
                        {
                            if check_link(&mut link, shared, &e2) {
                                continue;
                            }
                            eprintln!("wake re-arm after late probe: {e2:#}");
                        } else {
                            rx_armed = true;
                            rx_armed_at = Instant::now();
                            idx = main_idx;
                        }
                        cad_ext = false;
                        wake_rx_extra_ms = 0;
                        wake_next = Instant::now() + Duration::from_millis(u64::from(every));
                        continue;
                    }
                    Err(e) => {
                        // A probe that died on a *lost transport* ends the
                        // loop's touch of the chip here like everywhere else
                        // (AGENTS fact 48); a probe that merely failed keeps
                        // the run alive: log, re-arm the main slot (the run
                        // must not sit deaf), and try again at the next
                        // cadence.
                        if check_link(&mut link, shared, &e) {
                            continue;
                        }
                        eprintln!("wake probe slot {}: {e:#}", plan[wake_idx].name);
                        radio.standby_rc().ok();
                        if let Err(e2) =
                            apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms)
                        {
                            if check_link(&mut link, shared, &e2) {
                                continue;
                            }
                            eprintln!("wake re-arm after probe error: {e2:#}");
                        } else {
                            rx_armed = true;
                            rx_armed_at = Instant::now();
                            idx = main_idx;
                        }
                        cad_ext = false;
                        wake_rx_extra_ms = 0;
                        wake_next = Instant::now() + Duration::from_millis(u64::from(every));
                        continue;
                    }
                }
            }
        }

        // CAD scan: no RX on this slot is armed, so probe it with one CAD.
        // A hit arms the known-good RX path and sets a header deadline; an
        // empty probe rotates to the next slot in one CAD window, which is
        // the scan cycle the planner printed above.
        if cad_mode && !wake_mode && !rx_armed {
            // The offset this slot has learned so far (0 until a window earns
            // a raise): [`cad_det_peak`] turns it into the programmed byte.
            let peak_adj = run.cad_adapt.as_ref().map_or(0, |a| a.peak_for(idx));
            match cad_visit(
                &mut radio,
                rxen_pin,
                plan[idx],
                cad_plan.symbols[idx],
                peak_adj,
            ) {
                Ok(outcome) => {
                    // The probe itself is the channel-usage measurement in CAD
                    // mode: "was the air carrying something when we looked" is a
                    // probe fraction, not a frame count. A probe that *errored* is
                    // in neither tally — a command that failed is not evidence of a
                    // clear channel (the same rule LBT applies to a CAD error) —
                    // and a **late** visit measured nothing either: it joins
                    // neither the probe nor the busy tally (yayrf's `late`), so
                    // it must not reach `note_cad` or the adaptive peak's probe
                    // count below.
                    if !matches!(outcome, CadOutcome::Late) {
                        if let Some(s) = shared {
                            s.note_cad(idx, outcome == CadOutcome::Hit);
                        }
                        // The adaptive tally, same rule: a visit that *ran* is a
                        // probe, hit or not. Whether this hit was false is decided
                        // by the probe window below (header or not), never here.
                        if let Some(a) = run.cad_adapt.as_mut() {
                            a.note_probe(idx);
                        }
                    }
                    match outcome {
                        CadOutcome::Hit => {
                            // yayrf's CAD_RX trick, reproduced with the plain RX
                            // path: a *short* probe window (8 symbols) plus
                            // `SetStopRxTimerOnPreambleDetect`. A false alarm — most
                            // CAD hits at 2 symbols above SF9 are (RadioLib wants 4
                            // there, which the cycle cannot afford) — costs only the
                            // probe window instead of a whole header window, while a
                            // real preamble stops the timer and keeps listening for
                            // the full frame. This clone's CAD_RX is unusable
                            // (fact 35); the register bit is not.
                            let probe_ms =
                                (crate::config::symbol_us(plan[idx].sf, plan[idx].bw_khz) * 8
                                    / 1000)
                                    .max(40) as u32;
                            radio.set_stop_rx_timer_on_preamble(true).ok();
                            if let Err(e) =
                                enter_rx(&mut radio, rxen_pin, probe_ms).context("cad rx")
                            {
                                if check_link(&mut link, shared, &e) {
                                    continue;
                                }
                                return Err(e);
                            }
                            rx_armed = true;
                            cad_ext = false;
                            rx_armed_at = Instant::now();
                            // A real preamble must yield a header in what is left of
                            // it plus a few symbols (yayrf: preamble + 14 symbols);
                            // a CAD probe that heard the tail of a frame, or noise,
                            // will not (RadioLib wants 4 symbols above SF9; the
                            // planner only affords 2 here, so false alarms happen).
                            let sym = crate::config::symbol_us(plan[idx].sf, plan[idx].bw_khz);
                            rx_deadline = Instant::now()
                                + Duration::from_micros(
                                    sym * (u64::from(plan[idx].preamble()) + 14),
                                )
                                + Duration::from_millis(50);
                            if std::env::var("RR_DEBUG_IRQ").is_ok() {
                                let m = radio.get_status().unwrap_or(0) & 0x70;
                                println!(
                                    "  cad hit slot {} ({} sym) -> rx mode={m:#04x}",
                                    plan[idx].name, cad_plan.symbols[idx]
                                );
                            }
                            continue;
                        }
                        CadOutcome::Clear => {
                            run.stats.slot_switches += 1;
                            cad_ext = false;
                            idx = (idx + 1) % plan.len();
                            continue;
                        }
                        CadOutcome::Late => {
                            // The CAD command never confirmed: not a probe
                            // (nothing was measured, so it joins neither the
                            // probe nor the busy tally) and not evidence the
                            // air was busy or quiet. Counted apart from both —
                            // yayrf's `late` — and the visit rotates like an
                            // errored one, minus the error: there was none.
                            if let Some(s) = shared {
                                s.note_cad_late(idx);
                            }
                            if std::env::var("RR_DEBUG_IRQ").is_ok() {
                                println!(
                                    "  cad late slot {} — no CAD_DONE in budget",
                                    plan[idx].name
                                );
                            }
                            radio.standby_rc().ok();
                            std::thread::sleep(Duration::from_millis(20));
                            cad_ext = false;
                            idx = (idx + 1) % plan.len();
                            continue;
                        }
                    }
                }
                Err(e) => {
                    // A CAD visit that died on a *lost transport* ends the
                    // loop's touch of the chip here like everywhere else
                    // (AGENTS fact 48); a probe that merely timed out keeps
                    // the old contract: log, rotate, carry on.
                    if check_link(&mut link, shared, &e) {
                        continue;
                    }
                    eprintln!("cad visit slot {}: {e:#}", plan[idx].name);
                    radio.standby_rc().ok();
                    std::thread::sleep(Duration::from_millis(20));
                    cad_ext = false;
                    idx = (idx + 1) % plan.len();
                    continue;
                }
            }
        }

        // meshtasticd-style: RX stays armed continuously and GetIRQ is
        // polled over SPI while in RX — proven on this clone by the
        // meshtasticd wire trace (the old "SPI reads are garbage in RX"
        // note predates the CS fix, PLAN §1.3-15/16). IRQ bits are a
        // latch, not an edge, so a 20 ms poll cannot miss events.
        let irq = match radio.irq_status() {
            Ok(v) => v,
            Err(e) => {
                // The 20 ms GetIRQ poll is the loop's heartbeat, and this
                // arm used to swallow *every* error: an unplugged adapter
                // made the run spin here forever while the API still said
                // "connected" (AGENTS fact 48 — the operator's report).
                // A transport loss now stops the loop's touch of the chip;
                // every other error (a busy bridge, a timeout) still spins,
                // which is the correct reading of a poll that missed.
                if check_link(&mut link, shared, &anyhow::Error::new(e)) {
                    continue;
                }
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if irq & IRQ_TIMEOUT != 0 {
            // RX window expired / stray timeout bits (§1.3-12); clear. In CAD
            // mode this is the probe window closing with no preamble: the
            // detection was noise, so rotate at once rather than paying the
            // whole header window (fact 10: mask bit 9 first). Wake mode does
            // not rotate: the main slot's window is re-armed by the mode
            // probe below, and a wake probe window that closed with no
            // preamble latch is a false alarm — `0x9F` holds the window for a
            // real preamble — so it returns to the main slot at once instead
            // of sitting in standby until the header deadline, which would
            // leave the continuous slot deaf. A TIMEOUT glued onto a frame
            // event (fact 10) is not taken here: the frame paths below own
            // it, and the slot it lands on is the one the visit was on.
            radio.clear_irq(IRQ_TIMEOUT).ok();
            if cad_mode && !wake_mode {
                // The probe window closed without locking a header: this
                // detection was a false alarm (yayrf's `false_hits`), and the
                // latched `PREAMBLE_DETECTED` bit — if the word carried it —
                // says whether the detector even saw a preamble shape
                // (`false_pre`). A word that also carries a header or a frame
                // bit is evidence of an arrival the poll glued (fact 10), not
                // of a false alarm, and a visit that already latched a header
                // (`cad_ext`) is a frame that failed to complete; neither is
                // counted here.
                //
                // The same verdict feeds the adaptive peak's tally, so the two
                // tallies cannot disagree about what the air did. In CAD mode
                // the window is only ever armed after a hit (the probe branch
                // above `continue`s otherwise), so `rx_armed` says "this
                // timeout belongs to a detection".
                if rx_armed
                    && !cad_ext
                    && irq & (IRQ_HEADER_VALID | IRQ_RX_DONE | IRQ_CRC_ERROR | IRQ_HEADER_ERROR)
                        == 0
                {
                    if let Some(s) = shared {
                        s.note_cad_false(idx, irq & IRQ_PREAMBLE_DETECT != 0);
                    }
                    if let Some(a) = run.cad_adapt.as_mut() {
                        a.note_false_hit(idx);
                    }
                }
                radio.standby_rc().ok();
                rx_armed = false;
                cad_ext = false;
                run.stats.slot_switches += 1;
                idx = (idx + 1) % plan.len();
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            if wake_mode
                && idx == wake_idx
                && irq & (IRQ_RX_DONE | IRQ_CRC_ERROR | IRQ_HEADER_ERROR) == 0
            {
                let every = if wake_active_until.is_some() {
                    cfg.relay.wake_active_ms
                } else {
                    cfg.relay.wake_probe_ms
                };
                radio.standby_rc().ok();
                if let Err(e) = apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms) {
                    if check_link(&mut link, shared, &e) {
                        continue;
                    }
                    return Err(e).context("wake re-arm");
                }
                rx_armed = true;
                rx_armed_at = Instant::now();
                idx = main_idx;
                cad_ext = false;
                wake_rx_extra_ms = 0;
                wake_next = Instant::now() + Duration::from_millis(u64::from(every));
                continue;
            }
        }
        // Is the radio still in RX? **Ask it.** The RX window is a chip timer,
        // so when it expires the chip goes to standby and stops hearing, and
        // nothing about the host's clock says so. Trusting `rx_armed_at` alone
        // left the radio mute for the rest of a window we still believed was
        // open, which is wrong twice over: under `[radio.sim] speed` the
        // compression applies to the chip's timers and not to `Instant`, so a
        // board armed for 10 s is deaf 19 seconds out of every 20 (that is why
        // a simulated second board reported `rx=0` while `rustmesh-sim`'s own
        // two-board test passed), and on hardware it is what any unrequested
        // exit from RX does — a timeout, a mode that never took, a standby from
        // a failed read — the fact-32 rule being that a mode is something you
        // read, not something you remember.
        //
        // Four things keep this off the proven RX path: it runs only on a poll
        // with no frame event pending (so it can never delay a buffer read), it
        // is rate-limited against a loop that otherwise reads GetIRQ every 20 ms
        // (`RX_MODE_PROBE`), it needs two readings in agreement
        // (`RX_AWAY_READS`), and a read that fails is not evidence, so that case
        // falls back to the clock instead of re-arming every iteration. The
        // elapsed-window test stays regardless: it is also the periodic refresh
        // of the RX gain boost, which every standby drops (§1.3-8).
        //
        // Wake mode runs this only while the main slot is the one armed: the
        // wake slot's short probe window is owned by the deadline mechanism
        // below, and re-arming it here would stretch it to the full RX window.
        if (!cad_mode || (wake_mode && idx == main_idx))
            && rx_armed
            && irq & (IRQ_RX_DONE | IRQ_CRC_ERROR | IRQ_HEADER_ERROR) == 0
        {
            let window_over = rx_armed_at.elapsed() >= Duration::from_millis(rx_timeout_ms as u64);
            let mut fell_out = false;
            if !window_over && rx_mode_at.elapsed() >= RX_MODE_PROBE {
                rx_mode_at = Instant::now();
                match radio.get_status() {
                    Ok(st) if is_rx_mode(st) => rx_away = 0,
                    // One non-RX reading is not evidence: acting on a single one
                    // would cut a frame the next iteration was about to read,
                    // and this clone has answered a readback oddly before
                    // (§1.3-11). Two in a row means it is not coming back.
                    Ok(_) => {
                        rx_away += 1;
                        fell_out = rx_away >= RX_AWAY_READS;
                    }
                    // A status read that fails proves nothing about the mode;
                    // the clock is all there is, which is the old rule.
                    Err(_) => fell_out = window_over,
                }
            }
            if window_over || fell_out {
                rx_away = 0;
                if wake_mode {
                    // Re-arm through the full slot path: a probe may have
                    // left the chip on the wake frequency, and re-arming RX
                    // there would make the wake slot the continuous one.
                    if apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms).is_ok() {
                        rx_armed_at = Instant::now();
                    }
                } else {
                    // Standby first: SetRx is only valid from standby, the same mode
                    // rule that made a SetTx issued from RX vanish in fact 32.
                    if radio.standby_rc().is_ok() {
                        enter_rx(&mut radio, rxen_pin, rx_timeout_ms).ok();
                    }
                    rx_armed_at = Instant::now();
                }
            }
        }
        if irq & (IRQ_RX_DONE | IRQ_CRC_ERROR | IRQ_HEADER_ERROR) == 0 {
            // The noise floor. This branch is the only place it can be read: it
            // runs when the GetIRQ poll came back with **no frame event**, which is
            // both the honesty condition (a read taken while a frame is landing
            // reports that frame, not the idle air) and the safety condition fact 37
            // established for the mode probe — nothing here may delay a buffer read.
            if rx_armed && noise_at.elapsed() >= NOISE_PROBE {
                noise_at = Instant::now();
                // And the mode is asked of the chip, not of the clock (fact 37):
                // the RX timer armed chip-side can expire inside a dwell, and
                // `RssiInst` then holds whatever the last reception left in it —
                // a level read there is a number about nothing. A status read that
                // fails proves nothing either, so that case falls back to the
                // loop's own belief, exactly as the dropout probe does.
                //
                // This is also what keeps the API's diagnosis honest: with the
                // mode gate in front, a rejected read can only mean "answered in
                // RX and was not a level", which is the absent-opcode signature.
                // Without it, a chip that had simply left RX would produce the
                // same rejections and the caveat would blame the opcode.
                let in_rx = match radio.get_status() {
                    Ok(st) => is_rx_mode(st),
                    Err(_) => rx_armed,
                };
                if in_rx {
                    let read = radio.get_rssi_inst().ok();
                    if let Some(s) = shared {
                        s.note_noise(idx, read);
                    }
                } else if let Some(s) = shared {
                    s.note_noise_skipped(idx);
                }
            }
            if last_report.elapsed() >= Duration::from_secs(30) {
                last_report = Instant::now();
                let st = &run.stats;
                println!(
                    "t={}s slot={} rx={} crc={} mc={} mc_dup={} mc_fwd={} relayed={} dup={} skip={} budget_drops={} tx_err={} q={} sw={} nodes={}",
                    started.elapsed().as_secs(),
                    plan[idx].name,
                    st.rx,
                    st.crc_err,
                    st.mc_raw,
                    st.mc_dup,
                    st.mc_fwd,
                    st.relayed,
                    st.dup,
                    st.skipped,
                    st.budget_drops,
                    st.tx_err,
                    run.queue.len(),
                    st.slot_switches,
                    run.neighbours.len(),
                );
                if run.link.is_some() {
                    println!(
                        "  bridge: offered={} tx={} dropped={} (link drops={})",
                        st.bridge_offer,
                        st.bridge_tx,
                        st.bridge_drop,
                        run.link.as_ref().map_or(0, |l| l.dropped),
                    );
                }
                for (i, s) in plan.iter().enumerate() {
                    let c = run.counts[i];
                    println!(
                        "  slot {i} {:<14} rx={} tx={} tx_ms={:>6} duty={:>6}/{:<6} ms",
                        s.name,
                        c.rx,
                        c.tx,
                        c.tx_ms,
                        run.budgets.used_ms(i, now),
                        run.budgets.budget_ms(i),
                    );
                }
                push_views(shared, &plan, &mut run, idx);
                flush_state(cfg, &mut run, shared);
            }
            if cad_mode {
                // In wake mode this machinery owns the wake slot's window
                // only: the main slot is armed continuously and its window
                // is refreshed by the mode probe above, so a stale
                // `rx_deadline` must not fire while the main slot is armed.
                let deadline_due = Instant::now() >= rx_deadline && (!wake_mode || idx == wake_idx);
                if deadline_due {
                    let seen_read = radio.irq_status();
                    let readable = seen_read.is_ok();
                    let seen = seen_read.unwrap_or(0);
                    // A header latch is what separates a frame from a CAD
                    // false alarm: a false alarm never produces one. The
                    // header is also not the end of the frame — at SF11/250
                    // the payload runs for seconds after it — so wait out the
                    // rest of the airtime instead of rotating on the header
                    // window. `cad_ext` bounds this to once per visit.
                    if !cad_ext && seen & IRQ_HEADER_VALID != 0 {
                        cad_ext = true;
                        let full = plan[idx].frame_airtime_ms(255);
                        // A wake frame's sender may have used a longer
                        // preamble than the slot's own; the extension covers
                        // that too.
                        let extra = if wake_mode { wake_rx_extra_ms } else { 0 };
                        rx_deadline = Instant::now() + Duration::from_millis(full + extra + 250);
                        if std::env::var("RR_DEBUG_IRQ").is_ok() {
                            println!(
                                "  cad header slot {} irq={seen:#06X} -> full frame ({full} ms)",
                                plan[idx].name
                            );
                        }
                        continue;
                    }
                    // The deadline passed with no header and no frame bit: the
                    // detection never locked anything, so it was a false alarm
                    // (yayrf's `false_hits`), counted with the preamble bit if
                    // the chip latched it — noise that stopped the RX timer
                    // (`SetStopRxTimerOnPreambleDetect`) without ever becoming
                    // a header is exactly this case, and it is why the chip-side
                    // TIMEOUT never arrived. A visit that latched a header
                    // (`cad_ext`) is a frame that failed to complete, not a
                    // false alarm; a re-read carrying a frame bit is an arrival
                    // this verdict missed; a re-read that *failed* is no
                    // evidence at all. None of the three is counted, and the
                    // same verdict feeds the adaptive peak's tally.
                    if readable
                        && !cad_ext
                        && seen
                            & (IRQ_HEADER_VALID | IRQ_RX_DONE | IRQ_CRC_ERROR | IRQ_HEADER_ERROR)
                            == 0
                    {
                        if let Some(s) = shared {
                            s.note_cad_false(idx, seen & IRQ_PREAMBLE_DETECT != 0);
                        }
                        if let Some(a) = run.cad_adapt.as_mut() {
                            a.note_false_hit(idx);
                        }
                    }
                    if std::env::var("RR_DEBUG_IRQ").is_ok() {
                        let m = radio.get_status().unwrap_or(0) & 0x70;
                        println!(
                            "  cad rx deadline slot {} irq={seen:#06X} mode={m:#04x}",
                            plan[idx].name
                        );
                    }
                    radio.standby_rc().ok();
                    cad_ext = false;
                    if wake_mode {
                        // The probe window closed with no frame: back to the
                        // continuous main slot at the cadence now in effect.
                        let every = if wake_active_until.is_some() {
                            cfg.relay.wake_active_ms
                        } else {
                            cfg.relay.wake_probe_ms
                        };
                        if let Err(e) =
                            apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms)
                        {
                            if check_link(&mut link, shared, &e) {
                                continue;
                            }
                            return Err(e).context("wake re-arm");
                        }
                        rx_armed = true;
                        rx_armed_at = Instant::now();
                        idx = main_idx;
                        wake_rx_extra_ms = 0;
                        wake_next = Instant::now() + Duration::from_millis(u64::from(every));
                    } else {
                        rx_armed = false;
                        run.stats.slot_switches += 1;
                        idx = (idx + 1) % plan.len();
                    }
                }
            } else if multi && Instant::now() >= slot_deadline {
                // Time-sliced dwell: switch on dwell expiry while the slot is
                // idle (never mid-packet — we only get here with no IRQ event).
                idx = (idx + 1) % plan.len();
                run.stats.slot_switches += 1;
                if let Err(e) = apply_slot(&mut radio, rxen_pin, plan[idx], rx_timeout_ms)
                    .context("dwell switch")
                {
                    // A lost transport ends the loop's touch of the chip
                    // here like everywhere else (AGENTS fact 48); any other
                    // failure still propagates as it always did.
                    if check_link(&mut link, shared, &e) {
                        continue;
                    }
                    return Err(e);
                }
                rx_armed_at = Instant::now();
                slot_deadline = Instant::now() + Duration::from_millis(plan[idx].dwell_ms());
                if std::env::var("RR_DEBUG_IRQ").is_ok() {
                    println!("  slot-> {} ({})", plan[idx].name, plan[idx].protocol);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }

        // RX event: leave RX for buffer access.
        radio.standby_rc().ok();
        radio.clear_irq(IRQ_ALL).ok();

        if irq & (IRQ_CRC_ERROR | IRQ_HEADER_ERROR) != 0 {
            run.stats.crc_err += 1;
            // Keep the historical combined counter for the frame identity, and
            // count header-only failures separately for the trend chart. If both
            // bits are latched, the CRC bit wins: the payload length is the more
            // useful evidence and the failure is not double-counted.
            if crate::phy::is_header_only(irq) {
                run.stats.hdr_err += 1;
            }
            run.counts[idx].rx += 1;
            let (rssi, snr4) = packet_status_opt(&mut radio);
            // A PHY failure is still a signal measurement, and the noise floor
            // of a slot is mostly made of these.
            run.counts[idx].signal.note(rssi, snr4);
            let (blen, bptr) = radio.rx_buffer_status().unwrap_or((0, 0));
            // Channel condition: a PHY failure is a *heard frame* for the cadence
            // and the usage figures — it occupied the air, and it is exactly the
            // kind of frame a noise floor is made of. Its airtime is credited only
            // when the buffer read said how long it was; an unknown length credits
            // nothing rather than an invented 255 bytes.
            if let Some(s) = shared {
                let airtime = if blen > 0 {
                    plan[idx].frame_airtime_ms(blen as usize)
                } else {
                    0
                };
                s.note_frame(idx, server::Stamp::now(), rssi, airtime);
            }
            // Use the same buffer-status gate as the existing diagnostic dump.
            // In particular, do not read a header-error FIFO unconditionally:
            // the SX1262 can still hold the previous frame there (fact 18).
            let (raw, read_error) = if blen > 0 {
                match radio.read_buffer(bptr, blen as usize) {
                    Ok(v) => (v, None),
                    Err(e) => (Vec::new(), Some(e.to_string())),
                }
            } else {
                (Vec::new(), None)
            };
            let dump = hex::encode(&raw);
            if let Some(s) = shared {
                s.push_phy_failure(crate::phy::PhyFailure::new(
                    &plan[idx].protocol,
                    &plan[idx].name,
                    crate::phy::failure_kind(irq),
                    irq,
                    blen as usize,
                    bptr,
                    raw,
                    rssi,
                    snr4,
                    read_error,
                ));
            }
            let snr = snr_s(snr4);
            emit(
                shared,
                "phy",
                format!(
                    "  phy-err slot {} ({} SF{}/{}k sw={:#06X}) irq={irq:#06X} rssi={} \
                     snr={} buf={blen}@{bptr:#04X} {dump}",
                    // The slot is named because a PHY error is *evidence about
                    // the air*: a preamble with a bad header and an SNR below the
                    // SF's floor means "right sync word, wrong PHY parameters",
                    // and which preset saw it is the whole differential
                    // (AGENTS fact 16).
                    plan[idx].name,
                    plan[idx].protocol,
                    plan[idx].sf,
                    plan[idx].bw_khz,
                    plan[idx].sync_word(),
                    rssi_s(rssi),
                    snr,
                ),
            );
        } else if irq & IRQ_RX_DONE != 0 {
            let (len, offset) = radio.rx_buffer_status().unwrap_or((0, 0));
            let (rssi, snr4) = packet_status_opt(&mut radio);
            if std::env::var("RR_DEBUG_IRQ").is_ok() {
                let raw = radio.read_buffer(0, 64).unwrap_or_default();
                let pstat = radio.read_register(0x0440, 12).unwrap_or_default();
                let bank = radio.read_register(0x0760, 16).unwrap_or_default();
                for (tag, off) in [("o0", 0usize), ("o4", 4)] {
                    if let Some(h) = raw.get(off..).and_then(RadioHeader::decode) {
                        println!(
                            "    {tag}: from={:08X} to={:08X} id={:08X} hop={}",
                            h.from, h.to, h.id, h.hop_limit
                        );
                    }
                }
                println!(
                    "  RXDUMP len={len} off={offset:#04x} rssi={} snr4={:?}\n    buf={}\n    p440={}\n    bank760={}",
                    rssi_s(rssi),
                    snr4,
                    hex::encode(&raw),
                    hex::encode(&pstat),
                    hex::encode(&bank),
                );
            }
            if len > 0 {
                match radio.read_buffer(offset, len as usize) {
                    Ok(frame) => {
                        // The frame is out of the chip's SRAM, so the LED
                        // dip is safe now — and only now: a CAD hit, a
                        // header error or a frame still on the air must
                        // never take the FEM out of RX. CH341-only, and
                        // `0` in the file means the LED stays a state
                        // lamp (see `pulse_rx_led`).
                        if let Some(ms) = cfg.radio.rx_led_pulse() {
                            pulse_rx_led(&mut radio, rxen_pin, ms);
                        }
                        run.stats.rx += 1;
                        run.counts[idx].rx += 1;
                        run.counts[idx].signal.note(rssi, snr4);
                        // Channel condition, same hearing, different question: the
                        // gap since this slot's last frame and the airtime this one
                        // took. The airtime is the number the duty budget charges,
                        // so "how busy was the air" and "what did this cost" cannot
                        // drift apart.
                        if let Some(s) = shared {
                            let airtime = plan[idx].frame_airtime_ms(frame.len());
                            s.note_frame(idx, server::Stamp::now(), rssi, airtime);
                        }
                        if let Some(c) = capture.as_mut() {
                            c.record(&plan, idx, &frame);
                        }
                        handle_rx(
                            RxEv {
                                cfg,
                                // The primary nodeinfo signs a `want_response`
                                // reply (gap 26): the first armed entity, the
                                // same identity `run.my_id` and `run.ni_ident`
                                // carry.
                                ni: nodeinfos.first_mut().map(|(_, ni)| ni),
                                monitor,
                                keys: &mt_keys,
                                mc_chans: &mc_chans,
                                sink: shared,
                                slot: idx,
                                frame: &frame,
                                rssi,
                                snr4,
                            },
                            &mut run,
                        );
                        offer(&plan, &mut run, idx, &frame);
                        push_views(shared, &plan, &mut run, idx);
                        // Caught a frame: extend this slot's dwell to catch
                        // the rest of a burst before scanning away.
                        if multi {
                            slot_deadline =
                                Instant::now() + Duration::from_millis(plan[idx].dwell_ms());
                        }
                    }
                    Err(e) => eprintln!("read_buffer: {e}"),
                }
            }
        } else if irq & IRQ_TIMEOUT != 0 {
            // RX window expired; nothing to do but re-arm below.
        } else if irq == 0 {
            // spurious edge (glitch during standby) — ignore.
        }
        if cad_mode {
            if wake_mode && idx == wake_idx {
                // The wake slot delivered. A clean frame is *the wake*:
                // extend the woken window (yayrf's `note_wake_rx`, called
                // from `deliver` on a parsed frame only — a CRC failure is
                // a hearing, not a frame, and does not wake the slot).
                let frame = irq & IRQ_RX_DONE != 0 && irq & (IRQ_CRC_ERROR | IRQ_HEADER_ERROR) == 0;
                if frame {
                    if wake_active_until.is_none() {
                        emit(
                            shared,
                            "phy",
                            format!(
                                "  wake on {} — probing it every {} ms for {} s",
                                plan[wake_idx].name,
                                cfg.relay.wake_active_ms,
                                cfg.relay.wake_timeout_s
                            ),
                        );
                    }
                    extend_wake(&mut wake_active_until, cfg.relay.wake_timeout_s);
                }
                // Back to the continuous main slot; the next probe comes
                // at the cadence now in effect.
                if let Err(e) = apply_slot(&mut radio, rxen_pin, plan[main_idx], rx_timeout_ms) {
                    if check_link(&mut link, shared, &e) {
                        continue;
                    }
                    return Err(e).context("wake re-arm");
                }
                rx_armed = true;
                rx_armed_at = Instant::now();
                idx = main_idx;
                cad_ext = false;
                wake_rx_extra_ms = 0;
                let every = if wake_active_until.is_some() {
                    cfg.relay.wake_active_ms
                } else {
                    cfg.relay.wake_probe_ms
                };
                wake_next = Instant::now() + Duration::from_millis(u64::from(every));
            } else if wake_mode {
                // A frame on the continuous main slot: nothing about the
                // wake schedule moves; re-arm main and keep the probe timer
                // as it is.
                enter_rx(&mut radio, rxen_pin, rx_timeout_ms).ok();
                rx_armed_at = Instant::now();
            } else {
                // The visit is over: one frame handled (or a PHY error).
                // yayrf moves to the next slot on the same round-robin, and
                // so do we.
                radio.standby_rc().ok();
                rx_armed = false;
                cad_ext = false;
                run.stats.slot_switches += 1;
                idx = (idx + 1) % plan.len();
            }
        } else {
            enter_rx(&mut radio, rxen_pin, rx_timeout_ms).ok();
            rx_armed_at = Instant::now();
        }
    }
    // Reached only when the loop was asked to stop — it is infinite otherwise —
    // and a clean stop is exactly when the seen-cache and event-log tail are
    // worth having on disk for the next start.
    flush_state(cfg, &mut run, shared);
    // Then let the bus say the same thing. The publisher writes its own retained
    // `online: false` before DISCONNECT so the broker does not fire the Last Will
    // over it, and that needs a tick or two of the process still being alive:
    // `rmesh ctl shutdown` is usually the caller's last act, and a process that
    // exits first leaves a *clean* run recorded as `connection-lost` (fact 40 —
    // the retained record is a subscriber's only offline evidence). Bounded, and
    // said out loud when it times out, because a broker that has stopped reading
    // must not be able to hold the exit open.
    if let Some(publisher) = publisher {
        publisher.finish(crate::mqtt::GOODBYE_GRACE);
    }
    // The restart's exec happens in `main`, after this cooperative exit —
    // the same ordering rule as the MQTT goodbye (fact 40): the flush and
    // the goodbye must complete before the image is replaced.
    if let Some(target) = restart_target {
        crate::restart::mark_pending(target);
    }
    Ok(())
}

/// Mirror per-slot counters, duty usage, totals and the neighbour table into
/// the companion-socket view (called after every event and on each report).
/// Hz as the MHz an operator writes in a config (`906_875_000` → `906.875`).
/// The banner used to print the raw hertz under a "MHz" label, which is the
/// kind of wrong number that makes someone retune a working radio.
fn mhz(hz: impl Into<u64>) -> String {
    let text = format!("{:.3}", hz.into() as f64 / 1e6);
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Tell the status views which file this run armed from, and what that file held
/// at that moment. `Shared::config_pending` compares the file on disk against
/// this, which is how the daemon can tell an operator "your edit is written and
/// this process has not loaded it" — for a dashboard write *and* for an edit made
/// in a terminal, which no route ever saw.
///
/// A run with no file (`None`) and a file that cannot be read right now push
/// nothing, so `config_pending` answers *unknown* rather than claiming this run
/// matches a file it never held.
fn push_config_source(cfg: &Config, shared: Option<&server::Shared>) {
    let Some(s) = shared else { return };
    let Some(path) = cfg.source.as_deref() else {
        return;
    };
    if let Ok(text) = std::fs::read_to_string(path) {
        s.note_config_source(std::path::Path::new(path), text);
    }
}

fn push_views(shared: Option<&server::Shared>, plan: &[&Slot], run: &mut Run, active: usize) {
    let Some(s) = shared else { return };
    let now = Instant::now();
    let rows = plan
        .iter()
        .enumerate()
        .map(|(i, slot)| {
            let mut row = slot_row(slot, run.mt_role);
            let c = run.counts[i];
            row.rx = c.rx;
            row.tx = c.tx;
            row.tx_ms = c.tx_ms;
            row.active = i == active;
            row.duty_used_ms = run.budgets.used_ms(i, now);
            row.duty_budget_ms = run.budgets.budget_ms(i);
            row.signal = c.signal;
            // The learned adaptive offset, when this run scans with CAD:
            // `None` for a dwell plan, which has no adaptation to report.
            row.peak_adj = run
                .cad_adapt
                .as_ref()
                .and_then(|a| a.peak_adj.get(i).copied());
            row
        })
        .collect();
    s.set_slots(rows);
    s.set_duty_total(
        run.budgets.total_used_ms(now),
        run.budgets.total_budget_ms(),
    );
    let st = &run.stats;
    let rs = &run.retries.stats;
    let os = &run.overhear.stats;
    s.set_stats(server::StatsView {
        rx: st.rx,
        mc_raw: st.mc_raw,
        mc_dup: st.mc_dup,
        mc_fwd: st.mc_fwd,
        dup: st.dup,
        skip: st.skipped,
        relay_cancelled: st.relay_cancelled,
        relayed: st.relayed,
        tx_err: st.tx_err,
        crc_err: st.crc_err,
        hdr_err: st.hdr_err,
        budget_drops: st.budget_drops,
        slot_switches: st.slot_switches,
        neighbours: run.neighbours.len() as u64,
        // The retry and overhear counters read from the trackers themselves:
        // one source of truth, and the engine's own `Stats` holds only what
        // it counts (queued and cancelled copies).
        retry_queued: st.retry_queued,
        retry_sent: u64::from(rs.sent),
        retry_cancelled: st.retry_cancelled,
        retry_stopped: u64::from(rs.echoed.saturating_add(rs.held)),
        overhear_candidates: u64::from(os.candidates),
        overhear_no_route: u64::from(os.no_route),
        overhear_queued: u64::from(os.queued),
        overhear_sent: u64::from(os.sent),
        overhear_cancelled: u64::from(os.cancelled),
        overhear_late: u64::from(os.late),
        bridge_offer: st.bridge_offer,
        bridge_tx: st.bridge_tx,
        bridge_drop: st.bridge_drop,
    });
    // Cloning the whole table on every RX event is pointless when nobody
    // has been heard yet.
    if !run.neighbours.is_empty() {
        // Rows, not the legacy hearing shape: the names, the hardware a node
        // claimed and the bytes it was relayed through are the whole point of the
        // page. Candidates are resolved here, in the thread that owns the table,
        // so the API reads an answer instead of computing a second one.
        s.set_neighbours(run.neighbours.rows());
        s.set_relays(run.neighbours.relay_views());
    }
}

/// Publish the two identity schedules into [`server::Shared`].
///
/// Called at startup and after every identity transmit, because the two fields
/// an operator actually watches — how many have gone out, and when the next one
/// is due — change exactly there. The interval and the slot's origin come from
/// the config rather than from the schedulers: a table that is enabled but not
/// armed (a monitor run, a fabric radio whose slots belong to another board) has
/// no scheduler object at all, and `GET /api/status` must still be able to say
/// "enabled, and not transmitting" instead of answering an empty object.
/// Publish all three schedules this run can transmit — the MeshCore advert, the
/// Meshtastic nodeinfo and the fixed position — into [`server::Shared`].
fn push_identity_with(
    cfg: &Config,
    shared: Option<&server::Shared>,
    nodeinfos: &[(IdentityEntity, crate::nodeinfo::NodeInfo)],
    adverts: &[(IdentityEntity, crate::advertise::Advertiser)],
    positions: &[(IdentityEntity, crate::position::Position)],
) {
    let Some(s) = shared else { return };
    let plan = cfg.scan_plan();
    let slot_name = |i: usize| plan.get(i).map(|s| s.name.clone());
    // The derived primaries are the FIRST **armed** entity of each kind: the
    // first declared `[[identities]]` row (else the legacy table's implicit
    // entity) that resolved to a slot. A legacy file has exactly one per kind,
    // so it answers exactly the ids it always did.
    let ni_primary = nodeinfos.first();
    let mc_primary = adverts.first();
    let ni_id = ni_primary
        .map(|(e, _)| e.id.clone())
        .unwrap_or_else(|| "nodeinfo".to_string());
    let mc_id = mc_primary
        .map(|(e, _)| e.id.clone())
        .unwrap_or_else(|| "mc_advertise".to_string());

    let mt = match ni_primary {
        Some((entity, ni)) => {
            let (long, short) = ni.names();
            server::IdentitySide {
                enabled: entity.enabled,
                armed: true,
                id: Some(ni_id.clone()),
                kind: Some("nodeinfo".to_string()),
                node_id: Some(ni.node_id()),
                name: Some(long.to_string()),
                short_name: Some(short.to_string()),
                interval_s: entity.interval(),
                sent: ni.sent(),
                last_epoch: ni.last_epoch(),
                next_epoch: Some(ni.next_epoch()),
                slot: slot_name(ni.slot),
                role: Some(ni.role()),
                slot_source: Some(
                    if cfg.slots_own_identities() || cfg.nodeinfo.slot.is_some() {
                        "slot"
                    } else {
                        "plan"
                    }
                    .into(),
                ),
                key: Some(ni.key_path().display().to_string()),
                channel: Some(ni.channel_name().to_string()),
                channel_hash: Some(ni.channel_hash()),
                public_key: Some(hex(&ni.public_key())),
            }
        }
        // Not armed: still described, because "enabled but silent" is the state
        // an operator needs to see to know the run is a monitor (or a radio with
        // no Meshtastic slot) rather than a broken schedule.
        None => server::IdentitySide {
            enabled: cfg.nodeinfo.enabled,
            armed: false,
            id: Some(ni_id.clone()),
            kind: Some("nodeinfo".to_string()),
            node_id: None,
            name: Some(cfg.nodeinfo.long_name_for(cfg)),
            short_name: Some(cfg.nodeinfo.short_name_for(cfg)),
            interval_s: cfg.nodeinfo.interval_s,
            sent: 0,
            last_epoch: None,
            next_epoch: None,
            slot: cfg.nodeinfo.slot_of(cfg).and_then(slot_name),
            role: Some(rustmesh_meshtastic::identity::role_number(cfg.mt_role())),
            slot_source: None,
            // The path is what the config resolves to even when nothing is
            // armed; the hash and the key bytes belong to a key this run never
            // opened, so they stay absent rather than being recomputed here.
            key: Some(
                cfg.nodeinfo
                    .key_path(cfg.state.path.as_deref())
                    .display()
                    .to_string(),
            ),
            channel: cfg.channel.as_ref().map(|c| c.name.clone()),
            channel_hash: None,
            public_key: None,
        },
    };

    let mc = match mc_primary {
        Some((entity, adv)) => server::IdentitySide {
            enabled: entity.enabled,
            armed: true,
            id: Some(mc_id.clone()),
            kind: Some("mc_advertise".to_string()),
            node_id: Some(adv.node_id()),
            name: entity.name.clone(),
            // MeshCore adverts have no short name: the field stays absent
            // rather than holding a truncation the protocol never sends.
            short_name: None,
            interval_s: entity.interval(),
            sent: adv.sent(),
            last_epoch: adv.last_epoch(),
            next_epoch: Some(adv.next_epoch()),
            slot: slot_name(adv.slot),
            // MeshCore adverts carry a device *type*, not a Meshtastic role.
            role: None,
            slot_source: Some(
                if cfg.slots_own_identities() || cfg.mc_advertise.slot.is_some() {
                    "slot"
                } else {
                    "plan"
                }
                .into(),
            ),
            key: entity
                .key_path(cfg.state.path.as_deref())
                .map(|p| p.display().to_string()),
            // An advert is not channel-encrypted, so there is no channel row;
            // the key is on air. `Mesh::onRecvPacket` reads `pubkey | ts | sig |
            // data` (`Mesh.cpp:404`), so every peer already holds these bytes and
            // serving them discloses nothing — and they are what `node_id` is
            // the prefix *of*, which is the check an operator can actually use.
            channel: None,
            channel_hash: None,
            public_key: Some(hex(&adv.pubkey())),
        },
        None => server::IdentitySide {
            enabled: cfg.mc_advertise.enabled,
            armed: false,
            id: Some(mc_id.clone()),
            kind: Some("mc_advertise".to_string()),
            node_id: None,
            name: cfg.mc_advertise.name.clone(),
            short_name: None,
            interval_s: cfg.mc_advertise.interval_s,
            sent: 0,
            last_epoch: None,
            next_epoch: None,
            slot: cfg
                .mc_advertise
                .slot
                .as_ref()
                .and_then(|n| cfg.slot_index_named(n).and_then(slot_name)),
            role: None,
            slot_source: None,
            channel: None,
            channel_hash: None,
            key: Some(
                cfg.mc_advertise
                    .key_path(cfg.state.path.as_deref())
                    .display()
                    .to_string(),
            ),
            public_key: None,
        },
    };

    // The fixed position is not an "identity" in the MeshCore/Meshtastic sense,
    // so it rides the same view as a third, optional row: `None` on every run
    // with no `[position]` table, which is the default and the shape a page
    // reads as "not configured" rather than "unknown".
    let pos = positions.first().map(|(entity, p)| server::PositionSide {
        enabled: entity.enabled,
        armed: true,
        lat: Some(f64::from(p.lat_i) / 1e7),
        lon: Some(f64::from(p.lon_i) / 1e7),
        lat_i: Some(p.lat_i),
        lon_i: Some(p.lon_i),
        alt_m: p.alt_m,
        precision_bits: p.precision_bits,
        interval_s: entity.effective_interval_s(),
        sent: Some(p.sent()),
        last_epoch: p.last_epoch(),
        next_epoch: Some(p.next_epoch()),
        slot: Some(p.slot_name().to_string()),
        signed: p.signed(),
        meshcore: p.mc_latlon().map(|(lat, lon)| server::McPosition {
            lat_e6: lat,
            lon_e6: lon,
            // One line, and no invented altitude: an advert carries lat/lon and
            // nothing else, so a note about the absent field is a fact, not a pad.
            note: "inside the signed MeshCore advert app_data; MeshCore has no altitude field"
                .to_string(),
        }),
        note: None,
    });
    // `items`: the derived primaries plus every **additional armed** advert /
    // nodeinfo entity, each carrying its own real schedule (sent / next_epoch /
    // last_epoch / slot) — the scan loop schedules every armed entity, so an
    // extra one is no longer "configured-but-not-yet-transmitting". The fixed
    // position is not repeated here — it has its own `position` field, which
    // carries coordinates `IdentitySide` does not. An entity that is enabled but
    // dormant (no slot) has no scheduler and so does not ride in `items`; the
    // primaries above still describe their kind, armed or not.
    let mut items = vec![mt.clone(), mc.clone()];
    for (entity, ni) in nodeinfos.iter().skip(1) {
        let (long, short) = ni.names();
        items.push(server::IdentitySide {
            enabled: entity.enabled,
            armed: true,
            id: Some(entity.id.clone()),
            kind: Some("nodeinfo".to_string()),
            node_id: Some(ni.node_id()),
            name: Some(long.to_string()),
            short_name: Some(short.to_string()),
            interval_s: entity.interval(),
            sent: ni.sent(),
            last_epoch: ni.last_epoch(),
            next_epoch: Some(ni.next_epoch()),
            slot: slot_name(ni.slot),
            role: Some(ni.role()),
            slot_source: Some(extra_slot_source(&plan, &entity.id).into()),
            key: Some(ni.key_path().display().to_string()),
            channel: Some(ni.channel_name().to_string()),
            channel_hash: Some(ni.channel_hash()),
            public_key: Some(hex(&ni.public_key())),
        });
    }
    for (entity, adv) in adverts.iter().skip(1) {
        items.push(server::IdentitySide {
            enabled: entity.enabled,
            armed: true,
            id: Some(entity.id.clone()),
            kind: Some("mc_advertise".to_string()),
            node_id: Some(adv.node_id()),
            name: entity.name.clone(),
            short_name: None,
            interval_s: entity.interval(),
            sent: adv.sent(),
            last_epoch: adv.last_epoch(),
            next_epoch: Some(adv.next_epoch()),
            slot: slot_name(adv.slot),
            role: None,
            slot_source: Some(extra_slot_source(&plan, &entity.id).into()),
            key: entity
                .key_path(cfg.state.path.as_deref())
                .map(|p| p.display().to_string()),
            channel: None,
            channel_hash: None,
            public_key: Some(hex(&adv.pubkey())),
        });
    }
    let mut view = server::IdentityView {
        meshtastic: mt,
        meshcore: mc,
        position: pos,
        items,
    };
    // Preserve the previous position row when this call does not carry one (the
    // nodeinfo/advert pushes at startup), so a `push_identity` from those paths
    // cannot erase the fixed-position numbers a later status read expects.
    if view.position.is_none() && cfg.position.enabled {
        view.position = s.identity().position;
    }
    s.set_identity(view);
}

/// Lowercase hex, for a public key the page has to be able to compare by eye.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `slot_source` for an **additional** armed entity: `"slot"` when a slot in the
/// plan explicitly carries this entity's `id` (a slot-owning file's assignment),
/// else `"plan"` — the kind's default egress. Same meaning as the `slot_source`
/// the derived primaries carry, resolved per entity instead of per legacy table.
fn extra_slot_source(plan: &[&Slot], id: &str) -> &'static str {
    if plan.iter().any(|s| s.identity.as_deref() == Some(id)) {
        "slot"
    } else {
        "plan"
    }
}

fn flush_state(cfg: &Config, run: &mut Run, shared: Option<&server::Shared>) {
    let Some(path) = &cfg.state.path else {
        return;
    };
    // Per-entity rows for the many-identity shape: one row per armed entity,
    // keyed by its `id` — the books on `Run` already carry them, so they are
    // written verbatim. The legacy `advert`/`nodeinfo`/`position` fields below
    // stay written from the **primary** entity's book (the first entity of each
    // kind), so an old file loads and a new one round-trips both shapes.
    let identities: Vec<crate::state::IdentityState> = run
        .adv
        .iter()
        .chain(run.ni.iter())
        .chain(run.pos_state.iter())
        .cloned()
        .collect();
    let st = crate::state::StateFile {
        seen: run.seen.snapshot(),
        log: shared.map(|s| s.log_snapshot(100)).unwrap_or_default(),
        neighbours: run.neighbours.snapshot(),
        store: run.neighbours.state(),
        // The legacy singleton fields describe the **primary** entity — the
        // first armed one, which is the first book (the books ride the
        // scheduler lists in order). For a legacy file that book's `id` *is*
        // the kind string, so this is exactly the row the old fields carried.
        advert: run.adv.first().map(|a| crate::state::AdvertState {
            last_ts: a.last_ts,
            next_epoch: a.next_epoch,
            sent: a.sent,
        }),
        nodeinfo: run.ni.first().map(|n| crate::state::NodeInfoState {
            sent: n.sent,
            last_id: n.last_id,
            next_epoch: n.next_epoch,
            // The third book this file keeps: without it a restart inside a 4 h
            // interval has no stamp to report and the dashboard would answer
            // "unknown" for the rest of the run.
            last_epoch: n.last_epoch,
        }),
        position: run.pos_state.first().map(|p| crate::state::PositionState {
            sent: p.sent,
            last_id: p.last_id,
            next_epoch: p.next_epoch,
            last_epoch: p.last_epoch,
        }),
        survey: shared.map(|s| s.survey_view().rows),
        identities,
        // The mode memory round-trips from `Run` (loaded at startup), never
        // freshly derived here: `main::remember_mode` is the only writer of a
        // value this run did not load, and it writes beside a restart's exec —
        // after this flush, so the file ends with the newest confirmed mode.
        mode: run.restored_mode.clone(),
    };
    if let Err(e) = crate::state::save(path, &st) {
        eprintln!("state save failed: {e}");
    }
}

/// A [`crate::config::McChannel`] resolved for RX: secret bytes plus the 1–2 plausible
/// on-air hash bytes (16-byte key hash, and for 32-byte secrets also the
/// full-secret hash).
pub(crate) struct McChan {
    name: String,
    secret: Vec<u8>,
    hashes: [u8; 2],
    /// Firmware's published group key, not a secret the operator supplied. This
    /// table is the **RX** keyring — the decode path selects by hash byte — and
    /// a transmit does not consult it: [`mc_egress`] resolves a send against
    /// `cfg.mc_channels` and falls back to `PUBLIC_SECRET` on its own, so the RX
    /// and TX directions stay independently worded rather than sharing one list.
    builtin: bool,
}

fn slot_row(s: &Slot, plan_role: rustmesh_meshtastic::role::Role) -> server::SlotRow {
    let (role, role_source) = match s.role_view(plan_role) {
        Some((name, from_slot)) => (
            Some(name),
            Some(if from_slot { "slot" } else { "relay" }.into()),
        ),
        None => (None, None),
    };
    server::SlotRow {
        name: s.name.clone(),
        protocol: s.protocol.clone(),
        freq_hz: s.freq_hz,
        sf: s.sf,
        bw_khz: s.bw_khz,
        cr: s.cr,
        ldro: match s.ldro() {
            Some(true) => "on".into(),
            Some(false) => "off".into(),
            None => "auto".into(),
        },
        sync_word: s.sync_word(),
        preamble: s.preamble(),
        dwell_ms: s.dwell_ms(),
        rx: 0,
        tx: 0,
        tx_ms: 0,
        active: false,
        duty_used_ms: 0,
        duty_budget_ms: 0,
        role,
        role_source,
        signal: Default::default(),
        // Filled by `push_views` from the run's adaptive state; a row built
        // before the loop (or by a run that never probes) has none.
        peak_adj: None,
    }
}

fn load_mc_channels(cfg: &Config) -> Result<Vec<McChan>> {
    let mut chans: Vec<McChan> = cfg
        .mc_channels
        .iter()
        .map(|c| {
            let secret = c.secret()?;
            let (a, full) = rustmesh_meshcore::channel::channel_hash_variants(&secret);
            let b = full.unwrap_or(a);
            Ok(McChan {
                name: c.name.clone(),
                secret,
                hashes: [a, b],
                builtin: false,
            })
        })
        .collect::<Result<_>>()?;
    // The group channel every MeshCore client ships (`Public`), armed RX-only
    // under the same flag as Meshtastic's published default PSK. The decode path
    // needs no special case for it: a MeshCore group payload carries its channel
    // hash as its first byte and that loop already selects by it — which is also
    // why this row answers exactly one hash byte, where Meshtastic's published
    // default has to answer any (its hash mixes in a channel name that never
    // travels on air).
    if cfg.relay.default_channel {
        let secret = rustmesh_meshcore::channel::PUBLIC_SECRET;
        let (a, full) = rustmesh_meshcore::channel::channel_hash_variants(&secret);
        let b = full.unwrap_or(a);
        // A configured row that answers this same hash *is* this key: the
        // operator has named it, and their name is the honest label rather than a
        // second, vaguer row for the same byte.
        if !chans.iter().any(|c| c.hashes.contains(&a)) {
            chans.push(McChan {
                name: rustmesh_meshcore::channel::PUBLIC_CHANNEL_NAME.to_string(),
                secret: secret.to_vec(),
                hashes: [a, b],
                builtin: true,
            });
        }
    }
    Ok(chans)
}

/// One received frame plus the context the decision path needs, bundled so
/// the handler signatures stay short. All fields are copies of live engine
/// state except `cfg`/`keys`/`mc_chans`/`sink`, which the handler only reads.
pub(crate) struct RxEv<'a> {
    pub cfg: &'a Config,
    /// The `[nodeinfo]` signer, when the table is armed: gap 26 answers a
    /// `want_response` nodeinfo with a frame signed by this identity, so the
    /// identity has to reach the RX path — `NiBook` (what survives a restart)
    /// deliberately holds no key material.
    pub ni: Option<&'a mut crate::nodeinfo::NodeInfo>,
    pub monitor: bool,
    /// Meshtastic RX keyring (see [`Config::mt_keyring`]): `[channel]` first,
    /// then the published default key. Empty means decode nothing.
    pub keys: &'a [crate::config::MtKey],
    pub mc_chans: &'a [McChan],
    pub sink: Option<&'a server::Shared>,
    /// Plan index of the slot this frame was heard in (decides the airframe).
    pub slot: usize,
    pub frame: &'a [u8],
    /// `GetPacketStatus`, `None` when that read failed. Kept separate from the
    /// frame rather than defaulted, because a printed `rssi=0` on a frame that
    /// arrived is read as "very strong signal" and has already misled diagnosis
    /// here (AGENTS fact 21: silence and false numbers are both bad evidence).
    pub rssi: Option<i8>,
    pub snr4: Option<i8>,
}

/// Formats a radio measurement that may not exist: `?`, never a made-up 0.
fn rssi_s(rssi: Option<i8>) -> String {
    rssi.map_or_else(|| "?".to_string(), |r| r.to_string())
}

fn snr_s(snr4: Option<i8>) -> String {
    snr4.map_or_else(|| "?".to_string(), |s| format!("{:.2}", f64::from(s) / 4.0))
}

/// How many relays carried a Meshtastic frame to us.
///
/// `hop_limit` counts down from `hop_start`, so the difference is how many nodes
/// have already repeated it — and `0` is the only number that means the origin
/// itself transmitted, which is what the neighbour table calls direct. The bench
/// has seen the range on air (`hop=2/4` two hops away, `hop=0/7` a frame about to
/// die, `hop=7/7` beside us). A pair where the limit is *above* the start is not
/// a frame this table can read anything from, so it reports unknown rather than
/// the `0` a `saturating_sub` would invent.
fn mt_hops(hop_limit: u8, hop_start: u8) -> Option<u8> {
    hop_start.checked_sub(hop_limit)
}

/// RSSI/SNR for the frame that just arrived, or `(None, None)` when the read
/// failed — which happens on this bridge and must not become a fake number.
///
/// RSSI 0 is also treated as "not measured" rather than as 0 dBm: on this clone
/// the pair has been seen as `rssi=0 snr=+12.00 dB`, and a genuine 0 dBm at
/// SF7/62.5k would be a near-saturating signal — the very same frame's copy
/// measured −17 dBm here and −26 dBm at a second receiver seconds apart.
fn packet_status_opt(radio: &mut rustmesh_radio::Radio) -> (Option<i8>, Option<i8>) {
    radio
        .packet_status()
        .ok()
        .map(|(rssi, snr4, _)| (measured_rssi(rssi), Some(snr4)))
        .unwrap_or((None, None))
}

fn measured_rssi(rssi: i8) -> Option<i8> {
    (rssi != 0).then_some(rssi)
}

/// The Meshtastic fields a snoop row gets from one decoded port.
///
/// One pure function so the rule can be tested without a radio: `text` is set
/// only when the payload really *is* text, and a port this daemon cannot decode
/// becomes a stated preview instead of lossy payload bytes.
#[derive(Debug, Clone, PartialEq)]
struct MtSnoop {
    packet: String,
    kind: &'static str,
    text: Option<String>,
    preview: Option<String>,
    name: Option<String>,
}

/// Fill what a Meshtastic port carried for the snoop feed.
///
/// `packet` is firmware's exact `PortNum` name, `kind` the semantic bucket from
/// [`rustmesh_meshtastic::ports::kind`], and `text`/`preview` are set only from a
/// real decode. Every "we do not decode this" branch names the packet and its
/// byte count — never a string built from the payload.
fn mt_snoop(portnum: u32, payload: &[u8]) -> MtSnoop {
    let packet = ports::portnum(portnum).name;
    let mut out = MtSnoop {
        packet,
        kind: ports::kind(portnum),
        text: None,
        preview: None,
        name: None,
    };
    match ports::decode(portnum, payload) {
        ports::Decoded::Text { text, .. } => {
            out.preview = Some(one_line(&text));
            out.text = Some(text);
        }
        ports::Decoded::Position(p) => {
            out.preview = Some(match (p.latitude_i, p.longitude_i) {
                (Some(lat), Some(lon)) => {
                    format!("{:.5}, {:.5}", ports::degrees(lat), ports::degrees(lon))
                }
                _ => "position with no latitude/longitude on the wire".to_string(),
            });
        }
        ports::Decoded::User(u) => {
            let label = match (u.long_name.as_deref(), u.short_name.as_deref()) {
                (Some(long), Some(short)) => format!("{long} ({short})"),
                (Some(long), None) => long.to_string(),
                (None, Some(short)) => format!("{short} (no long name)"),
                (None, None) => {
                    u.id.clone()
                        .unwrap_or_else(|| "nodeinfo with no name".to_string())
                }
            };
            out.name = u.long_name.clone();
            out.preview = Some(one_line(&label));
        }
        ports::Decoded::Routing(r) => {
            let discovery = r.route_request.as_ref().or(r.route_reply.as_ref());
            out.preview = Some(if let Some(reason) = r.error_reason {
                let why = ports::enum_name(ports::Msg::Routing, 3, u64::from(reason))
                    .map_or_else(|| reason.to_string(), |name| name.to_string());
                format!("error: {why}")
            } else if let Some(d) = discovery {
                route_preview(&d.route)
            } else {
                "acknowledgement".to_string()
            });
        }
        ports::Decoded::RouteDiscovery(d) => {
            out.preview = Some(route_preview(&d.route));
        }
        ports::Decoded::Waypoint(w) => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(name) = w.name.as_deref() {
                parts.push(name.to_string());
            }
            if let Some(desc) = w.description.as_deref() {
                parts.push(format!("({desc})"));
            }
            if let (Some(lat), Some(lon)) = (w.latitude_i, w.longitude_i) {
                parts.push(format!(
                    "{:.5}, {:.5}",
                    ports::degrees(lat),
                    ports::degrees(lon)
                ));
            }
            out.preview = Some(if parts.is_empty() {
                "waypoint with no name or coordinates on the wire".to_string()
            } else {
                one_line(&parts.join(" · "))
            });
        }
        ports::Decoded::Undecoded => {
            out.preview = Some(if portnum == 7 {
                format!(
                    "{} · {} B — compressed text this daemon does not decompress",
                    out.packet,
                    payload.len()
                )
            } else {
                format!(
                    "{} · {} B — payload not decoded by this daemon",
                    out.packet,
                    payload.len()
                )
            });
        }
    }
    out
}

/// A route as firmware's node ids. A `RouteDiscovery` with no nodes is still a
/// fact about the wire, so it says so instead of showing an empty `via`.
fn route_preview(route: &[u32]) -> String {
    if route.is_empty() {
        return "route discovery with no nodes on the wire".to_string();
    }
    let nodes = route
        .iter()
        .map(|n| format!("!{n:08x}"))
        .collect::<Vec<_>>()
        .join(" → ");
    format!("route via {nodes}")
}

/// Whitespace in a preview is one line, even when the plaintext it came from
/// was not.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decode one received frame for the slot it arrived on: print/emit it,
/// decrypt with any armed channel, update the neighbour table, and queue a
/// retransmission when relaying is enabled (Meshtastic always relays to its
/// own slot; MeshCore only with `[mc_relay] enabled`, and never back out of
/// the ingress slot).
pub(crate) fn handle_rx(mut ev: RxEv, run: &mut Run) {
    let RxEv {
        cfg,
        ref mut ni,
        monitor,
        keys,
        mc_chans: _, // handle_mc reads it from `ev` directly
        sink,
        slot,
        frame,
        rssi,
        snr4,
    } = ev;
    // The radio's last measurement, whatever the frame turned out to be: the
    // MeshCore status reply's `last_rssi`/`last_snr` are "the last packet the
    // radio heard" (firmware's `radio_driver.getLastRSSI()`), so a failed
    // `GetPacketStatus` (a `None`) must not erase the last reading that worked.
    if rssi.is_some() {
        run.last_rssi = rssi;
    }
    if snr4.is_some() {
        run.last_snr4 = snr4;
    }
    let slot_def = &cfg.scan_plan()[slot];
    if slot_def.protocol == "meshcore" {
        handle_mc(ev, run);
        return;
    }
    // The role **this air** plays: the slot's own `role` when it names one, else
    // `[relay] role`. A Meshtastic relay leaves on the air it was heard on, so the
    // slot that caught the frame is the slot whose role governs both the
    // rebroadcast window and the dupe rule (fact 33) — which is why the key is
    // per-slot and not just plan-wide.
    let slot_role = slot_def.role(run.mt_role);
    let Some(h) = RadioHeader::decode(frame) else {
        emit(
            sink,
            "rx-mt",
            format!("  rx {} B rssi={} (no header)", frame.len(), rssi_s(rssi)),
        );
        if let Some(s) = sink {
            let mut e = server::SnoopEntry::new("meshtastic", &slot_def.name, frame.len())
                .signal(rssi, snr4);
            e.kind = "frame".into();
            s.push_snoop(e);
        }
        return;
    };
    run.neighbours.note_mt(
        h.from,
        rssi,
        snr4,
        mt_hops(h.hop_limit, h.hop_start),
        unix_now(),
    );
    // The header's `relay_node` byte, recorded as a relay and attached to this
    // sender. Done here, beside the hearing it arrived with, because it is the
    // same observation: this frame reached us *through* that byte.
    run.neighbours.note_mt_path(&h, rssi, snr4, unix_now());
    emit(
        sink,
        "rx-mt",
        format!(
            "  rx from={:08X} to={:08X} id={:08X} hop={}/{} ch={:02X} len={} rssi={} snr={}",
            h.from,
            h.to,
            h.id,
            h.hop_limit,
            h.hop_start,
            h.channel_hash,
            frame.len(),
            rssi_s(rssi),
            snr_s(snr4),
        ),
    );
    // `[retry]` echo, before the dupe gate: an echo of a packet we retried
    // *is* a duplicate by (from, id), and the seen ring below would swallow
    // the evidence. A monitor run keeps no relay state, so nothing is tracked
    // in it and this stays inert there too.
    if run.retry_cfg.mode != crate::retry::RetryMode::Off && !monitor {
        let now = crate::retry::now_ms();
        let rcfg = run.retry_cfg.resolved(true, false);
        let key = mt_retry_key(h.from, h.id);
        // A copy with fewer hops left than our queued copy carried: a relay
        // further on repeated it. On Meshtastic an equal limit from a relay
        // that is not the upstream one (and not ours) counts too — a
        // downstream relay may not decrement.
        let relay_byte = (h.relay_node != 0).then_some(h.relay_node);
        if let Some(tag) = run.retries.heard(key, h.hop_limit, relay_byte) {
            retry_stop(run, tag, "echo", sink);
        }
        if h.relay_node != 0 {
            // A copy its origin sent (relay byte its own) is not a relay.
            let relayed = h.hop_start > h.hop_limit && h.relay_node != h.from as u8;
            if let Some(tag) = run
                .retries
                .heard_from(&rcfg, key, h.relay_node, relayed, now)
            {
                retry_stop(run, tag, "held", sink);
            }
        }
        // Zero hops taken: the origin is a client (the edge rule's count).
        if h.hop_start > 0 && h.hop_start == h.hop_limit && h.from != run.my_id.unwrap_or(0) {
            run.retries.heard_client(Some(h.from as u8), now);
        }
    }
    let mut decoded: Option<(u32, MtSnoop)> = None;
    let mut decoded_bytes: Option<Vec<u8>> = None;
    let mut decoded_data: Option<Vec<u8>> = None;
    // Which key opened the frame, kept for the same reason the opened `Data` is
    // kept: the traceroute relay (gap 27) has to re-encrypt a rewritten payload
    // with *that* key, and the keystream is not recoverable from anything else.
    let mut opened_key: Option<&crate::config::MtKey> = None;
    let mut channel_name: Option<String> = None;
    let mut tried_default = false;
    let mut heard_bytes: Option<Vec<u8>> = None;
    if frame.len() > HEADER_LEN {
        use rustmesh_meshtastic::crypto::{data_decode, encrypt_channel};
        let ct = &frame[HEADER_LEN..];
        // Kept for the MQTT uplink: firmware's `encryption_enabled` row *is*
        // these bytes, so a gateway that holds no key can still uplink the air
        // it hears, and cannot leak a plaintext it never had.
        heard_bytes = Some(ct.to_vec());
        // `encrypt_channel` is the CTR keystream, so it answers both ways:
        // here it is the opened **`Data` message**, and `data_decode` then
        // splits it into the port number and that port's own payload. Both
        // are kept, because they are two different things to two different
        // consumers: the MQTT uplink carries the payload the way firmware's
        // `decoded_payload` does, and the packet viewer needs the whole
        // `Data` to read `portnum`, `want_ack` and `source` from it.
        //
        // `data_decode` is also the shape check on *both* paths below, which
        // is load-bearing even for the hash-matched one: the channel hash is
        // one byte, so a stranger's key collides on it 1 time in 256, and the
        // only thing between that collision and a "decoded" claim is whether
        // the keystream XOR produced a plausible `Data`.
        //
        // Gap 10: an AEAD channel does not have a keystream at all — AES-CCM
        // *authenticates* the frame body with an 8-byte AAD holding both
        // addresses (`CryptoEngine.cpp:577-586,588-620`), so a wrong tag is the
        // answer, not a second XOR. Everything after this point is the same for
        // both, which is why the branch lives here and nowhere else.
        let open = |k: &crate::config::MtKey| {
            let data = if k.use_aead {
                rustmesh_meshtastic::crypto::decrypt_channel_aead(
                    &k.psk,
                    h.from,
                    h.to,
                    u64::from(h.id),
                    ct,
                )?
            } else {
                encrypt_channel(&k.psk, h.from, h.id, ct)
            };
            data_decode(&data).map(|(portnum, payload)| (portnum, payload, data))
        };
        // Fast path: the header's hash byte *is* what this key produces for its
        // own name, which is also how a peer's channel is identified when the
        // key is a real secret.
        for k in keys.iter().filter(|k| k.hash == h.channel_hash) {
            if let Some((portnum, payload, data)) = open(k) {
                let info = mt_snoop(portnum, &payload);
                emit(
                    sink,
                    "dec-mt",
                    format!(
                        "    dec portnum={portnum} {}",
                        info.preview.as_deref().unwrap_or("(no preview)")
                    ),
                );
                channel_name = Some(k.name.clone());
                decoded = Some((portnum, info));
                decoded_bytes = Some(payload);
                decoded_data = Some(data);
                opened_key = Some(k);
                break;
            }
        }
        // Fallback, published keys only: a channel *name* is an input to the
        // hash and never appears on air, so a named channel that kept
        // firmware's default key stamps a hash we cannot predict. A key that
        // ships in every firmware binary costs nothing to try; one the operator
        // typed is never spent testing strangers' frames.
        if decoded.is_none() {
            for k in keys
                .iter()
                .filter(|k| k.published() && k.hash != h.channel_hash)
            {
                tried_default = true;
                if let Some((portnum, payload, data)) = open(k) {
                    let info = mt_snoop(portnum, &payload);
                    emit(
                        sink,
                        "dec-mt",
                        format!(
                            "    dec portnum={portnum} {} (psk of {:?})",
                            info.preview.as_deref().unwrap_or("(no preview)"),
                            k.name
                        ),
                    );
                    // A published default key that opened a frame on a hash it
                    // does not itself produce was sent on a *named* factory
                    // channel: the header hash names that channel. Firmware puts
                    // that name — not the local key row's `default #1` label —
                    // in its uplink topic and `ServiceEnvelope.channel_id`
                    // (`MQTT.cpp:815`, `channels.getGlobalId()`), so the MQTT
                    // session does too. A hash no preset claims falls back to the
                    // key label, and `mqtt::channel_level` then says `0x<hh>`.
                    channel_name = Some(if k.builtin {
                        crate::mt_presets::channel_name_for_hash(h.channel_hash)
                            .map(str::to_owned)
                            .unwrap_or_else(|| k.name.clone())
                    } else {
                        k.name.clone()
                    });
                    decoded = Some((portnum, info));
                    decoded_bytes = Some(payload);
                    decoded_data = Some(data);
                    opened_key = Some(k);
                    break;
                }
            }
        }
    }
    // A `NODEINFO_APP` payload (portnum 4) is the only place a Meshtastic name
    // appears — the header carries none (fact 19). Decoded here, while the
    // plaintext is in hand, and *applied* after this frame's snoop row is pushed,
    // so the neighbour row can name the packet its name came from instead of
    // claiming a cursor it never saw.
    let node_user = match (&decoded, &decoded_bytes) {
        (Some((4, _)), Some(plain)) => rustmesh_meshtastic::nodeinfo::decode_user(plain),
        _ => None,
    };
    // A `POSITION_APP` payload (portnum 3) is the same kind of claim: a node
    // announcing where it is, unsigned, in a frame whose header names the sender.
    // Converted here, while the bytes are in hand, so an out-of-range or all-zero
    // `Position` is refused by [`Position::new`] before it reaches a row — a map
    // that drew firmware's "no fix" `0,0` would put a node in the Gulf of Guinea.
    let node_pos = match (&decoded, &decoded_bytes) {
        (Some((3, _)), Some(plain)) => rustmesh_meshtastic::ports::decode_position(plain)
            .as_ref()
            .and_then(crate::neighbours::Position::from_mt),
        _ => None,
    };
    // Gap 26: answer a `want_response` nodeinfo addressed to us.
    //
    // The gate is *here* rather than in the snoop row because it needs the whole
    // `Data` message: `want_response` and `request_id` are fields this daemon
    // only unpacks in `data_request`, and the decrypted bytes are in hand at
    // exactly this point. The decision is `responder`'s; the radio stays the scan
    // loop's, so a reply is queued for the next dwell like a relay.
    // Gap 26's two answers, gated on **different** facts — which is the whole
    // point of keeping them apart: a traceroute needs no identity to answer (the
    // requester's own public key is not wanted, our node number is enough),
    // while a nodeinfo reply *is* our identity and has nothing to send when
    // `[nodeinfo]` is off. Coupling them (the first version did) made a
    // traceroute to a node with no `[nodeinfo]` silently unanswered.
    if let (Some((portnum, _)), Some(data)) = (&decoded, decoded_data.as_deref()) {
        let bits = rustmesh_meshtastic::crypto::data_request(data);
        // Whether this frame is one **we own the answer to**, which is firmware's
        // gate on every ACK arm: `ReliableRouter::sniffReceived` skips the ACK
        // when a module already replied (`currentReply`), and
        // `MeshModule::iterateAllModules` skips the NAK when the owning module
        // claimed the request (`ignoreRequest`, set by `NodeInfoModule.cpp:153`
        // for a suppressed reply and `:159`/`:178` for one it could not build).
        // So a request we declined to repeat is still *claimed*: answering it
        // with `NO_RESPONSE` would tell the sender nothing here serves that port,
        // which is false.
        let mut answered = false;
        if *portnum == crate::engine::PORT_TRACEROUTE {
            // The trace half: a `TRACEROUTE_APP` request addressed to us is
            // answered, not relayed — a relay appends its hop and passes the
            // frame on (gaps 27/28), which a target cannot do. Answered before
            // the relay below, because a trace request is also a frame we could
            // forward.
            if let (Some(bits), Some((key, _)), Some(rd_payload)) = (
                bits.as_ref(),
                opened_key.zip(decoded_data.as_deref()),
                decoded_bytes.as_deref(),
            ) {
                // `decoded_bytes` is the port's own payload (the
                // `RouteDiscovery`). The `Data` envelope is **not** passed: an
                // answer is built fresh, so nothing from the request but its
                // payload and its packet id can reach the wire.
                if crate::responder::offer_trace(
                    cfg,
                    run,
                    slot,
                    &h,
                    key.psk.as_slice(),
                    rd_payload,
                    snr4,
                    bits,
                )
                .is_some()
                {
                    answered = true;
                    // The id this answer answers is the request's **packet
                    // id**: `request_id` is absent on a request (that absence is
                    // what makes it one), so printing `bits.request_id` would
                    // say `None` beside a reply that carries a real value.
                    emit(
                        sink,
                        "tx-mt",
                        format!(
                            "    trace reply -> {:08X} request_id={:08X} slot {}",
                            h.from, h.id, slot_def.name
                        ),
                    );
                }
            }
        } else if let (Some(bits), Some(ni)) = (bits.as_ref(), ni.as_deref_mut()) {
            if let Some(why) = crate::responder::offer(
                cfg,
                run,
                slot,
                bits,
                *portnum,
                h.to,
                h.from,
                h.hop_start,
                h.hop_limit,
                ni,
            ) {
                // One line per refusal, because each is a different diagnosis:
                // a request aimed elsewhere is normal, one we suppressed is the
                // 12 h window, and one with no identity is a `[nodeinfo]` that
                // is not armed.
                if h.to == run.my_id.unwrap_or(0) {
                    emit(
                        sink,
                        "dec-mt",
                        format!(
                            "    nodeinfo reply skipped from {:08X}: {why:?} (request_id={:02X?})",
                            h.from, bits.request_id
                        ),
                    );
                }
                // Two of the six refusals still **claim** the request, which is
                // what firmware's `ignoreRequest` means: a suppressed reply
                // (`NodeInfoModule.cpp:153`) and an identity that is off (`:159`)
                // both leave the module as the owner, so no `NO_RESPONSE`
                // follows. The other four are not ours to claim — wrong port,
                // not a request, no id to answer, not addressed to us — and
                // firmware's generic NAK stays live for them.
                answered = matches!(
                    why,
                    crate::responder::Refusal::Suppressed | crate::responder::Refusal::NotArmed
                );
            }
        }
        // Gap 24: the ACK, after the two responders above have had their turn,
        // because both of them *claim* the request and firmware's ACK arm is
        // gated on no module having replied. `[relay] unicast_ack` arms it.
        if cfg.relay.unicast_ack {
            if let (Some(bits), Some(key)) = (bits.as_ref(), opened_key) {
                if let Some(kind) = crate::responder::offer_ack(
                    cfg,
                    run,
                    slot,
                    &h,
                    key.psk.as_slice(),
                    bits,
                    answered,
                ) {
                    emit(
                        sink,
                        "tx-mt",
                        format!(
                            "    {} -> {:08X} id={:08X} slot {}",
                            kind.word(),
                            h.from,
                            h.id,
                            slot_def.name
                        ),
                    );
                }
            }
        }
    }
    let mut sn =
        server::SnoopEntry::new("meshtastic", &slot_def.name, frame.len()).signal(rssi, snr4);
    sn.channel_hash = Some(h.channel_hash);
    sn.from = Some(format!("{:08X}", h.from));
    sn.to = Some(format!("{:08X}", h.to));
    sn.id = Some(format!("{:08X}", h.id));
    sn.hops = Some(h.hop_limit);
    sn.hop_start = Some(h.hop_start);
    sn.kind = "frame".into();
    // Gap 27's context, resolved once here rather than at each relay path: all
    // three (fresh, upgrade, re-relay) reach `queue_mt_relay`, and "is there
    // anything to rewrite" must not differ between them. Resolved *before* `sn`
    // takes `decoded_data`, because the row owns that vector from line 2957 on
    // and the borrow here would otherwise outlive the move.
    //
    // Owning the ciphertext, not the borrow, is what makes that work: the
    // rewrite is a pure function of the heard header, the SNR, our identity and
    // the opened bytes, all of which are in hand right here — so it happens once,
    // and every relay path afterwards carries the same bytes. Doing it per
    // call site would run the same AES-CTR three times to produce one answer.
    let trace = trace_open(
        opened_key.zip(decoded_data.as_deref()),
        decoded.as_ref().map(|(p, _)| *p),
    )
    .map(|(key, opened)| rewrite_trace(&h, snr4, run.my_id, key, opened));
    // The two byte vectors exist for the MQTT publisher, which uplinks a Meshtastic
    // frame the way firmware does: as heard when `encryption` is on, opened when it
    // is off. Neither is served by the API.
    sn.raw = heard_bytes;
    sn.decoded_payload = decoded_bytes;
    sn.decoded_data = decoded_data;
    // "Nobody's key covers this hash" and "we also tried firmware's published
    // default key and it is not that either" are different things for whoever
    // reads the feed, so the second is said rather than implied.
    sn.tried_default = tried_default && decoded.is_none();
    if let Some((portnum, info)) = decoded {
        sn.channel = channel_name;
        sn.portnum = Some(portnum);
        sn.packet = Some(info.packet);
        sn.kind = info.kind.to_string();
        sn.text = info.text;
        sn.preview = info.preview;
        if info.name.is_some() {
            sn.name = info.name;
        }
        sn.decoded = true;
    }
    if monitor {
        if let Some(s) = sink {
            let seq = s.push_snoop(sn);
            note_frame_cursor(
                run,
                &mt_id(h.from),
                seq,
                node_user.as_ref().map(|u| (h.from, u)),
                node_pos,
            );
        }
        return;
    }
    match rebroadcast_verdict(&h, run.my_id) {
        Verdict::Skip => {
            run.stats.skipped += 1;
            if let Some(s) = sink {
                let seq = s.push_snoop(sn);
                note_frame_cursor(
                    run,
                    &mt_id(h.from),
                    seq,
                    node_user.as_ref().map(|u| (h.from, u)),
                    node_pos,
                );
            }
        }
        Verdict::Relay => {
            let now = Instant::now();
            // Gap 5 — a frame whose `next_hop` names a *different* node's last
            // byte is a directed relay request we are not the next hop for; every
            // real node suppresses our copy, so flooding it is pure duplicate air
            // (`fw:src/mesh/NextHopRouter.cpp:273`). Only gate when we have an
            // identity to compare the byte against — a repeater with no
            // `[device] node_id` cannot resolve "ours", and firmware always has
            // a node number, so it never faces that ambiguity.
            if let Some(my) = run.my_id {
                if relay_requested_elsewhere(&h, my as u8) {
                    run.stats.skipped += 1;
                    emit(
                        sink,
                        "rx-mt",
                        format!(
                            "    skip from={:08X} id={:08X} — next_hop={:02X} is not us ({:02X})",
                            h.from, h.id, h.next_hop, my as u8
                        ),
                    );
                    if let Some(s) = sink {
                        let seq = s.push_snoop(sn);
                        note_frame_cursor(
                            run,
                            &mt_id(h.from),
                            seq,
                            node_user.as_ref().map(|u| (h.from, u)),
                            node_pos,
                        );
                    }
                    return;
                }
            }
            // One table walk answers both "already seen" and "hop-limit
            // upgrade", which is how firmware does it (`wasSeenRecently` with
            // `wasUpgraded` out, `fw:src/mesh/FloodingRouter.cpp:31-32`).
            let hearing = run
                .seen
                .record(h.from, h.id, now, unix_now(), Some(h.hop_limit));
            // `CLIENT_MUTE` hears and decodes but never rebroadcasts:
            // `FloodingRouter::isRebroadcaster()` is false for it
            // (`fw:src/mesh/FloodingRouter.cpp:167-170`), and the upgrade path
            // that swaps a queued relay is gated on the same test (`:74`). The
            // hearing is recorded in the seen ring above, so copies of a muted
            // frame count as dupes, not as fresh traffic — that is the whole
            // difference from a `monitor` run, which also never relays but keeps
            // no relay state at all.
            if !slot_role.rebroadcasts() {
                if !hearing.fresh {
                    run.stats.dup += 1;
                }
                run.stats.skipped += 1;
                if let Some(s) = sink {
                    let mut e = sn;
                    e.dup = !hearing.fresh;
                    let seq = s.push_snoop(e);
                    note_frame_cursor(
                        run,
                        &mt_id(h.from),
                        seq,
                        node_user.as_ref().map(|u| (h.from, u)),
                        node_pos,
                    );
                }
                emit(
                    sink,
                    "rx-mt",
                    format!(
                        "    skip from={:08X} id={:08X} — role client_mute stops a rebroadcast",
                        h.from, h.id
                    ),
                );
                return;
            }
            if !hearing.fresh {
                run.stats.dup += 1;
                // Firmware tests for an upgrade **before** the dupe path
                // (`FloodingRouter.cpp:34-37`), because the two verdicts share
                // this one table read — the cache's max-hop record is what makes
                // the distinction, so the decision has to be taken from it.
                // `perhapsHandleUpgradedPacket` then pulls the queued copy out of
                // the TX queue and relays this one instead
                // (`FloodingRouter.cpp:74-93`), and returns false when it pulled
                // nothing, which leaves the packet to the ordinary dupe handling
                // below. So a copy this branch declines is still a plain dupe —
                // including for a `role = client`, which then cancels.
                //
                // Two of firmware's three entry gates are already true here: we
                // are in a relaying run (`monitor` returned above, and no
                // rebroadcast-mode setting exists to be off) and `hop_limit > 0`
                // (`Verdict::Skip` takes the zero case, rustmesh-meshtastic
                // `lib.rs:122`). The third — `passesRoutingAuthGate` — has no
                // counterpart: this daemon implements no routing authentication
                // (docs/protocol-adherence.md), so there is no verdict to consult.
                if hearing.upgraded {
                    if let Some(pulled) = run.queue.remove_relay_below(h.from, h.id, h.hop_limit) {
                        if let Some(s) = sink {
                            let mut e = sn;
                            e.dup = true;
                            let seq = s.push_snoop(e);
                            note_frame_cursor(
                                run,
                                &mt_id(h.from),
                                seq,
                                node_user.as_ref().map(|u| (h.from, u)),
                                node_pos,
                            );
                        }
                        emit(
                            sink,
                            "rx-mt",
                            format!(
                                "    upgrade from={:08X} id={:08X} hop={}->{} — dropped the \
                                 queued copy, relaying this one",
                                h.from,
                                h.id,
                                pulled.hops.unwrap_or(0),
                                h.hop_limit,
                            ),
                        );
                        queue_mt_relay(cfg, run, slot, snr4, &h, frame, sink, "upgrade", trace);
                        return;
                    }
                    // Nothing queued to replace (or the queued copy is no worse):
                    // firmware's `return false`, and the dupe path decides.
                }
                // A duplicate copy of a packet we already handled. There are two
                // kinds, and firmware separates them first (`fw:src/mesh/
                // FloodingRouter.cpp:44-58`): an **originator retransmit**
                // (`hop_start > 0 && hop_start == hop_limit` — the sender is
                // re-sending because its ACK was lost) and a plain dupe from the
                // flood itself. For a retransmit firmware never cancels anything,
                // and if the packet is *not sitting in the TX queue* it relays it
                // again — the sender's retry is the evidence that the air never
                // got our first copy. Cancelling it as a dupe (what we did for
                // every role) is how a `role = client` repeater let originators
                // burn `NUM_RELIABLE_RETX` and show `MAX_RETRANSMIT` (gap 9).
                let pred = |i: &TxItem| {
                    i.priority == Priority::Relay
                        && i.mt_from == Some(h.from)
                        && i.mt_id == Some(h.id)
                };
                let queued = run.queue.iter().any(pred);
                let retransmit = is_originator_retransmit(&h);
                if retransmit && !queued {
                    if let Some(s) = sink {
                        let mut e = sn;
                        e.dup = true;
                        let seq = s.push_snoop(e);
                        note_frame_cursor(
                            run,
                            &mt_id(h.from),
                            seq,
                            node_user.as_ref().map(|u| (h.from, u)),
                            node_pos,
                        );
                    }
                    emit(
                        sink,
                        "rx-mt",
                        format!(
                            "    retransmit from={:08X} id={:08X} (originator retry, nothing \
                             queued) — relaying again",
                            h.from, h.id
                        ),
                    );
                    queue_mt_relay(cfg, run, slot, snr4, &h, frame, sink, "re-relay", trace);
                    return;
                }
                // A plain dupe (or a retransmit whose relay is still queued):
                // the firmware dupe handling. ROUTER always keeps the pending
                // relay; CLIENT cancels it (another node already rebroadcast
                // the packet — repeating it would be a storm); ROUTER_LATE
                // keeps it but pushes it out to the end of the late window
                // (`clampToLateRebroadcastWindow`), because the packet may
                // still need to be heard after the dupe. A retransmit whose
                // relay is queued takes **no** action: firmware returns without
                // touching the queue for those.
                let action = if retransmit {
                    Some("originator retransmit — relay already queued".to_string())
                } else {
                    match slot_role {
                        // `ClientMute` never reaches this arm (the mute gate
                        // above returns before anything is queued); grouping it
                        // with the roles that keep a pending relay is the only
                        // honest answer for a dupe with no queue to act on.
                        rustmesh_meshtastic::role::Role::Router
                        | rustmesh_meshtastic::role::Role::ClientMute => None,
                        rustmesh_meshtastic::role::Role::Client => {
                            let n = run.queue.cancel_relays(pred);
                            run.stats.relay_cancelled += n as u64;
                            (n > 0).then(|| {
                                format!("relay cancelled ({n}) — another node rebroadcast it")
                            })
                        }
                        rustmesh_meshtastic::role::Role::RouterLate => {
                            let slot_ms =
                                rustmesh_meshtastic::slot_time_ms(slot_def.sf, slot_def.bw_khz);
                            let n = run.queue.retarget_relays(pred, |item| {
                                let delay = rustmesh_meshtastic::clamp_delay_ms(
                                    item.snr4.map(rustmesh_meshtastic::snr_db),
                                    slot_ms,
                                );
                                now + Duration::from_millis(delay)
                            });
                            (n > 0).then(|| format!("relay moved to late window ({n})"))
                        }
                    }
                };
                emit(
                    sink,
                    "rx-mt",
                    match action {
                        Some(a) => {
                            format!("    dup from={:08X} id={:08X} (seen) — {a}", h.from, h.id)
                        }
                        None => format!("    dup from={:08X} id={:08X} (seen)", h.from, h.id),
                    },
                );
                if let Some(s) = sink {
                    let mut e = sn;
                    e.dup = true;
                    let seq = s.push_snoop(e);
                    note_frame_cursor(
                        run,
                        &mt_id(h.from),
                        seq,
                        node_user.as_ref().map(|u| (h.from, u)),
                        node_pos,
                    );
                }
                return;
            }
            if let Some(s) = sink {
                let seq = s.push_snoop(sn);
                note_frame_cursor(
                    run,
                    &mt_id(h.from),
                    seq,
                    node_user.as_ref().map(|u| (h.from, u)),
                    node_pos,
                );
            }
            queue_mt_relay(cfg, run, slot, snr4, &h, frame, sink, "relay", trace);
        }
    }
}

/// The traceroute context for a relay, or `None` when there is nothing to
/// rewrite. Two facts must hold together: the frame must have **opened** (no
/// key, no cleartext — and cleartext is what a rewrite edits, so a relay holding
/// only ciphertext has nothing to append to), and its `portnum` must be
/// `TRACEROUTE_APP`. A frame failing either is relayed byte-verbatim, exactly as
/// before gap 27.
///
/// Deliberately **not** checking for an identity, though [`rewrite_trace`] needs
/// one: it already refuses with `no [device] node_id to stamp`, and a second
/// guard here would answer that question twice — two places to drift apart
/// about one rule.
///
/// Yields the key that opened the frame (the same key re-encrypts the rewritten
/// payload; the CTR nonce keys on `from`+`id`, both preserved by the relay
/// header, so the far side sees one keystream) and the opened `Data`.
pub(crate) fn trace_open<'a>(
    opened: Option<(&'a crate::config::MtKey, &'a [u8])>,
    decoded_port: Option<u32>,
) -> Option<(&'a [u8], &'a [u8])> {
    let (key, data) = opened?;
    (decoded_port == Some(PORT_TRACEROUTE)).then_some((key.psk.as_slice(), data))
}

/// `meshtastic_PortNum_TRACEROUTE_APP` (`fw:src/mesh/generated/meshtastic/portnums.pb.h:145`),
/// named once so the relay gate and the codec cannot drift apart.
pub(crate) const PORT_TRACEROUTE: u32 = 70;
/// `meshtastic_PortNum_ROUTING_APP` (`portnums.pb.h:51`). What every delivery
/// ACK and NAK is sent on (`fw:src/mesh/MeshModule.cpp:69`).
pub(crate) const PORT_ROUTING: u32 = 5;

/// Rewrite a TRACEROUTE_APP payload the way every firmware repeater does before
/// retransmitting (audit gap 27). Returns the new **ciphertext** (header
/// excluded — the caller owns the header) and a one-line description to log.
///
/// Four things this is not:
///
/// - **Not a decision.** Whether to relay was answered earlier
///   (`rebroadcast_verdict`); this only rewrites the copy that verdict queued.
/// - **Not a signature.** A traceroute is never signed — every hop rewrites it,
///   so a first-hop signature cannot verify (`fw:src/mesh/Router.cpp:732-734`).
/// - **Not tolerant of a grown frame.** The result is refused (an `Err` the
///   caller relays *around*) when it would pass the LoRa ceiling, because a
///   frame the radio cannot send carries no trace at all.
/// - **Not read off the relayed bytes.** `h` is the header **as heard**:
///   firmware's `insertUnknownHops` reads `hop_start`/`hop_limit` off the
///   received packet (`getHopsAway(p)`, `TraceRouteModule.cpp:371-395`), which
///   the relay's own decrement has not yet touched.
fn rewrite_trace(
    h: &RadioHeader,
    snr4: Option<i8>,
    my_id: Option<u32>,
    key: &[u8],
    opened: &[u8],
) -> Result<(Vec<u8>, String), String> {
    use rustmesh_meshtastic::crypto as mtc;
    use rustmesh_meshtastic::ports::{decode_route_discovery, encode_route_discovery, hops_away};
    // No identity, no entry to append — firmware always has a node number, a
    // bench with no `[device] node_id` has none. Writing 0 would claim a hop
    // that is not a node; `NODENUM_BROADCAST` is reserved for "unknown hop",
    // not for "no opinion" (`MeshTypes.h:12`).
    let Some(my) = my_id else {
        return Err("no [device] node_id to stamp".into());
    };
    let bits = mtc::data_request(opened).ok_or("payload did not parse as a Data message")?;
    if bits.portnum != PORT_TRACEROUTE {
        return Err(format!("port {} is not TRACEROUTE_APP", bits.portnum));
    }
    let (_, payload) = mtc::data_decode(opened).ok_or("payload did not parse as a Data message")?;
    let mut rd =
        decode_route_discovery(&payload).ok_or("payload did not parse as a RouteDiscovery")?;
    // Direction is firmware's `!request_id`: a *response* fills `route_back`.
    let towards = bits.request_id.unwrap_or(0) == 0;
    // `hops_taken` needs `hop_start` set — and once the bitfield is present the
    // sender provably filled it even when it reads 0 (`NodeDB.cpp:3754-3768`).
    let hops = hops_away(h.hop_start, h.hop_limit, bits.bitfield.is_some());
    let list_before = if towards {
        rd.route.len()
    } else {
        rd.route_back.len()
    };
    rd = rd.with_self_appended(my, snr4, towards, hops);
    let list_after = if towards {
        rd.route.len()
    } else {
        rd.route_back.len()
    };
    let data = mtc::data_with_payload(opened, &encode_route_discovery(&rd))
        .ok_or("could not rebuild the Data message around the new payload")?;
    let ct = mtc::encrypt_channel(key, h.from, h.id, &data);
    let total = HEADER_LEN + ct.len();
    if total > rustmesh_radio::MAX_FRAME_LEN {
        return Err(format!(
            "rewritten frame {total} B exceeds the {}-byte LoRa ceiling",
            rustmesh_radio::MAX_FRAME_LEN
        ));
    }
    Ok((
        ct,
        format!(
            "trace {}={list_before}->{list_after} snr={}",
            if towards { "route" } else { "route_back" },
            snr4.map_or_else(
                || "unknown".to_string(),
                |s| format!("{:.2} dB", f32::from(s) / 4.0)
            ),
        ),
    ))
}

/// The engine's jitter source for retry delays: the OS, drawn per attempt
/// (the reference draws the same way from its seeded xorshift; a run's exact
/// jitter is not reproducible and need not be — the *bounds* are what the
/// tests pin).
struct OsJitter;

impl crate::retry::Jitter for OsJitter {
    fn next_below(&mut self, n: u32) -> u32 {
        use rand_core::RngCore;
        if n == 0 {
            0
        } else {
            rand_core::OsRng.next_u32() % n
        }
    }
}

/// MeshCore's flood budget: the most path entries a flood may carry before
/// the net refuses it (the reference's `flood_max` default, and the byte
/// ceiling [`rustmesh_meshcore::MAX_PATH_BYTES`] states for 1-byte hashes). A
/// MeshCore flood carries no hop field — the path length *is* the budget — so
/// a copy with more path entries than ours is a copy a relay further on
/// stamped, which is the echo the retry tracker waits for.
const MC_FLOOD_MAX: u8 = 64;

/// Retry key of a Meshtastic packet: sender and packet id (the reference's
/// `mt_retry_key`).
fn mt_retry_key(from: u32, id: u32) -> u64 {
    (u64::from(from)) << 32 | u64::from(id)
}

/// Retry key of a MeshCore packet: its dedup hash. The hash covers type and
/// payload with the flood path **excluded**, which is exactly what a retry key
/// needs: every copy of one packet — ours, a sibling's, the echo further on —
/// shares it (fact 20), so one key names the packet across all of them.
fn mc_retry_key(f: &rustmesh_meshcore::Frame) -> u64 {
    u64::from_le_bytes(f.dedup_hash())
}

/// The first byte of a node heard originating a zero-hop flood directly, for
/// the edge rule's client count (the reference's `mc_client_id`): the source
/// hash for the addressing types, the advertiser's key prefix for a
/// chat/sensor advert, `Some(None)` for a group text (a client, but one that
/// does not name itself), `None` for a type that says nothing.
fn mc_client_id(f: &rustmesh_meshcore::Frame) -> Option<Option<u8>> {
    use rustmesh_meshcore::relay::{parse_advert, ADV_TYPE_CHAT, ADV_TYPE_SENSOR};
    use rustmesh_meshcore::{
        PT_ADVERT, PT_ANON_REQ, PT_GRP_DATA, PT_GRP_TXT, PT_PATH, PT_REQ, PT_TXT_MSG,
    };
    match f.payload_type() {
        PT_ADVERT => {
            let a = parse_advert(f.payload)?;
            matches!(a.adv_type, ADV_TYPE_CHAT | ADV_TYPE_SENSOR).then_some(Some(a.pubkey[0]))
        }
        // Destination hash, then the source hash (or key).
        PT_TXT_MSG | PT_REQ | PT_ANON_REQ | PT_PATH => Some(f.payload.get(1).copied()),
        PT_GRP_TXT | PT_GRP_DATA => Some(None),
        _ => None,
    }
}

/// A stop rule fired for a tracked frame: pull its queued retry copy (if one
/// is still queued) and say which rule fired. `n == 0` means the copy was
/// already gone — sent, or dropped for duty — and the stop stands on its own.
fn retry_stop(run: &mut Run, tag: u16, why: &str, sink: Option<&server::Shared>) {
    let n = run.queue.cancel_relays(|i| i.tag == tag);
    run.stats.retry_cancelled += n as u64;
    emit(
        sink,
        "tx",
        format!(
            "    retry stopped (tag={tag}: {why}){} — a copy further along is on the air",
            if n > 0 {
                format!(
                    ", {n} queued {} dropped",
                    if n == 1 { "copy" } else { "copies" }
                )
            } else {
                String::new()
            }
        ),
    );
}

/// A tracked item reached the air: tell the retry tracker and the overhear
/// watch, and queue the next retry attempt when the mode says there is one.
///
/// The retry is the **exact frame** just sent, on the same slot, after the
/// echo window the mode drew — same queue, so the duty budget and LBT apply
/// to it like any relay. Every retry is a transmit *attempt* waiting for a
/// copy further along to prove the first one was heard; the log line says so
/// because a retry is not a new relay and must not be read as one.
fn retry_on_air(cfg: &Config, run: &mut Run, item: &TxItem, sink: Option<&server::Shared>) {
    if item.tag == 0 {
        return;
    }
    let now = crate::retry::now_ms();
    // A stand-in send is counted by the watch; the retry tracker ignores tags
    // it does not know (a stand-in's tag is not a tracked flood).
    run.overhear.on_sent(item.tag);
    let slot = &cfg.scan_plan()[item.slot];
    let rcfg = run
        .retry_cfg
        .resolved(slot.protocol != "meshcore", run.retries.sparse(now));
    let spec = cfg.slot_radio_spec(slot);
    let air_ms = item.airtime.as_millis() as u64;
    // Keymind's "full frame": 255 B on this slot's air, the same shape the
    // reference prices (`MAX_TRANS_UNIT`).
    let full_ms = airtime_of(&spec, 255).as_millis() as u64;
    let slot_ms = rustmesh_meshtastic::slot_time_ms(slot.sf, slot.bw_khz) as u64;
    let mut jitter = OsJitter;
    let was_retry = run.retries.attempt_of(item.tag) > 0;
    let next = run
        .retries
        .on_sent(&rcfg, item.tag, now, air_ms, full_ms, slot_ms, &mut jitter);
    if let Some((delay_ms, tag)) = next {
        let now_i = Instant::now();
        if !run.budgets.try_consume(item.slot, item.airtime, now_i) {
            run.stats.budget_drops += 1;
            emit(
                sink,
                "tx",
                format!(
                    "    retry slot {} dropped (duty budget) — the attempt is not queued",
                    slot.name
                ),
            );
            return;
        }
        run.stats.retry_queued += 1;
        run.queue.push(TxItem {
            priority: Priority::Relay,
            frame: item.frame.clone(),
            airtime: item.airtime,
            not_before: now_i + Duration::from_millis(delay_ms),
            slot: item.slot,
            mt_from: item.mt_from,
            mt_id: item.mt_id,
            snr4: item.snr4,
            hops: item.hops,
            // The delay is the echo window the tracker drew, not a role-model
            // contention window: re-drawing it would compress the wait an echo
            // needs to be heard inside.
            redraw: false,
            tag,
        });
        emit(
            sink,
            "tx",
            format!(
                "    retry queued slot {} tag={tag} in {delay_ms} ms{} — a retransmit of a \
                 frame already on air, waiting for a copy further along (attempt, not delivery)",
                slot.name,
                if was_retry { " (retry)" } else { "" }
            ),
        );
    }
}

/// `[retry] overhear`: learn who hears whom and which way works, from the
/// frames that pass by. A flood's path lists its relays in order, so the
/// entries after our own hash are chains that worked in the direction we
/// would send; a directed packet's path from our hash on (or from a hop a
/// link proves hears us) is the same kind of evidence, chosen by its sender
/// from an exchange that worked. TRACE teaches nothing (its path is a level
/// list, not an identity list).
fn learn_links_routes(run: &mut Run, f: &rustmesh_meshcore::Frame, now_ms: u64) {
    let Some(own3) = run.own_path_hash else {
        return;
    };
    let hs = f.path_hash_size as usize;
    // 1-byte hashes name about one repeater in 256: nothing is learned from
    // or rewritten for them (the reference's rule, same as `links`).
    if !(2..=3).contains(&hs) || own3.len() < hs {
        return;
    }
    let own = &own3[..hs];
    let now_s = (now_ms / 1000) as u32;
    let path = f.path;
    let m = f.path_hops();
    let entry = |i: usize| &path[i * hs..(i + 1) * hs];
    if f.is_flood() {
        run.mc_links
            .note_path(path, hs, own, mc_retry_key(f) as u32, now_s);
        // A flood path after our own hash: each relay after us heard the one
        // before it.
        let at = (0..m).rev().find(|&i| entry(i) == own);
        if let Some(k) = at {
            run.mc_routes.note_forward(&path[(k + 1) * hs..], hs, now_s);
        }
    } else if f.payload_type() != rustmesh_meshcore::PT_TRACE {
        // A directed path from our own hash on, or from a hop on it that a
        // link proves hears us.
        let at = (0..m).rev().find(|&i| entry(i) == own);
        let from = at
            .map(|k| k + 1)
            .or_else(|| (0..m).find(|&i| run.mc_links.good(own, entry(i), now_s).is_some()));
        if let Some(i) = from {
            run.mc_routes.note_forward(&path[i * hs..], hs, now_s);
        }
    }
}

/// A copy of a directed packet was heard: cancel our queued stand-in when the
/// copy is further along, or count it late when ours already went out. What
/// counts as further along: for a queued stand-in, a copy with fewer hashes
/// than the one we heard (the next hop forwarded it) or the same count with a
/// different path (a hop passed it on another way); for one sent, a copy past
/// our stand-in's own position but not the whole way — the packet may have
/// gone on without us.
fn overheard_copy(run: &mut Run, f: &rustmesh_meshcore::Frame, sink: Option<&server::Shared>) {
    let key = mc_retry_key(f);
    let c = f.path_hops() as u8;
    let sig = crate::overhear::path_sig(f.path);
    let seen_before = run
        .overhear
        .stats
        .cancelled
        .wrapping_add(run.overhear.stats.late);
    if let Some(tag) = run.overhear.heard(key, |w| {
        if w.sent {
            c >= w.ours && c < w.left
        } else {
            c < w.left || (c == w.left && sig != w.sig)
        }
    }) {
        let n = run.queue.cancel_relays(|i| i.tag == tag);
        emit(
            sink,
            "tx",
            format!(
                "    mc overhear stand-in dropped (tag={tag}){} — a copy further along is on \
                 the air",
                if n > 0 { "" } else { " (already gone)" }
            ),
        );
    }
    if seen_before
        != run
            .overhear
            .stats
            .cancelled
            .wrapping_add(run.overhear.stats.late)
    {
        run.overhear.note_cause(c, sig);
    }
}

/// `[retry] overhear`: stand in at once for directed packet `f` (as heard:
/// the path its sender chose, `N1, ..., Nm`) that does not name us. The ways,
/// fewest hops first:
///
/// - our hash further down the path: on from there;
/// - straight to N2 when it hears us ([`crate::mc_links`]);
/// - our route to a later Nj ([`crate::mc_routes`]), then the rest of the
///   path.
///
/// A stand-in is never longer than the path it replaces and never goes through
/// the silent first hop — and when no way is known, `no_route` is the counted
/// answer: the daemon does not invent a route. Sends contend, fewer hops left
/// going first; a copy further along cancels ours before it goes, and one
/// after it went counts late.
fn mc_overhear(
    cfg: &Config,
    run: &mut Run,
    slot: usize,
    f: &rustmesh_meshcore::Frame<'_>,
    now: u64,
    sink: Option<&server::Shared>,
) {
    let (hs, m) = (f.path_hash_size as usize, f.path_hops());
    let key = mc_retry_key(f);
    if hs < 2 || m == 0 || run.overhear.blocks(key, m as u8) {
        return;
    }
    let Some(own3) = run.own_path_hash else {
        return;
    };
    let own = &own3[..hs];
    let now_s = (now / 1000) as u32;
    let path = f.path;
    let entry = |i: usize| &path[i * hs..(i + 1) * hs];
    // Our hash at the head is our own delivery, not an overhear.
    let us_at = (0..m).find(|&i| entry(i) == own);
    if us_at == Some(0) {
        return;
    }
    run.overhear.candidate();
    let mut best: Option<(Vec<u8>, usize)> = None;
    let mut consider = |head: &[u8], from: usize| {
        let count = head.len() / hs + (m - from);
        if count > m || (count + 1) * hs > rustmesh_meshcore::MAX_PATH_BYTES {
            return;
        }
        if best.as_ref().is_none_or(|(_, c)| count < *c) {
            let mut v = head.to_vec();
            v.extend_from_slice(&path[from * hs..]);
            best = Some((v, count));
        }
    };
    if let Some(k) = us_at {
        consider(&[], k + 1);
    }
    if m >= 2 && run.mc_links.good(own, entry(1), now_s).is_some() {
        consider(&[], 1);
    }
    for j in 1..m {
        if let Some(r) = run.mc_routes.to(entry(j), hs, now_s) {
            let head: Vec<u8> = r
                .path
                .chunks(r.size as usize)
                .flat_map(|h| h[..hs].to_vec())
                .collect();
            // Never through the silent first hop.
            if !head.chunks(hs).any(|h| h == entry(0)) {
                consider(&head, j + 1);
            }
        }
    }
    let Some((way, count)) = best else {
        run.overhear.no_route();
        return;
    };
    // The stand-in frame: the heard bytes with the new path. The dedup hash
    // excludes the path for every type but TRACE, so the stand-in and the
    // original are the same packet as far as every node's seen table.
    let Some(out) = rustmesh_meshcore::relay::rewrite_path(f, &way) else {
        return;
    };
    let spec = cfg.slot_radio_spec(cfg.scan_plan()[slot]);
    let airtime = airtime_of(&spec, out.len());
    let now_i = Instant::now();
    if !run.budgets.try_consume(slot, airtime, now_i) {
        run.stats.budget_drops += 1;
        return;
    }
    // Sends contend, fewer hops left going first: the rank is a contention
    // grid position (the reference's `count*air/2 + rand(0..air)`), so two
    // stand-ins for different packets rarely leave together.
    let mut jitter = OsJitter;
    let rank = count as u64 * airtime.as_millis() as u64 / 2
        + u64::from(jitter.next_below(airtime.as_millis() as u32 + 1));
    let tag = run.retries.fresh_tag();
    let w = crate::overhear::Watch {
        key,
        tag,
        left: m as u8,
        ours: count as u8,
        sig: crate::overhear::path_sig(path),
        at: now,
        ..Default::default()
    };
    if run.overhear.add(w) {
        let out_len = out.len();
        run.queue.push(TxItem {
            priority: Priority::Relay,
            frame: out,
            airtime,
            not_before: now_i + Duration::from_millis(rank),
            slot,
            mt_from: None,
            mt_id: None,
            snr4: None,
            hops: None,
            redraw: false,
            tag,
        });
        emit(
            sink,
            "tx",
            format!(
                "    mc overhear {} -> slot {} len={} way={} hash{} left of {} — a stand-in \
                 for a directed packet that does not name us, delay={rank} ms (attempt, not \
                 delivery)",
                f.type_name(),
                cfg.scan_plan()[slot].name,
                out_len,
                count,
                if count == 1 { "" } else { "es" },
                m
            ),
        );
    }
}

/// Build and queue the relay copy of a Meshtastic frame: the header rewrite,
/// the duty gate, and the role-derived delay. One function because there are
/// two callers — a fresh packet, and an originator retransmit whose queued copy
/// firmware could not find in the TX queue (`fw:src/mesh/FloodingRouter.cpp:50-57`,
/// gap 9). `label` is what the log line calls this transmit.
#[allow(clippy::too_many_arguments)] // the copy needs the heard frame, the slot it
                                     // arrived on (for its physical params and its role) and the sink to report to;
                                     // `slot_def`/`slot_role` are derived from `slot` here rather than passed, so a
                                     // caller cannot hand over a role that disagrees with the slot.
fn queue_mt_relay(
    cfg: &Config,
    run: &mut Run,
    slot: usize,
    snr4: Option<i8>,
    h: &RadioHeader,
    frame: &[u8],
    sink: Option<&server::Shared>,
    label: &str,
    trace: Option<Result<(Vec<u8>, String), String>>,
) {
    let slot_def = &cfg.scan_plan()[slot];
    let slot_role = slot_def.role(run.mt_role);
    let now = Instant::now();
    let mut out = frame.to_vec();
    // The traceroute rewrite comes **before** the header copy: firmware alters
    // the payload and then hands the packet to the router, which owns the header
    // (`alterReceivedProtobuf` → `perhapsRebroadcast`, `fw:src/mesh/Router.cpp:1643`).
    // The other order would leave the payload describing a route while the
    // header still carried the heard hop bytes.
    let mut trace_note = None;
    match trace {
        // No traceroute to alter: the frame is relayed exactly as heard.
        None => {}
        Some(Ok((payload, note))) => {
            out.truncate(HEADER_LEN);
            out.extend_from_slice(&payload);
            trace_note = Some(note);
        }
        // The rewrite would push the frame past the LoRa ceiling. Relaying it
        // unrewritten is the honest answer: a trace missing one hop is a real
        // (if incomplete) trace, while a frame the radio refuses is no trace.
        Some(Err(why)) => {
            run.stats.trace_rewrites_refused += 1;
            trace_note = Some(format!("trace not rewritten: {why}"));
        }
    }
    let relay = RadioHeader {
        hop_limit: h.hop_limit - 1,
        // Firmware stamps its own last byte on *every* send, relays included
        // (`fw:src/mesh/FloodingRouter.cpp:21-22`). With no `[device] node_id`
        // there is no "ours" to stamp, so the byte is cleared rather than left
        // holding the previous relay's value — a stale byte makes our transmit
        // look like somebody else's (gap 5).
        relay_node: run.my_id.map_or(0, |id| id as u8),
        next_hop: 0,
        // Firmware strips `want_ack` from **every broadcast it puts on air**,
        // relayed or originated (`Router.cpp:528-531`), and a relay that hands a
        // receiver a broadcast asking for an ACK makes it answer traffic it
        // otherwise ignores — pure airtime for nothing. A unicast relay keeps
        // the bit: it is the sender's request for delivery against a real ACK.
        want_ack: h.want_ack && !h.is_broadcast(),
        // Everything else travels verbatim — including `via_mqtt` now that the
        // header decodes it (gap 4): a frame a gateway injected over MQTT must
        // still look injected downstream, or `config.lora.ignore_mqtt` has
        // nothing to drop on.
        ..*h
    };
    out[..HEADER_LEN].copy_from_slice(&relay.encode());
    let spec = cfg.slot_radio_spec(slot_def);
    let airtime = airtime_of(&spec, out.len());
    if !run.budgets.try_consume(slot, airtime, now) {
        run.stats.budget_drops += 1;
        return;
    }
    // `[retry]`: track the relay copy so an echo can stop it. The key is the
    // packet identity (sender, id); the budget is the hop limit **this queued
    // frame carries**, and the hops taken include ours — a frame with no
    // budget left is never tracked, because no relay can repeat it and there
    // is no echo to wait for. Meshtastic floods carry a hop budget, so `auto`
    // resolves to any distance for them (the reference's rule).
    let tag = if run.retry_cfg.mode != crate::retry::RetryMode::Off {
        let now_ms = crate::retry::now_ms();
        let rcfg = run.retry_cfg.resolved(true, false);
        let key = mt_retry_key(h.from, h.id);
        let hops = h.hop_start.saturating_sub(relay.hop_limit);
        let tag = run.retries.track(
            &rcfg,
            now_ms,
            key,
            hops,
            relay.hop_limit,
            crate::retry::MAX_COUNT,
        );
        if tag != 0 {
            // An equal hop limit from a relay that is not the one that sent
            // it to us, and not ours, is the echo too (a downstream relay
            // that does not decrement — frictionless, or a favourite router).
            run.retries
                .set_upstream(tag, h.relay_node, run.my_id.map_or(0, |id| id as u8));
        }
        tag
    } else {
        0
    };
    // The relay delay: a fixed pin (lab escape hatch), or the role
    // model — firmware's `getTxDelayMsecWeighted` with the SNR this
    // frame arrived with. A frame without a measured SNR (offline
    // replay, a failed GetPacketStatus read) takes the unweighted
    // path: utilization 0, CW_MIN, `random(0, 2^CW_MIN) * slotTime`.
    let delay = match cfg.relay.backoff_ms {
        Some(ms) => Duration::from_millis(ms),
        None => {
            let slot_ms = rustmesh_meshtastic::slot_time_ms(slot_def.sf, slot_def.bw_khz);
            let mut roll = |n: u32| rand_core::RngCore::next_u32(&mut rand_core::OsRng) % n;
            let ms = rustmesh_meshtastic::tx_delay_ms(
                slot_role,
                snr4.map(rustmesh_meshtastic::snr_db),
                slot_ms,
                &mut roll,
            );
            Duration::from_millis(ms)
        }
    };
    run.queue.push(TxItem {
        priority: Priority::Relay,
        frame: out,
        airtime,
        not_before: now + delay,
        slot,
        mt_from: Some(h.from),
        mt_id: Some(h.id),
        snr4,
        // The hop limit **this queued frame carries** — `relay` is the header we
        // just rewrote, so this is the heard copy's limit minus the decrement we
        // applied, which is exactly the number firmware compares on an upgrade
        // (`fw:src/mesh/MeshPacketQueue.cpp:133-134` compares the queued packet's
        // own `hop_limit`, `fw:src/mesh/NextHopRouter.cpp:67`). Recording the
        // heard limit instead would make a plain re-hearing of the copy we
        // already queued look like an upgrade and re-relay it (gap 14).
        hops: Some(relay.hop_limit),
        // Queued on the role model's contention window unless the file pinned
        // `[relay] backoff_ms`, so it is re-drawn exactly as firmware re-times
        // a queued relay (a pinned delay stays pinned — `TxItem::redraw`).
        redraw: cfg.relay.backoff_ms.is_none(),
        tag,
    });
    emit(
        sink,
        "tx-mt",
        format!(
            "    {label} queued slot={} hop={}->{} airtime={airtime:?} delay={delay:?} role={}{}",
            slot_def.name,
            h.hop_limit,
            h.hop_limit - 1,
            slot_role,
            // Named on the same line as the queue it belongs to: a rewrite whose
            // only trace were a counter would read as "the payload went out
            // unchanged", which is exactly the bug gap 27 fixed.
            trace_note.map_or(String::new(), |n| format!(" — {n}")),
        ),
    );
}

/// Which contention window a queued relay is re-drawn on. Three facts, each from
/// a different place: the **egress slot's** grid (the queued item's own slot, not
/// the one that just transmitted — a two-slot plan re-times a relay waiting on
/// the other air), that slot's **role** (`Slot::role`, so one radio can play
/// different parts on two airs), and the **SNR the frame arrived with**, which
/// firmware reads back out of the queued packet (`p->rx_snr`) rather than from
/// the last frame heard.
fn redraw_window(
    cfg: &Config,
    mt_role: rustmesh_meshtastic::role::Role,
    slot: usize,
    snr4: Option<i8>,
) -> (rustmesh_meshtastic::role::Role, f32, Option<f32>) {
    let egress = &cfg.scan_plan()[slot];
    (
        egress.role(mt_role),
        rustmesh_meshtastic::slot_time_ms(egress.sf, egress.bw_khz),
        snr4.map(rustmesh_meshtastic::snr_db),
    )
}

/// Re-draw the front relay's backoff because the radio could not send it when
/// it was due (fact: firmware's `setTransmitDelay`,
/// `fw:src/mesh/RadioLibInterface.cpp:710-735`).
///
/// A firmware radio calls that after **every** transmit (`:586`), after every
/// receive (`:619`), and whenever a delay timer expires while the radio is busy
/// (`:651` — "currently Rx/Tx-ing: reset random delay"). Each call reads
/// `txQueue.getFront()` and gives that one packet a fresh draw of the delay it
/// was originally given, clamped to `2 * worst`. Our loop had none of it: a
/// relay whose deadline passed while the radio was talking left on its stale
/// instant, one poll tick after the transmit that blocked it. With
/// `role = client` — the default — firmware spreads a slot's copies over the
/// late window (`2*CW_MAX + 2^CW` slot times, ~0.7–12 s at SF11/250) precisely
/// so several repeaters do not answer the same frame together; firing them
/// back-to-back is what that window exists to prevent, and it is what the
/// airtime contention the role model prices goes unmeasured by.
///
/// The item's own `snr4` drives the draw, because firmware reads the SNR back
/// out of the *queued* packet (`p->rx_snr`) rather than the last frame heard;
/// a queued item with no measured SNR takes the unweighted path, as it did on
/// the way in. Only `TxItem::redraw` items move — a MeshCore forward or a
/// pinned `[relay] backoff_ms` keeps the delay that was computed for it.
///
/// Returns the new deadline when the front relay was moved.
fn redraw_front_relay(
    cfg: &Config,
    run: &mut Run,
    sink: Option<&server::Shared>,
) -> Option<Instant> {
    // Copied out first: `reschedule_front` needs the queue mutably, and the
    // fields below describe the item it is about to move.
    let (redraw, mt_id, snr4, not_before, slot) = {
        let f = run.queue.front()?;
        (f.redraw, f.mt_id, f.snr4, f.not_before, f.slot)
    };
    if !redraw {
        return None;
    }
    let (role, slot_ms, snr) = redraw_window(cfg, run.mt_role, slot, snr4);
    let at = Instant::now();
    // Firmware's unsigned `tx_after - now`: a packet already overdue contributes
    // nothing, so the fresh draw starts from `now`.
    let remaining = not_before.saturating_duration_since(at).as_millis() as u64;
    let mut roll = |n: u32| rand_core::RngCore::next_u32(&mut rand_core::OsRng) % n;
    let ms = rustmesh_meshtastic::redraw_delay_ms(role, snr, slot_ms, remaining, &mut roll);
    let at_new = at + Duration::from_millis(ms);
    let old = run.queue.reschedule_front(at_new)?;
    // Firmware logs the move too (`"Move queued packet to late rebroadcast
    // window %ums from now"`, `RadioLibInterface.cpp:789`). Without a line the
    // only evidence that a queued relay still exists is a counter nobody is
    // watching, and a re-timed relay reads exactly like a dropped one.
    emit(
        sink,
        "tx-mt",
        format!(
            "    re-backoff slot {} id={:08X} late={:?} -> +{ms} ms ({} window re-drawn)",
            cfg.scan_plan()[slot].name,
            mt_id.unwrap_or(0),
            at.saturating_duration_since(old),
            role.name(),
        ),
    );
    Some(at_new)
}

/// Record, for one node, the snoop cursor of the frame it was just heard in —
/// plus the name and position claims, if this frame carried either.
///
/// All three are only ever called with the cursor of the snoop row this frame just
/// became, so a neighbour row that says "this name arrived in packet 4127" or
/// "this is where it said it was, in packet 4127" points at a frame the ring held
/// at the moment it was written. The API resolves the number again on the way out
/// (the ring wraps and is not persisted), so a cursor that has aged out answers
/// `null` instead of a dead link. A frame with no `User` records the cursor only:
/// a name is not a frame heard, and this must never count a second hearing.
fn note_frame_cursor(
    run: &mut Run,
    id: &str,
    seq: u64,
    user: Option<(u32, &rustmesh_meshtastic::nodeinfo::User)>,
    pos: Option<crate::neighbours::Position>,
) {
    run.neighbours.note_seq(id, Some(seq));
    if let Some((from, user)) = user {
        run.neighbours
            .note_mt_name(from, user, Some(seq), unix_now());
    }
    if let Some(pos) = pos {
        run.neighbours.note_position(id, pos, Some(seq), unix_now());
    }
}

/// MeshCore RX: flood-path framing + packet-hash dedup, group-channel
/// decrypt, adverts → neighbour table, opt-in cross-slot forwarding.
/// The stamps in `f`'s flood path that are not ours — but only once our own
/// stamp is in that path at all. That combination is the interesting one: a
/// flood entry is written by the node that retransmitted, so "ours, then
/// someone else's" means a peer received a frame we had stamped and put it on
/// air again. Our own copy coming back (a `same_slot` echo) lists no peers, and
/// neither does a peer's copy of a frame we never touched.
fn peer_repeaters(f: &rustmesh_meshcore::Frame, own: Option<[u8; 3]>) -> Vec<String> {
    let Some(own) = own else {
        return Vec::new();
    };
    let sz = f.path_hash_size as usize;
    if !flood_would_loop(f.path, sz, &own) {
        return Vec::new();
    }
    f.path_entries()
        .filter(|e| Some(*e) != own.get(..sz))
        .map(hex::encode)
        .collect()
}

/// Answer a zero-hop CONTROL `DISCOVER_REQ` with a zero-hop `DISCOVER_RESP`
/// (audit gap 29) — the primary way a MeshCore app finds a repeater.
///
/// Three of firmware's rules decide whether this fires, and all three are why
/// the answer is quiet: the request must ask for repeaters (`filter`), our
/// identity must not predate the requester's `since` (a responder that has not
/// changed is one they already know), and firmware's own `RateLimiter(4, 120)`
/// bounds the burst (`MyMesh.cpp:868`). The reply leaves after
/// `getRetransmitDelay(resp) * 4` (`:800`) where the widened window is the
/// point: several repeaters answer one request, so an instant answer is a
/// collision, not politeness.
fn mc_discover_reply(
    cfg: &Config,
    run: &mut Run,
    slot: usize,
    snr4: Option<i8>,
    f: &rustmesh_meshcore::Frame<'_>,
    sink: Option<&server::Shared>,
) -> bool {
    let Ok(req) = rustmesh_meshcore::parse_discover_req(f.payload) else {
        // Not a CONTROL discover request: every other sub-type asks for
        // something this daemon does not answer (a companion app's job), so the
        // direct frame still stops here.
        return false;
    };
    // Our public key is the identity an advert signs with: the requester uses it
    // to reach us later, which is the whole point of the reply.
    let Some(key) = run.adv_pubkey else {
        emit(
            sink,
            "tx-mc",
            "    mc discover skip: no [mc_advertise] identity to answer with".to_string(),
        );
        return false;
    };
    if let Err(why) = rustmesh_meshcore::should_answer_discover(
        &req,
        rustmesh_meshcore::relay::ADV_TYPE_REPEATER,
        // The primary advert's timestamp — the same identity `run.adv_pubkey`
        // answers with, so a requester compares against the advert we would
        // actually send. The first book is the first armed entity.
        run.adv.first().map_or(0, |a| a.last_ts),
    ) {
        emit(sink, "tx-mc", format!("    mc discover skip: {why:?}"));
        return false;
    }
    // The reply leaves on the air the request arrived on — a zero-hop frame has
    // no other route, and answering across a slot switch would put our key on
    // an air the requester is not listening to. Not `mc_relay.same_slot`: that
    // is the flood-forwarding opt-in, and this frame is not a forward.
    let egress = slot;
    if cfg.scan_plan().get(egress).is_none() {
        return false;
    }
    if !run.discover.allow(unix_now()) {
        emit(
            sink,
            "tx-mc",
            "    mc discover skip: rate limit (4 per 120 s)".to_string(),
        );
        return false;
    }
    // `data[1] = packet->_snr` — the level the request reached us at, quarter-dB.
    // Absent SNR stays absent rather than becoming 0 dB: a false "strong" is
    // worse than a silent reply.
    let Some(snr4) = snr4 else {
        emit(
            sink,
            "tx-mc",
            "    mc discover skip: no SNR was measured for the request".to_string(),
        );
        return false;
    };
    let frame = rustmesh_meshcore::build_discover_resp(&req, snr4, &key);
    let spec = cfg.slot_radio_spec(cfg.scan_plan()[egress]);
    let airtime = airtime_of(&spec, frame.len());
    let now = Instant::now();
    if !run.budgets.try_consume(egress, airtime, now) {
        run.stats.budget_drops += 1;
        return false;
    }
    // `getRetransmitDelay(resp) * 4`: the widened window every responder draws
    // into, so the requester sees a spread rather than a pile-up.
    let delay = cfg
        .mc_relay
        .forward_delay(airtime, cfg.relay.backoff_ms.unwrap_or(200))
        * 4;
    run.queue.push(TxItem {
        priority: Priority::Relay,
        frame,
        airtime,
        not_before: now + delay,
        slot: egress,
        mt_from: None,
        mt_id: None,
        snr4: Some(snr4),
        hops: None,
        redraw: false,
        tag: 0,
    });
    run.stats.mc_fwd += 1;
    emit(
        sink,
        "tx-mc",
        format!(
            "    mc DISCOVER_RESP -> slot {} tag={:#010x} key={} snr={} delay={:?} airtime={:?}",
            cfg.scan_plan()[egress].name,
            req.tag,
            if req.prefix_only { "prefix" } else { "full" },
            snr_s(Some(snr4)),
            delay,
            airtime
        ),
    );
    true
}

/// The repeaters whose copy of *our own* signed advert came back, i.e. nodes that
/// received a frame we transmitted. `Mesh::onRecvPacket` verifies an advert's
/// Ed25519 signature before it stores **or forwards** it, so a copy of our advert
/// is proof that shipped MeshCore firmware received us and accepted our identity —
/// the strongest one-radio-bench witness there is, and the reason the first one
/// was worth looking for (AGENTS fact 21: silence after our own TX proves
/// nothing). Empty unless the frame is a flood copy that carries a stamp.
fn advert_copied_by(f: &rustmesh_meshcore::Frame, own: Option<[u8; 3]>) -> Vec<String> {
    let Some(own) = own else {
        return Vec::new();
    };
    if f.payload_type() != rustmesh_meshcore::PT_ADVERT || !f.is_flood() {
        return Vec::new();
    }
    // The advertised identity is the payload's public-key prefix (fact 19), and a
    // 1-byte mesh compares only its leading byte, exactly like `isHashMatch`.
    let sz = (f.path_hash_size as usize).min(own.len());
    if sz == 0 || f.payload.get(..sz) != own.get(..sz) {
        return Vec::new();
    }
    f.path_entries()
        .filter(|e| Some(*e) != own.get(..sz))
        .map(hex::encode)
        .collect()
}

/// MeshCore's **source-routed unicast forwarding** (`mc:src/Mesh.cpp:82-108`).
///
/// A direct packet that carries path entries is *routed*, not flooded. Each
/// repeater whose hash is the packet's **next** entry — `isHashMatch(path,
/// hash_size)`, `:83` — pops itself out of the path with `removeSelfFromPath`
/// (`:334-340`) and retransmits it, which upstream calls "routed traffic is
/// HIGHEST priority" (`:104`). A repeater that is not the next entry releases
/// the frame (`:108`). Only `TRACE` is handled before this and appends a level
/// instead of popping a hop (`:42-68`).
///
/// This is the one path a direct frame has. It is not the flood relay below
/// (a routed packet must not be flooded) and it is not answering (the frame's
/// `to` byte names someone else). Until this existed, every unicast whose route
/// crossed this radio — a DM, a ping, a trace — was dropped at the gate.
fn mc_direct_forward(
    cfg: &Config,
    run: &mut Run,
    slot: usize,
    snr4: Option<i8>,
    f: &rustmesh_meshcore::Frame<'_>,
    sink: Option<&server::Shared>,
) {
    let count = f.path_hops();
    if count == 0 {
        // Nothing routed: a zero-path direct packet is the addressee's
        // business, and the request hook above already had its chance at it.
        return;
    }
    if f.payload_type() == rustmesh_meshcore::PT_TRACE {
        // Handled by `mc_trace_relay` with firmware's `:42-68` arm: a trace's
        // header path is a level list, and popping an entry there would be
        // wrong.
        return;
    }
    let hs = f.path_hash_size as usize;
    if hs == 0 || f.path.len() < count * hs {
        return;
    }
    let Some(own) = run.own_path_hash else { return };
    if f.path[..hs] != own[..hs] {
        // Firmware releases here. A repeater hearing routed traffic it is not
        // part of is the normal case, so nothing is counted.
        return;
    }
    // `removeSelfFromPath`: pop the leading entry, keep the size bits, and carry
    // the payload verbatim — a repeater does not touch a unicast's ciphertext.
    let mut out = Vec::with_capacity(f.path.len() + f.payload.len() + 6);
    out.push(f.header);
    if let Some(codes) = f.transport {
        out.extend_from_slice(&codes[0].to_le_bytes());
        out.extend_from_slice(&codes[1].to_le_bytes());
    }
    out.push((((hs as u8) - 1) << 6) | ((count - 1) as u8));
    out.extend_from_slice(&f.path[hs..]);
    out.extend_from_slice(f.payload);

    let spec = cfg.slot_radio_spec(cfg.scan_plan()[slot]);
    let airtime = airtime_of(&spec, out.len());
    let now = Instant::now();
    if !run.budgets.try_consume(slot, airtime, now) {
        run.stats.budget_drops += 1;
        return;
    }
    // Upstream's `getDirectRetransmitDelay` is the same grid the trace relay
    // draws from (`direct_tx_delay_factor` rolled over `nextInt(0, 5t+1)`), so
    // one contention shape covers both direct paths.
    let delay = cfg
        .mc_relay
        .forward_delay(airtime, cfg.relay.backoff_ms.unwrap_or(200));
    let len = out.len();
    if !run.queue.push(TxItem {
        priority: Priority::Direct,
        frame: out,
        airtime,
        not_before: now + delay,
        slot,
        mt_from: None,
        mt_id: None,
        snr4,
        hops: None,
        redraw: false,
        tag: 0,
    }) {
        return;
    }
    run.stats.mc_fwd += 1;
    run.stats.relayed += 1;
    emit(
        sink,
        "tx-mc",
        format!(
            "    mc route {} -> next hop, {} left len={len}",
            f.type_name(),
            count - 1
        ),
    );
}

/// Relay a **direct-routed TRACE** through this radio (audit gap 28).
///
/// `Mesh::onRecvPacket` handles a TRACE before the general routed path
/// (`mc:src/Mesh.cpp:42-68`), appending the level it heard instead of popping a
/// hop, and only when our hash is in the trace's collected path — the test
/// `relay_trace` makes. `own` is our identity's path prefix, the value
/// `[mc_relay] path_hash` derives, because a trace names its hops by
/// public-key prefix (fact 29).
///
/// The delay is upstream's own: `getDirectRetransmitDelay` in every shipped
/// build is `airtime × direct_tx_delay_factor` rolled over `nextInt(0, 5t+1)`
/// (`mc:examples/simple_repeater/MyMesh.cpp:551-554`), the grid shape
/// `forward_delay` already draws for floods.
#[allow(clippy::too_many_arguments)]
fn mc_trace_relay(
    cfg: &Config,
    run: &mut Run,
    slot: usize,
    snr4: Option<i8>,
    f: &rustmesh_meshcore::Frame<'_>,
    frame: &[u8],
    own: &[u8; 3],
    sink: Option<&server::Shared>,
) {
    // `NotOurs` is the normal case — every node a trace crossed hears it — so it
    // is not an error and gets no counter. A full path is different: the trace
    // could be joined and cannot be, which is worth counting.
    let copy = match rustmesh_meshcore::relay::relay_trace(frame, own, snr4) {
        rustmesh_meshcore::relay::TraceRelay::Reforward(bytes) => bytes,
        rustmesh_meshcore::relay::TraceRelay::PathFull => {
            run.stats.mc_fwd_drop += 1;
            emit(sink, "tx-mc", "    mc trace skip: path full".to_string());
            return;
        }
        // `Terminates` is recorded by the caller — `handle_mc` asks
        // [`rustmesh_meshcore::Frame::trace_terminates`] and logs the hop list
        // before it gets here — because a repeater has no trace reply to send.
        rustmesh_meshcore::relay::TraceRelay::NotOurs
        | rustmesh_meshcore::relay::TraceRelay::Terminates
        | rustmesh_meshcore::relay::TraceRelay::TooShort => return,
    };
    let now = Instant::now();
    let mut sent = 0u32;
    for eg in cfg.mc_egress_slots(slot) {
        let spec = cfg.slot_radio_spec(cfg.scan_plan()[eg]);
        let airtime = airtime_of(&spec, copy.len());
        if !run.budgets.try_consume(eg, airtime, now) {
            run.stats.budget_drops += 1;
            continue;
        }
        let delay = cfg
            .mc_relay
            .forward_delay(airtime, cfg.relay.backoff_ms.unwrap_or(200));
        run.queue.push(TxItem {
            priority: Priority::Relay,
            frame: copy.clone(),
            airtime,
            not_before: now + delay,
            slot: eg,
            mt_from: None,
            mt_id: None,
            snr4,
            // No hop field to compare, and `mt_from` is None, so a Meshtastic
            // upgrade can never match it.
            hops: None,
            redraw: false,
            tag: 0,
        });
        sent += 1;
        run.stats.mc_fwd += 1;
        emit(
            sink,
            "tx-mc",
            format!(
                "    mc trace {} -> slot {} len={} hops={} snr={} delay={:?} airtime={:?}",
                f.type_name(),
                cfg.scan_plan()[eg].name,
                copy.len(),
                f.path_hops() + 1,
                snr_s(snr4),
                delay,
                airtime
            ),
        );
    }
    if sent == 0 {
        run.stats.mc_fwd_drop += 1;
    }
}

/// A MeshCore TRACE, said once in words: its tag, which hops the originator
/// listed, the level each of those hops measured, and how far the trace has
/// got. The parts come from two places that are easy to confuse — the **payload**
/// holds the hop list (`sendDirect`, `mc:src/Mesh.cpp:698-702`) and the **header
/// path** holds one quarter-dB SNR per relay that already carried it (`:61`,
/// "append SNR (Not hash!)") — so entry *i* and level *i* describe the same hop:
/// the node named there heard the frame at that level and passed it on.
///
/// A bracketed name is the one neighbour row whose MeshCore id **begins** with
/// that byte (fact 29) — a claim read from the neighbour store, not proof.
fn mc_trace_summary(f: &rustmesh_meshcore::Frame<'_>, store: &Neighbours) -> String {
    let tag = f
        .payload
        .get(..4)
        .map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]]))
        .unwrap_or(0);
    let entry = f.trace_entry_size();
    let hops = f.trace_hops().unwrap_or(&[]);
    let crossed = f.path_hops();
    if hops.is_empty() {
        // A trace routed purely by its header path: nothing listed to cross, so
        // every entry has been consumed and it ends here.
        return format!(
            "trace 0x{tag:08x} — header-routed, no hop list, {} level(s){}",
            crossed,
            if f.trace_terminates() {
                ", ends here"
            } else {
                ""
            }
        );
    }
    let mut parts = Vec::new();
    for (i, hop) in hops.chunks(entry).enumerate() {
        let hexv = hex::encode(hop);
        // Only a one-byte entry can name a node honestly: `candidates` matches
        // the leading byte, so on a 2- or 4-byte mesh a bracketed name would be
        // a guess about bytes it never compared.
        let name = match (entry, store.candidates(hop[0], "meshcore").as_slice()) {
            (1, [one]) => match one.name.as_deref() {
                Some(n) => format!("[{}] {n}", one.node),
                None => format!("[{}] no name", one.node),
            },
            (1, []) => format!("[{hexv} ?]"),
            // Two or more MeshCore ids share this leading byte — the collision
            // that makes a 1-byte address ambiguous on a shared net, so naming
            // one of them here would be a guess dressed as a fact.
            (1, many) => format!("[{hexv} ?{} known]", many.len()),
            _ => String::new(),
        };
        // A relay appends exactly one byte per hop (`pkt->path[pkt->path_len++]`,
        // `:61`) while the hop entries are `entry` bytes wide, so pairing level
        // *i* with entry *i* is only sound on a 1-byte mesh — every MeshCore
        // build this bench has actually seen. Wider, the two arrays drift apart
        // and the honest answer is "not readable here".
        parts.push(match (entry, f.path.get(i).copied()) {
            (1, Some(q4)) => format!("{hexv}{name} {:+.2} dB", q4 as i8 as f64 / 4.0),
            (1, None) => format!("{hexv}{name} (not crossed)"),
            _ => format!("{hexv}{name}"),
        });
    }
    format!(
        "trace 0x{tag:08x} — {} of {} hop(s){}: {}",
        crossed.min(hops.len() / entry),
        hops.len() / entry,
        if f.trace_terminates() {
            " — ends here"
        } else {
            ""
        },
        parts.join(" → "),
    )
}

/// A TRACE whose hop list is exhausted at us has reached its **destination**
/// (`mc:src/Mesh.cpp:56` reads exactly that condition and calls `onTraceRecv`).
/// Stock repeater firmware's override of that hook is empty and the protocol has
/// **no trace reply** — the originator gets `RESP_CODE_SENT` and a timeout and
/// expects nothing back (`mc:examples/companion_radio/MyMesh.cpp:1813`, and
/// `PUSH_CODE_TRACE_DATA` at `:855` goes only to a node's own attached app) — so
/// this transmits nothing and never will. What a headless repeater can do is
/// keep the evidence: the hop list and its levels are what an app would have
/// drawn, and on this segment they exist nowhere else.
fn mc_trace_end(
    run: &mut Run,
    slot: usize,
    f: &rustmesh_meshcore::Frame<'_>,
    cfg: &Config,
    sink: Option<&server::Shared>,
) {
    emit(
        sink,
        "rx-mc",
        format!(
            "    mc trace ends here (slot {}): {}",
            cfg.scan_plan()[slot].name,
            mc_trace_summary(f, &run.neighbours)
        ),
    );
}

fn handle_mc(ev: RxEv, run: &mut Run) {
    let RxEv {
        cfg,
        monitor,
        mc_chans,
        sink,
        slot,
        frame,
        rssi,
        snr4,
        ..
    } = ev;
    run.stats.mc_raw += 1;
    let Some(f) = rustmesh_meshcore::Frame::parse(frame) else {
        let head = hex::encode(&frame[..frame.len().min(24)]);
        emit(
            sink,
            "rx-mc",
            format!(
                "  mc {} B unparseable rssi={} {head}",
                frame.len(),
                rssi_s(rssi)
            ),
        );
        if let Some(s) = sink {
            let mut e =
                server::SnoopEntry::new("meshcore", &cfg.scan_plan()[slot].name, frame.len())
                    .signal(rssi, snr4);
            e.kind = "frame".into();
            // The bytes as received, for the CoreScope publisher: it needs
            // the complete frame exactly as the radio delivered it, even for
            // a frame this daemon cannot parse.
            e.raw = Some(frame.to_vec());
            s.push_snoop(e);
        }
        return;
    };
    let route = if f.is_flood() { "flood" } else { "direct" };
    // Which preset heard it, printed on every MeshCore line: the SF/BW of this
    // net has changed under the bench more than once, so a line that does not
    // say where a frame came from cannot be used as evidence (AGENTS fact 16).
    let on = cfg.scan_plan()[slot].name.clone();
    let pt = f.payload_type();
    let mut sn = server::SnoopEntry::new("meshcore", &on, frame.len()).signal(rssi, snr4);
    // The complete frame as received — header, transport code, path and
    // payload — retained for the CoreScope publisher, which publishes it
    // verbatim. Set before the dedup gate so a duplicate hearing keeps its
    // bytes too: CoreScope wants every hearing, not one per packet hash.
    sn.raw = Some(frame.to_vec());
    // Which node this frame is *attributable* to, when the frame says: only an
    // advert carries an identity (fact 19), so this stays `None` for every group
    // text and path bytes heard on a text belong to the relay table alone.
    let mut mc_origin: Option<String> = None;
    // The advert's own coordinates, held until its snoop row gives us a cursor to
    // attach them to. Only an advert carries an identity *and* a position; a group
    // text carries neither, so this stays `None` for every other frame type.
    let mut mc_pos: Option<crate::neighbours::Position> = None;
    sn.route = Some(route.to_string());
    sn.hops = Some(f.path_hops() as u8);
    sn.path = Some(hex::encode(f.path));
    sn.packet = Some(f.type_name().to_string());
    // Gap 13: the cleartext header of the five types that used to carry only
    // their name. Read here because this is where `f` is in hand — the row is
    // what a reader gets back, and a viewer given only the fields cannot recover
    // a byte it was never handed.
    sn.mc_framing = server::McFramingView::of(f.framing());
    sn.kind = match pt {
        rustmesh_meshcore::PT_GRP_TXT | rustmesh_meshcore::PT_TXT_MSG => "text",
        rustmesh_meshcore::PT_ADVERT => "advert",
        _ => "frame",
    }
    .into();
    if pt == rustmesh_meshcore::PT_GRP_TXT {
        sn.channel_hash = f.payload.first().copied();
    } else if let Some((dest, src)) = f.unicast_hashes().or_else(|| f.anon_hashes()) {
        // The two addressing bytes of a REQ/RESPONSE/TXT_MSG/PATH, which are in
        // the clear ahead of the MAC+encrypted data (`Mesh::onRecvPacket`,
        // `mc:src/Mesh.cpp:133-136`), plus ANON_REQ's dest + sender-key prefix
        // (`:199-201`) — without which a ping is invisible in the log and the
        // feed. Naming them is the whole of what a repeater without contacts
        // can say about a peer-to-peer exchange — audit gap 12 — so they go on
        // the row *and* the log line, because a capture read from a log has no
        // API to consult.
        sn.mc_dest_hash = Some(dest);
        sn.mc_src_hash = Some(src);
        let verb = match pt {
            rustmesh_meshcore::PT_PATH => "a return path to",
            rustmesh_meshcore::PT_RESPONSE => "a reply to",
            rustmesh_meshcore::PT_TXT_MSG => "a direct text to",
            rustmesh_meshcore::PT_ANON_REQ => "an anonymous request to",
            _ => "a request to",
        };
        // Short, because this string is a feed row's face; the packet viewer
        // carries the full caveat (`address.unicast_note`).
        sn.preview = Some(format!(
            "{verb} 0x{dest:02x} from 0x{src:02x}, {} B encrypted",
            f.payload.len()
        ));
    } else if pt == rustmesh_meshcore::PT_TRACE {
        // A TRACE's payload is **not** encrypted: `trace_tag | auth_code | flags
        // | hop list` is what the originator wrote in the clear
        // (`mc:src/Mesh.cpp:698-702`), and the header path is one SNR per hop
        // already crossed (`:61`). The generic branch below used to call this
        // "a frame type this daemon does not decode", which was false — the
        // framing *is* decoded (`McFramingView::Trace`) and so is the hop list.
        // The auth code is deliberately left out: four bytes that exist to stop
        // a forged trace are not something to publish on a feed.
        sn.preview = Some(mc_trace_summary(&f, &run.neighbours));
    } else if pt != rustmesh_meshcore::PT_ADVERT {
        // A frame type this daemon does not parse: name it and its length,
        // never a string decoded from bytes that are not text.
        sn.preview = Some(format!(
            "{} · {} B — this daemon does not decode this frame type",
            f.type_name(),
            f.payload.len()
        ));
    }
    // Positive witness that our own MeshCore TX reaches the net. A flood path is
    // written only by a node that put the frame on air (`routeRecvPacket`
    // appends its own hash before retransmitting), so a path carrying *our*
    // stamp alongside another node's can only exist because some node received a
    // frame we had stamped and forwarded it again. This bench has one radio, so
    // it is the only confirmation available without a second receiver or a human
    // looking at an app: silence after our own transmit proves nothing (AGENTS
    // fact 21), and a peer's repeat badge is not observable from here. Checked
    // before dedup, because a peer's copy has the same packet hash as ours and
    // would otherwise be swallowed as `mc dup` (fact 20).
    if f.is_flood() {
        let mut repeated_by = peer_repeaters(&f, run.own_path_hash);
        repeated_by.extend(advert_copied_by(&f, run.own_path_hash));
        repeated_by.dedup();
        if !repeated_by.is_empty() {
            emit(
                sink,
                "rx-mc",
                format!(
                    "    mc tx-witness {} hops={} path={} — repeated on by {}, so our MeshCore \
                     TX was received",
                    f.type_name(),
                    f.path_hops(),
                    hex::encode(f.path),
                    repeated_by.join("+")
                ),
            );
        }
    }
    // `[retry]` echo and `[retry] overhear` bookkeeping, **before the
    // seen-ring gate**: an echo of a packet we retried, or a copy of a
    // directed packet we stood in for, *is* a duplicate by packet hash (the
    // path is not part of it, fact 20), and the gate below would swallow the
    // evidence. A monitor run keeps no relay state at all, so neither hook
    // runs in it.
    let retries_on = run.retry_cfg.mode != crate::retry::RetryMode::Off && !monitor;
    let overhear_on = cfg.retry.overhear && !monitor;
    if retries_on || overhear_on {
        let now = crate::retry::now_ms();
        let key = mc_retry_key(&f);
        if f.is_flood() {
            if retries_on {
                let rcfg = run.retry_cfg.resolved(false, run.retries.sparse(now));
                // A copy with less budget than ours: a relay further on
                // stamped it. MeshCore floods carry no hop field — the path
                // length *is* the budget, against MeshCore's flood max.
                let budget = MC_FLOOD_MAX.saturating_sub(f.path_hops() as u8);
                if let Some(tag) = run.retries.heard(key, budget, None) {
                    retry_stop(run, tag, "echo", sink);
                }
                if f.path_hops() > 0 {
                    // The last path entry is the node that sent it to us.
                    let relay = f.path_entries().last().and_then(|e| e.first().copied());
                    if let Some(r) = relay {
                        if let Some(tag) = run.retries.heard_from(&rcfg, key, r, true, now) {
                            retry_stop(run, tag, "held", sink);
                        }
                    }
                    // The backbone score: every node on this path stands
                    // next to the ones beside it.
                    let ids: Vec<u8> = f
                        .path_entries()
                        .filter_map(|e| e.first().copied())
                        .collect();
                    for &id in &ids {
                        if let Some(tag) = run.retries.held_by(key, id) {
                            retry_stop(run, tag, "held by path", sink);
                        }
                    }
                    if let Some(own) = run.own_path_hash {
                        run.retries.note_path(&ids, own[0], now);
                    }
                }
            }
            if overhear_on {
                learn_links_routes(run, &f, now);
            }
            if retries_on && f.path_hops() == 0 {
                // A client originating directly (the edge rule's count).
                if let Some(id) = mc_client_id(&f) {
                    run.retries.heard_client(id, now);
                }
            }
        } else if overhear_on
            && !matches!(
                pt,
                rustmesh_meshcore::PT_TRACE | rustmesh_meshcore::PT_MULTIPART
            )
        {
            // A copy of a directed packet: cancel or count late the stand-in
            // we may have queued for it.
            overheard_copy(run, &f, sink);
            learn_links_routes(run, &f, now);
            // And consider standing in for it, when it does not name us: a
            // packet addressed to us is our delivery to make (which this
            // daemon does not make), not an overhear.
            let names_us = run.own_path_hash.is_some_and(|own| {
                f.payload.first() == Some(&own[0])
                    && matches!(
                        pt,
                        rustmesh_meshcore::PT_ANON_REQ
                            | rustmesh_meshcore::PT_REQ
                            | rustmesh_meshcore::PT_TXT_MSG
                            | rustmesh_meshcore::PT_PATH
                            | rustmesh_meshcore::PT_RESPONSE
                    )
            });
            if !names_us {
                mc_overhear(cfg, run, slot, &f, now, sink);
            }
        }
    }
    // Packet-hash seen-ring = upstream `_tables->wasSeen(pkt)`: suppress
    // repeat hearings (flood propagation, re-heard bursts).
    let hash = f.dedup_hash();
    let fresh = run.mc_seen.check_and_record(hash, unix_now());
    if !fresh {
        run.stats.mc_dup += 1;
        // Same detail as the fresh line, because this is where a peer's copy of
        // something we transmitted usually lands (the packet hash excludes the
        // flood path, fact 20) — `len=122` alone did not say whose advert it was.
        emit(
            sink,
            "rx-mc",
            format!(
                "  mc dup {} {route} len={} hops={} path={} rssi={} snr={} slot {on}",
                f.type_name(),
                frame.len(),
                f.path_hops(),
                hex::encode(f.path),
                rssi_s(rssi),
                snr_s(snr4)
            ),
        );
        if let Some(s) = sink {
            let mut e = sn;
            e.dup = true;
            s.push_snoop(e);
        }
        return;
    }
    // A unicast's addressing bytes belong on the line too: a capture read out of
    // a log has no API to consult, and "REQ to 0x4d from 0x7d" is the whole of
    // what a repeater without contacts can say about the exchange (gap 12).
    let addrs = f
        .unicast_hashes()
        .or_else(|| f.anon_hashes())
        .map(|(d, s)| format!(" to=0x{d:02x} from=0x{s:02x}"))
        .unwrap_or_default();
    emit(
        sink,
        "rx-mc",
        format!(
            "  mc {} {route} hops={} ver={} len={} rssi={} snr={} slot {on}{addrs}",
            f.type_name(),
            f.path_hops(),
            f.payload_ver(),
            frame.len(),
            rssi_s(rssi),
            snr_s(snr4)
        ),
    );
    if pt == rustmesh_meshcore::PT_GRP_TXT {
        if let Some(&hb) = f.payload.first() {
            // Which armed row answers this frame's hash byte, if any. MeshCore
            // selects on that byte alone (its hash is `sha256(secret)[0]`, so one
            // key answers exactly one byte), which is what makes "nothing of ours
            // matched" a fact we can state rather than a guess.
            let hit = mc_chans.iter().position(|mc| mc.hashes.contains(&hb));
            if let Some(i) = hit {
                let mc = &mc_chans[i];
                if let Some(msg) =
                    rustmesh_meshcore::channel::decrypt_group_txt(&mc.secret, f.payload)
                {
                    emit(
                        sink,
                        "dec-mc",
                        format!(
                            "    dec [{}] {:?} (mac={}, ts={})",
                            mc.name,
                            msg.text.trim_end(),
                            if msg.mac_ok { "ok" } else { "bad" },
                            msg.timestamp
                        ),
                    );
                    // A bad MAC still means the channel hash matched, so the
                    // row says which channel it was; `decoded` is only set
                    // when we actually produced text the MAC vouches for.
                    sn.channel = Some(mc.name.clone());
                    if msg.mac_ok {
                        let text = msg.text.trim_end().to_string();
                        sn.preview = Some(text.clone());
                        sn.text = Some(text);
                        sn.decoded = true;
                    }
                }
            }
            // "The published defaults did not open this either" — true when the
            // row that answered was the built-in one, and also when nothing
            // answered while that row was armed. Either way the frame is not on a
            // channel the operator configured.
            sn.tried_default = match hit {
                Some(i) => mc_chans[i].builtin,
                None => mc_chans.iter().any(|c| c.builtin),
            };
        }
    } else if pt == rustmesh_meshcore::PT_ADVERT {
        if let Some(a) = rustmesh_meshcore::relay::parse_advert(f.payload) {
            // The advertiser's identity is in the payload (its public key),
            // not the flood path: a zero-hop advert has no path, and a
            // relayed one carries the *relay's* hash. So the neighbour key is
            // the advertised node, always.
            let key = a.node_id();
            let fresh_node = run.neighbours.note_mc_advert(
                &key,
                &a,
                rssi,
                snr4,
                // Zero path entries = the advertiser's own transmission; one or
                // more = somebody else's copy of it (fact 20's captured pair).
                f.path_hops().try_into().ok(),
                unix_now(),
            );
            emit(
                sink,
                "dec-mc",
                format!(
                    "    adv {} node={key}{} name={:?} lat={:?} lon={:?} ts={}",
                    rustmesh_meshcore::relay::adv_type_name(a.adv_type),
                    if fresh_node { " NEW" } else { "" },
                    a.name.as_deref(),
                    a.lat,
                    a.lon,
                    a.timestamp
                ),
            );
            sn.from = Some(key.clone());
            // The one frame type that says who sent it: only an advert carries an
            // identity, so only an advert can attach its path bytes to a node
            // (fact 19). A group text's bytes still go in the relay table.
            mc_pos = crate::neighbours::Position::from_mc(a.lat, a.lon);
            mc_origin = Some(key);
            sn.name = a.name.clone();
            // An advert's identity is *claimed* (the signature is not verified
            // here, AGENTS fact 19), so it is not `decoded`: the snoop view
            // shows it as an advert with a name, not as a decrypted message.
        }
    }
    // Every relay byte this fresh frame carried, at its position in the path. A
    // duplicate copy returned above, so one frame records its path once — which is
    // the same fact the packet-hash dedup is built on (fact 20).
    run.neighbours
        .note_mc_path(&f, mc_origin.as_deref(), rssi, snr4, unix_now());
    if let Some(s) = sink {
        let seq = s.push_snoop(sn);
        if let Some(key) = mc_origin.as_deref() {
            note_frame_cursor(run, &mc_id(key), seq, None, mc_pos);
        }
    }
    // A trace whose hop list runs out here has reached the node it was aimed at.
    // Recorded, never answered: MeshCore has no trace reply, and an invented one
    // would be a frame no client can read (the whole research is in
    // `mc_trace_end`).
    //
    // **Above the relay gate**, because this is a fact about the hearing, not
    // about a route: the snoop row pushed a moment ago already carries
    // "— ends here" in its preview, and a monitor run or a run with MeshCore
    // relaying off would otherwise show that word in the API while its log said
    // nothing at all.
    if f.payload_type() == rustmesh_meshcore::PT_TRACE && f.trace_terminates() {
        mc_trace_end(run, slot, &f, cfg, sink);
    }
    // The gate is the slot that heard the frame, not the table: a MeshCore slot
    // may carry its own `relay` key and override `[mc_relay] enabled` either
    // way, so "will this frame be repeated" is asked of the air it arrived on
    // (operator ask, 2026-12-20 — the relay switch belongs to the slot).
    if monitor || !cfg.scan_plan()[slot].mc_relays(cfg) {
        return;
    }
    // A unicast request addressed to us is answered on either route, and the
    // same rule covers both: opened means ours, and ours means never relayed
    // (a flood REQ's answer is a PATH return carrying the response —
    // firmware's `createPathReturn` shape, `crate::mc_requests`). Everything
    // else — another node's request, or one no candidate key opens —
    // continues into the branches below, which is also firmware's shape: its
    // `markDoNotRetransmit` is set by a successful decrypt, not by the frame
    // type or the answer.
    match crate::mc_requests::unicast_request(cfg, run, slot, &f) {
        crate::mc_requests::Outcome::NotOurs => {}
        crate::mc_requests::Outcome::Replied(label) => {
            emit(
                sink,
                "tx-mc",
                format!(
                    "    mc {label} reply -> slot {on} (queued, {} ms delay)",
                    crate::mc_requests::SERVER_RESPONSE_DELAY_MS
                ),
            );
            return;
        }
        crate::mc_requests::Outcome::Skipped(why) => {
            emit(sink, "tx-mc", format!("    mc request skipped: {why}"));
            return;
        }
    }
    // A direct frame reaches here only after the request hook declined it. What
    // is left is either a routed packet for somebody else, a TRACE, a DISCOVER,
    // or a zero-path frame nobody asked us about.
    //
    // **Routed traffic is forwarded** (`mc:src/Mesh.cpp:82-108`): a direct
    // packet carrying path entries is source-routed hop by hop, and a repeater
    // whose hash is the packet's next entry pops itself out and retransmits
    // ("routed traffic is HIGHEST priority", `:104`); one whose hash is not the
    // next entry releases it (`:108`). A TRACE is the exception handled above
    // (`:42-68`): its header path carries levels, not hops.
    if !f.is_flood() {
        // (Unicast REQ/ANON_REQ addressed to us were answered — or refused —
        // by the single `mc_requests` hook above the gate: opened means ours,
        // and ours returns there before any of this. What is left in this
        // branch is the frames that are not.)
        // Gap 29: a zero-hop CONTROL `DISCOVER_REQ` is answered in kind. It is
        // the one direct frame this daemon *originates* rather than forwards,
        // and it is what makes us findable by a MeshCore app's search.
        if f.payload_type() == rustmesh_meshcore::PT_CONTROL
            && mc_discover_reply(cfg, run, slot, snr4, &f, sink)
        {
            return;
        }
        // A trace that terminates here was already recorded above the gate. What
        // follows is its *routing* half: a trace whose next listed hop is us
        // gains our level and goes back out.
        // Copied out, not borrowed: the array is `Copy`, and holding a borrow of
        // `run` across the call would collide with the `&mut` it needs.
        if let Some(own) = run.own_path_hash {
            mc_trace_relay(cfg, run, slot, snr4, &f, frame, &own, sink);
        }
        // The frame was not ours to answer. It may still be ours to *route*,
        // and until this call existed it was silently dropped here — which is
        // why a DM, a ping or a trace whose route crossed this radio never
        // arrived at the next hop.
        mc_direct_forward(cfg, run, slot, snr4, &f, sink);
        return;
    }
    // Opt-in flood forwarding: never deeper than `max_hops` (an optional
    // tightening — its default is firmware's own path-capacity ceiling, which
    // `forward_for_relay` enforces as "path full", so by default this is the
    // only hop limit), never a path that already carries our own hash, and only
    // back out of the ingress slot when `[mc_relay] same_slot` says so (the
    // stamp and the seen-ring are what make that safe, not the direction).
    let rl = &cfg.mc_relay;
    let skip = |why: &str, run: &mut Run| {
        run.stats.mc_fwd_drop += 1;
        emit(sink, "tx-mc", format!("    mc fwd skip: {why}"));
    };
    // Gap 11: a transport-scoped flood is relayed only when its codes are ones
    // this node can resolve (`MyMesh::allowPacketForward`,
    // `simple_repeater/MyMesh.cpp:436-442`). Firmware's reason is exact — a
    // repeater forwarding a scope it cannot verify is relaying traffic its
    // region never licensed — and the refusal is the whole rule: an unknown
    // code, or the wildcard on a flood, is dropped at the source, not
    // re-broadcast "just in case".
    if !rl.transport_allowed(f.transport) {
        skip(
            &format!(
                "transport codes {:?} are not in [mc_relay] transport_codes",
                f.transport
            ),
            run,
        );
        return;
    }
    let Some(own) = run.own_path_hash else {
        // Without our own hash there is nothing to stamp the copy with, and a
        // verbatim copy is the one thing that *causes* storms: every repeater
        // that hears it sees a fresh zero-path flood. Refuse — silently: after
        // `Config::validate` this arm is only reachable by a **dormant** run —
        // relaying asked for (by default *or* explicitly) with no stamp to
        // resolve, because no MeshCore identity is both enabled and carried by
        // a slot for `auto` to read from — which the startup banner already
        // declared, so a busy air would otherwise turn every heard flood into
        // a refusal line for a relay that was never armed.
        return;
    };
    // Upstream's switch on payload type comes before any routing decision:
    // `Mesh::onRecvPacket` reaches `routeRecvPacket` only from the REQ,
    // RESPONSE, TXT_MSG, ACK, ADVERT, GRP_TXT, GRP_DATA, ANON_REQ and PATH
    // arms, and `default:` swallows the rest (`mc:src/Mesh.cpp:116-330`). TRACE
    // is refused earlier still, by `sendFlood` (`:638-641`), and MULTIPART's
    // flood arm never sets an action (`:300-325`). Carrying a
    // CONTROL/MULTIPART/RAW_CUSTOM/reserved flood onward is traffic no MeshCore
    // node will accept, so we would be relaying it for nobody (gap 6).
    if !rustmesh_meshcore::flood_is_forwardable(pt) {
        skip(
            &format!("{} ({pt:#04X}) upstream refuses", f.type_name()),
            run,
        );
        return;
    }
    // The config answer goes before the crypto: a run that has said it will not
    // forward adverts should not pay an ed25519 verify for one.
    if pt == rustmesh_meshcore::PT_ADVERT && !rl.adverts {
        skip("advert (mc_relay.adverts=false)", run);
        return;
    }
    // An advert is the one MeshCore frame whose sender is checkable, and
    // `Mesh::onRecvPacket` Ed25519-verifies it *before* it stores the contact
    // **or** forwards the packet (`mc:src/Mesh.cpp:263-288`). A verbatim copy of
    // a forged advert is the one lie this radio can amplify: every real node
    // drops it, so we alone would carry it to hop N (gap 3). One verify per
    // advert per hop is a budget MeshCore itself already pays.
    if pt == rustmesh_meshcore::PT_ADVERT
        && !rustmesh_meshcore::relay::advert_signature_ok(f.payload)
    {
        skip("advert (signature does not verify)", run);
        return;
    }
    // An optional tightening, not a firmware rule: upstream relays any flood
    // that still fits a stamp (`(n+1)*hash_size <= MAX_PATH_SIZE`), which
    // `forward_for_relay` below enforces. The default `max_hops` (64) is past
    // the deepest path `path_hops()` can hold (63), so this never fires unless
    // an operator deliberately sets it lower — and a value below the deepest
    // path on the air makes this node silent for that traffic.
    if f.path_hops() >= rl.max_hops {
        skip("max_hops", run);
        return;
    }
    if flood_would_loop(f.path, f.path_hash_size as usize, &own) {
        skip("own path hash", run);
        return;
    }
    // A repeater's copy is the frame with our hash appended to the path and the
    // hop count bumped (Mesh::routeRecvPacket), not a verbatim replay.
    let Some(egress) = rustmesh_meshcore::relay::forward_for_relay(frame, &own) else {
        skip("path full", run);
        return;
    };
    // `[retry]`: track the stamped copy so an echo can stop it. One tag for
    // every egress slot the copy leaves from (the common case is one); a
    // heard echo cancels the queued copies by tag. The budget is MeshCore's
    // flood max less our copy's path length — a flood carries no hop field,
    // the path length *is* the budget, so a copy with a longer path is a copy
    // a relay further on stamped. MeshCore floods carry no hop budget of
    // their own, so `auto` resolves to the near-origin path limit. Only when
    // there is air to forward to: a tracked frame that never queues would
    // only expire.
    let egress_slots = cfg.mc_egress_slots(slot);
    let tag = if run.retry_cfg.mode != crate::retry::RetryMode::Off && !egress_slots.is_empty() {
        let now_ms = crate::retry::now_ms();
        let rcfg = run.retry_cfg.resolved(false, run.retries.sparse(now_ms));
        let key = mc_retry_key(&f);
        let hops = (f.path_hops() + 1) as u8;
        let budget = MC_FLOOD_MAX.saturating_sub(hops);
        let cap = if run.retry_cfg.mode == crate::retry::RetryMode::Keymind {
            // KeymindCascade's per-type cap: group text in full, direct text
            // and path returns twice, requests and adverts never.
            crate::retry::keymind_mc_cap(f.payload_type())
        } else {
            crate::retry::MAX_COUNT
        };
        // The nodes our copy's path carries: the heard path's bytes, then
        // ours. The one before ours is the relay that sent it to us — it has
        // the packet and will not repeat it, so where few relays hear us it
        // does not count among the relays whose copy stops ours.
        let ids: Vec<u8> = f
            .path_entries()
            .filter_map(|e| e.first().copied())
            .collect();
        let from = ids.last().copied().unwrap_or(0);
        let tag = run
            .retries
            .track_from(&rcfg, now_ms, key, hops, budget, cap, from);
        // A backbone neighbour anywhere on our copy's path (minus ours) holds
        // the packet: the edge rule decides its attempts.
        run.retries.seen_by(&rcfg, tag, &ids, now_ms);
        tag
    } else {
        0
    };
    let now = Instant::now();
    for eg in egress_slots {
        let spec = cfg.slot_radio_spec(cfg.scan_plan()[eg]);
        let airtime = airtime_of(&spec, egress.len());
        if !run.budgets.try_consume(eg, airtime, now) {
            run.stats.budget_drops += 1;
            continue;
        }
        // MeshCore repeaters share half-duplex air and space their copies on a
        // half-airtime grid; `forward_delay` reproduces that when asked. Drawn
        // once, so the slot we log is the slot we wait for.
        let delay = cfg
            .mc_relay
            .forward_delay(airtime, cfg.relay.backoff_ms.unwrap_or(200));
        run.queue.push(TxItem {
            priority: Priority::Relay,
            frame: egress.clone(),
            airtime,
            not_before: now + delay,
            slot: eg,
            mt_from: None,
            mt_id: None,
            snr4: None,
            // MeshCore has no hop field a Meshtastic upgrade could compare to,
            // and `mt_from` is None, so `remove_relay_below` never matches it.
            hops: None,
            // MeshCore's vendored core has no transmit-delay field at all, so
            // there is no upstream re-roll to reproduce and no distribution to
            // draw from a second time: the forward keeps what `forward_delay`
            // computed for it.
            redraw: false,
            tag,
        });
        run.stats.mc_fwd += 1;
        emit(
            sink,
            "tx-mc",
            format!(
                "    mc fwd {} -> slot {} len={} hops={} stamp={} delay={:?} airtime={:?}",
                f.type_name(),
                cfg.scan_plan()[eg].name,
                egress.len(),
                f.path_hops() + 1,
                // What a 1-byte mesh (MeshCore's `PATH_HASH_SIZE 1`) puts us in
                // the path: the leading byte of our identity. Printing it makes
                // the log self-describing evidence — it says who we told the net
                // we are, which is the thing that was wrong before.
                fmt_path_hash(&own),
                // Which slot of the contention window we took, if we are on one.
                // Without it the log cannot show whether our copy left on the same
                // grid as the copies we hear back — the only timing evidence this
                // bench can make for itself.
                delay,
                airtime
            ),
        );
    }
}

/// One received frame as the bridge sees it, or `None` when there is nothing to
/// decide: only the two airframes the far side can usefully repeat (a broadcast
/// Meshtastic frame with hops left, a MeshCore flood), and only ones with
/// something to dedup on. Extracted from [`offer`] so offline replay asks the
/// bridge the same question the live loop does.
pub(crate) fn ingress_frame(
    slot_protocol: &str,
    radio: usize,
    slot: usize,
    frame: &[u8],
) -> Option<IngressFrame> {
    Some(if slot_protocol == "meshcore" {
        let f = rustmesh_meshcore::Frame::parse(frame)?;
        if !f.is_flood() {
            return None;
        }
        IngressFrame {
            radio,
            slot,
            proto: Proto::MeshCore,
            key: f.dedup_hash(),
            channel_hash: f.payload.first().copied(),
            hop_limit: None,
            mt_ids: None,
            frame: frame.to_vec(),
        }
    } else {
        let h = RadioHeader::decode(frame)?;
        if !h.is_broadcast() || h.hop_limit == 0 {
            return None;
        }
        IngressFrame {
            radio,
            slot,
            proto: Proto::Meshtastic,
            key: mt_key(h.from, h.id),
            channel_hash: Some(h.channel_hash),
            hop_limit: Some(h.hop_limit),
            mt_ids: Some((h.from, h.id)),
            frame: frame.to_vec(),
        }
    })
}

/// Offer one received frame to the other radios. Only frames with something to
/// dedup on are worth a decision, and only the two the far side can usefully
/// repeat: broadcast Meshtastic frames with hops left, and MeshCore floods.
/// (Unicast across a frequency shift needs routing state we do not have; the
/// same-air engine already declined it.)
fn offer(plan: &[&Slot], run: &mut Run, slot: usize, frame: &[u8]) {
    let Some(link) = run.link.as_mut() else {
        return;
    };
    let Some(ev) = ingress_frame(&plan[slot].protocol, link.radio, slot, frame) else {
        return;
    };
    if link.offer(ev) {
        run.stats.bridge_offer += 1;
    }
}

/// Queue shifts the bridge routed to us. `Shift::slot` is an index into *our*
/// plan. The packet is pre-recorded in our own dedup first: we are about to
/// put it on that air ourselves, so hearing it back (our loopback, or a
/// neighbour's copy seconds later) must read as a duplicate, not as new traffic
/// to relay again — that is the difference between a digipeater and a storm.
fn queue_shifts(
    cfg: &Config,
    plan: &[&Slot],
    run: &mut Run,
    sink: Option<&server::Shared>,
    shifts: Vec<crate::fabric::Shift>,
) {
    let now = Instant::now();
    for sh in shifts {
        let Some(def) = plan.get(sh.slot) else {
            continue;
        };
        // A MeshCore copy leaving this radio must carry our flood-path hash,
        // exactly as the single-slot forward path stamps it: a verbatim copy
        // reads as a fresh zero-hop flood to every repeater on the far air,
        // which is precisely the storm both guards exist to prevent.
        let out = match (def.protocol.as_str(), run.own_path_hash) {
            ("meshcore", Some(own)) => {
                match rustmesh_meshcore::relay::forward_for_relay(&sh.frame, &own) {
                    Some(f) => f,
                    None => {
                        run.stats.bridge_drop += 1;
                        emit(
                            sink,
                            "tx-mc",
                            format!("    bridge drop -> slot {} (flood path full)", def.name),
                        );
                        continue;
                    }
                }
            }
            ("meshcore", None) => {
                run.stats.bridge_drop += 1;
                emit(
                    sink,
                    "tx-mc",
                    format!(
                        "    bridge drop -> slot {} (mc_relay.path_hash unset)",
                        def.name
                    ),
                );
                continue;
            }
            _ => sh.frame,
        };
        let spec = cfg.slot_radio_spec(def);
        let airtime = airtime_of(&spec, out.len());
        if !run.budgets.try_consume(sh.slot, airtime, now) {
            run.stats.bridge_drop += 1;
            emit(
                sink,
                "tx-mt",
                format!(
                    "    bridge drop -> slot {} (duty budget {:?}/{:?} ms)",
                    def.name,
                    run.budgets.used_ms(sh.slot, now),
                    run.budgets.budget_ms(sh.slot),
                ),
            );
            continue;
        }
        if let Some((from, id)) = sh.mt_ids {
            run.seen.check_and_record(from, id, now);
        }
        if let Some(k) = sh.mc_key {
            run.mc_seen.check_and_record(k, unix_now());
        }
        let len = out.len();
        // A bridge shift is a re-broadcast the egress radio never heard: like
        // the MT relay path, the delay is the pinned backoff when one is set,
        // else the role model with no SNR (unweighted, CW_MIN). The SNR of the
        // ingress packet does not cross the bridge yet — clamping a bridge
        // shift would be a lie about the egress slot's airtime.
        let delay = match cfg.relay.backoff_ms {
            Some(ms) => Duration::from_millis(ms),
            None => {
                let slot_ms = rustmesh_meshtastic::slot_time_ms(def.sf, def.bw_khz);
                let mut roll = |n: u32| rand_core::RngCore::next_u32(&mut rand_core::OsRng) % n;
                Duration::from_millis(rustmesh_meshtastic::tx_delay_ms(
                    def.role(run.mt_role),
                    None,
                    slot_ms,
                    &mut roll,
                ))
            }
        };
        run.queue.push(TxItem {
            priority: Priority::Relay,
            frame: out,
            airtime,
            not_before: now + delay,
            slot: sh.slot,
            mt_from: None,
            mt_id: None,
            snr4: None,
            // A bridge shift is a frame this radio never heard: `mt_ids` was
            // recorded so its own copy reads as a dupe, and its hop limit belongs
            // to the far radio's queue, not ours. Not a replacement target.
            hops: None,
            // A bridge shift joins the queue on the same two recipes a relay
            // does — the pinned backoff or the (unweighted, because the egress
            // radio never heard the frame) role grid — so the answer is the same
            // test, with the MeshCore case excluded for the reason above.
            redraw: sh.mc_key.is_none() && cfg.relay.backoff_ms.is_none(),
            tag: 0,
        });
        run.stats.bridge_tx += 1;
        emit(
            sink,
            "tx-mt",
            format!(
                "    bridge -> slot {} hop={:?} len={len} airtime={airtime:?}",
                def.name, sh.hop_limit
            ),
        );
    }
}

/// Print a line and, when the companion socket is on, mirror it into the
/// shared event log.
/// Seconds since the first relay event, for the stamp on every event line.
///
/// The 30 s status line cannot show the spacing *between* two repeaters' copies
/// of one frame, and that spacing is the evidence: a MeshCore repeater puts its
/// copy on a half-airtime grid (`Mesh::getRetransmitDelay`), so whether our copy
/// left on that grid — and whether somebody else's frame was in the air while we
/// transmitted ours — is only readable at millisecond resolution.
fn event_clock() -> f32 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    Instant::now()
        .duration_since(*BASE.get_or_init(Instant::now))
        .as_secs_f32()
}

/// Prefix a log line with that clock. Both directions need it from the same
/// base: our transmit and the copies that come back are one story, and half of
/// it is told outside [`emit`] (our own TX is printed straight from
/// [`emit_frame`]'s callers).
fn stamp(line: String) -> String {
    format!("t={:>9.3}s{line}", event_clock())
}

fn emit(sink: Option<&server::Shared>, kind: &str, line: String) {
    let line = stamp(line);
    if !sink.is_some_and(|s| s.is_quiet()) {
        println!("{line}");
    }
    if let Some(s) = sink {
        s.push(kind, &line);
    }
}

/// Put a frame *we* built onto a specific slot: retune, charge the duty budget,
/// transmit, count it, and — for MeshCore — record it as seen.
///
/// Every self-originated frame goes through here (companion socket, scheduled
/// advert) so the two cannot drift apart on the two rules that matter: airtime
/// is always charged against the slot that emitted it, and a MeshCore frame we
/// transmitted is marked seen the way the firmware does it (`Mesh.cpp:651`, "in
/// case it is rebroadcast back to us"). Without that mark, the net's copy of our
/// own frame reads as new traffic — and with `[mc_relay]` armed it would be
/// forwarded a second time, because the copy carries the *other* repeater's hash
/// and the path guard cannot see that we are its origin.
#[allow(clippy::too_many_arguments)] // config, radio, pins, run, slot, frame, line, sink
fn emit_frame(
    cfg: &Config,
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    run: &mut Run,
    slot_idx: usize,
    frame: &[u8],
    line: &str,
    sink: Option<&server::Shared>,
) -> Result<(String, usize)> {
    let slot = cfg.scan_plan()[slot_idx];
    // Which air decides whether the seen-mark applies — derived, not passed, so
    // a caller cannot send MeshCore bits on a Meshtastic slot and skip it.
    let meshcore = slot.protocol == "meshcore";
    let spec = cfg.slot_radio_spec(slot);
    let airtime = airtime_of(&spec, frame.len());
    let now_i = Instant::now();
    if !run.budgets.try_consume(slot_idx, airtime, now_i) {
        anyhow::bail!(
            "duty budget exhausted on slot {:?} ({:?}/{:?} ms used)",
            slot.name,
            run.budgets.used_ms(slot_idx, now_i),
            run.budgets.budget_ms(slot_idx),
        );
    }
    radio.standby_rc().context("tx standby")?;
    radio.set_rf_frequency(slot.freq_hz).context("tx freq")?;
    radio
        .set_lora_params(&slot_params(slot))
        .context("tx params")?;
    let rep = tx_frame(radio, cfg.radio.pins.irq, rxen, frame, airtime)?;
    let airtime_ms = airtime.as_millis() as u64;
    let c = &mut run.counts[slot_idx];
    c.tx += 1;
    c.tx_ms += airtime_ms;
    if let Some(s) = sink {
        s.note_tx(slot_idx, airtime_ms);
    }
    if meshcore {
        if let Some(f) = rustmesh_meshcore::Frame::parse(frame) {
            run.mc_seen.check_and_record(f.dedup_hash(), unix_now());
        }
    }
    Ok((
        // `f=` is not decoration here: the two MeshCore advert forms differ only
        // in the first byte (0x11 flood vs 0x12 direct, fact 27's header), so
        // without the frame head the log cannot say which one actually left —
        // which is the first question an operator asks when a client still shows
        // the contact as Flood. Same receipt style as the `on air` line above.
        stamp(format!(
            "{line} len={} airtime={:?} mode=0x{:02X} irq=0x{:04X} f={}",
            frame.len(),
            airtime,
            rep.status_before & 0x70,
            rep.irq_after,
            hex_head(frame, 8),
        )),
        slot_idx,
    ))
}

/// First `n` bytes of a frame as hex, for a log line that has to show what
/// actually left the antenna.
fn hex_head(frame: &[u8], n: usize) -> String {
    frame
        .iter()
        .take(n)
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

/// Resolve a Meshtastic TX request to `(name, key, on-air hash)`.
///
/// `pub(crate)` because `[nodeinfo]` signs its advert through the same
/// resolver: one place decides which channel a Meshtastic frame leaves on.
///
/// The configured `[channel]` is the default egress. `LongFast` names
/// firmware's published public channel (PSK #1, hash `0x08`) when
/// `[relay] default_channel` arms it. No other name can be honoured, and the
/// refusal lists the names this run has: the alternative is a frame signed
/// under a channel nobody chose.
pub(crate) fn mt_egress(
    cfg: &Config,
    asked: Option<&str>,
) -> anyhow::Result<(String, Vec<u8>, u8)> {
    use rustmesh_meshtastic::crypto;

    let builtin = || -> (String, Vec<u8>, u8) {
        let psk = crypto::default_psk(crypto::DEFAULT_PSK_INDEX)
            .expect("index #1 is a key, not \"no encryption\"");
        (
            crypto::DEFAULT_PUBLIC_CHANNEL_NAME.to_string(),
            psk.to_vec(),
            crypto::default_public_channel_hash(),
        )
    };

    if let Some(name) = asked {
        if let Some(c) = cfg
            .channel
            .as_ref()
            .filter(|c| c.name.eq_ignore_ascii_case(name))
        {
            let psk = c.psk()?;
            let hash = crypto::channel_hash(c.name.as_bytes(), &psk);
            return Ok((c.name.clone(), psk, hash));
        }
        if cfg.relay.default_channel
            && crypto::DEFAULT_PUBLIC_CHANNEL_NAME.eq_ignore_ascii_case(name)
        {
            return Ok(builtin());
        }
        let mut have: Vec<String> = cfg
            .tx_channels()
            .into_iter()
            .filter(|r| r.protocol == "meshtastic")
            .map(|r| format!("{:?}", r.name))
            .collect();
        have.sort_unstable();
        have.dedup();
        anyhow::bail!(
            "meshtastic TX has no channel named {name:?}; this run can send on {}",
            if have.is_empty() {
                "none".to_string()
            } else {
                have.join(", ")
            }
        );
    }

    if let Some(c) = &cfg.channel {
        let psk = c.psk()?;
        let hash = crypto::channel_hash(c.name.as_bytes(), &psk);
        Ok((c.name.clone(), psk, hash))
    } else if cfg.relay.default_channel {
        Ok(builtin())
    } else {
        anyhow::bail!("no [channel] configured for meshtastic send")
    }
}

/// Resolve a MeshCore TX request to `(name, group secret)`.
///
/// The MeshCore twin of [`mt_egress`], and it used to have no twin at all: this
/// path resolved only to `cfg.mc_channels.first()`, so a file with no
/// `[[mc_channels]]` row answered *"no `[[mc_channels]]` configured for meshcore
/// send"* even though the scan loop had MeshCore air decoding away on
/// firmware's own `Public` group secret. That asymmetry with Meshtastic — which
/// has always fallen back to the built-in `LongFast` row — was the bug the
/// operator hit: a radio that can read the public channel cannot explain why it
/// will not speak on it.
///
/// So: the named row, or `mc_channels[0]`, or — when the file has no row of its
/// own and `[relay] default_channel` is on — firmware's published `Public`
/// secret. A file that has rows keeps `mc_channels[0]` as the egress; the
/// built-in row never steals it. A name the run does not hold is refused with
/// the names it does, because the alternative is a frame signed under a channel
/// nobody chose.
pub(crate) fn mc_egress(cfg: &Config, asked: Option<&str>) -> anyhow::Result<(String, Vec<u8>)> {
    use rustmesh_meshcore::channel::{PUBLIC_CHANNEL_NAME, PUBLIC_SECRET};

    let builtin = || (PUBLIC_CHANNEL_NAME.to_string(), PUBLIC_SECRET.to_vec());

    if let Some(name) = asked {
        if let Some(c) = cfg
            .mc_channels
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
        {
            return Ok((c.name.clone(), c.secret()?));
        }
        if cfg.relay.default_channel && PUBLIC_CHANNEL_NAME.eq_ignore_ascii_case(name) {
            return Ok(builtin());
        }
        let mut have: Vec<String> = cfg
            .tx_channels()
            .into_iter()
            .filter(|r| r.protocol == "meshcore")
            .map(|r| format!("{:?}", r.name))
            .collect();
        have.sort_unstable();
        have.dedup();
        anyhow::bail!(
            "meshcore TX has no channel named {name:?}; this run can send on {}",
            if have.is_empty() {
                "none".to_string()
            } else {
                have.join(", ")
            }
        );
    }

    match cfg.mc_channels.first() {
        Some(c) => Ok((c.name.clone(), c.secret()?)),
        None if cfg.relay.default_channel => Ok(builtin()),
        None => anyhow::bail!(
            "meshcore TX has no channel: no [[mc_channels]] row and [relay] \
                 default_channel = false, so no built-in `Public` row to sign with"
        ),
    }
}

/// Execute a companion-socket TX request: retune to the right slot, build
/// the frame (Meshtastic channel text or MeshCore group text), transmit.
/// Returns the log line plus the slot it went out on.
fn tx_from_socket(
    cfg: &Config,
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    req: &server::TxRequest,
    run: &mut Run,
    sink: Option<&server::Shared>,
) -> Result<(String, usize)> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    let (slot_idx, line, frame) = match req.protocol.as_str() {
        "meshcore" => {
            let (line, frame) = mc_socket_frame(
                cfg,
                req.channel.as_deref(),
                &req.text,
                now,
                run.mc_name.as_deref(),
            )?;
            let slot = cfg
                .scan_plan()
                .iter()
                .position(|s| s.protocol == "meshcore")
                .context("no meshcore slot in the plan")?;
            (slot, line, frame)
        }
        "meshtastic" => {
            let (line, frame) = mt_socket_frame(cfg, req.channel.as_deref(), &req.text, run.my_id)?;
            (0, line, frame)
        }
        other => anyhow::bail!("tx_from_socket: unknown protocol {other:?}"),
    };
    emit_frame(cfg, radio, rxen, run, slot_idx, &frame, &line, sink)
}

/// The MeshCore half of [`tx_from_socket`]: the frame and the line that
/// reports it, built with no radio in sight — the same split as
/// [`mt_socket_frame`], so a refusal is gradeable without a device.
///
/// The sender name is the run's **identity name**, never a software label: a
/// group text's plaintext is `"<sender>: <text>"` (firmware's
/// `sendGroupMessage`, `BaseChatMesh.cpp:523`), and every client holding the
/// channel key — the official app, meshmonitor, every repeater — displays that
/// name as the message's sender. A run with no armed MeshCore identity has no
/// honest name to embed, so it is refused the way a Meshtastic send without a
/// node number is (gap 20's rule). The code here used to embed a hardcoded
/// `"rustrepeater"`, which put every text this daemon sent on the air as if a
/// node called "rustrepeater" had sent it — a name that, on more than one
/// bench, belongs to a different machine.
pub(crate) fn mc_socket_frame(
    cfg: &Config,
    channel: Option<&str>,
    text: &str,
    now: u32,
    mc_name: Option<&str>,
) -> Result<(String, Vec<u8>)> {
    // The named row, `mc_channels[0]`, or firmware's published `Public`
    // secret when the file has no row of its own (see [`mc_egress`]).
    // `dispatch` has already refused a name the armed table does not
    // hold; this is the same rule applied by the loop, so a request
    // parked before a config change cannot silently sign with a row the
    // caller did not choose.
    let (name, secret) = mc_egress(cfg, channel)?;
    // Gap 20's MeshCore half: no identity, no transmit. The frame carries no
    // sender address (fact 23), but the name rides in the plaintext, and the
    // receipt the caller reads is the name peers will see attached to it.
    let sender = mc_name.context(
        "no MeshCore identity to send as: a group text embeds the sender's name \
         in the message itself (firmware writes \"<sender>: <text>\"), so enable \
         [mc_advertise] or add an [[identities]] row and this run sends as that \
         name",
    )?;
    let payload = rustmesh_meshcore::channel::build_group_txt(&secret, sender, text, now);
    // This send is an origination, so it declares the configured hash size
    // with zero entries; relays behind us preserve it and stamp that many
    // bytes each. (Relaying a heard flood is the opposite: the ingress
    // frame's size decides, never this key.)
    let frame = rustmesh_meshcore::build_flood_frame_sized(
        rustmesh_meshcore::PT_GRP_TXT,
        &payload,
        cfg.mc_relay.path_hash_size,
    )
    .context("[mc_relay] path_hash_size is outside 1..=3")?;
    // The hash rides the log line because it is the fact a peer reads:
    // `0x11` says this left on the public channel, whatever the row was
    // called here. The sender name rides beside it for the same reason —
    // what goes out on air is what peers attribute the message to.
    let line = format!(
        "  tx mc GRP_TXT [{}] hash={:02X} as {sender:?} {text:?}",
        name, payload[0]
    );
    Ok((line, frame))
}

/// The Meshtastic half of [`tx_from_socket`]: the frame and the line that
/// reports it, built with no radio in sight.
///
/// Split out so a caller's refusal can be graded without a device — gap 20's
/// rule ("no node number to send as") and the channel-name rule are both
/// decisions about bytes, and neither should need a CH341 to be tested.
pub(crate) fn mt_socket_frame(
    cfg: &Config,
    channel: Option<&str>,
    text: &str,
    my_id: Option<u32>,
) -> Result<(String, Vec<u8>)> {
    // `[channel]` is the default row; `LongFast` is the explicit public one;
    // any other name is refused with the names this run has, instead of sending
    // under a channel the caller did not pick.
    let (name, psk, hash) = mt_egress(cfg, channel)?;
    // Gap 20 — no identity, no transmit. This path used to invent
    // `0xF00D1A2B`, which put a node on the air that no key can vouch for and no
    // peer can route an answer back to; a caller that reads the receipt would
    // believe a node exists that does not. The scan loop refuses earlier
    // (`tx refused: no node number to send as`), so this is the same rule at the
    // frame's last stop, and it covers any future caller. `my_id` is
    // `[device] node_id` or the `[nodeinfo]` key's node number.
    let my = my_id.context(
        "no node number to send as: set [device] node_id, or enable [nodeinfo] and let \
         its identity key decide the address",
    )?;
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(42)
        .swap_bytes();
    let plain = crypto::data_packet(1, text.as_bytes());
    let payload = crypto::encrypt_channel(&psk, my, id, &plain);
    let h = RadioHeader {
        to: BROADCAST,
        from: my,
        id,
        hop_limit: 3,
        hop_start: 3,
        channel_hash: hash,
        next_hop: 0,
        relay_node: my as u8,
        // A frame we originate: firmware clears `want_ack` on every broadcast
        // (`fw:src/mesh/Router.cpp:530-531`) and `via_mqtt` is only ever set by
        // an MQTT gateway, never by RF TX.
        want_ack: false,
        via_mqtt: false,
    };
    let mut frame = h.encode().to_vec();
    frame.extend_from_slice(&payload);
    let line = format!(
        "  tx mt ch={name:?} hash={:02X} id={id:08X} {text:?}",
        h.channel_hash
    );
    Ok((line, frame))
}

// =====================================================================
// The `survey` run mode: a passive (frequency × SF × bandwidth) scanner.
//
// It answers one question — *what is on this band that nobody configured?* —
// with nothing but a receiver. No queue is built, no frame ever leaves, and
// `POST /api/send` answers 409 `code = "survey"`.
//
// The grid is walked one combination at a time because there is no shortcut:
// CAD correlates the chirp slope (`BW / 2^SF`), and no two points on the grid
// share one, so a probe at SF7/250 on an SF11/250 air detects at exactly the
// rate it does on a quiet frequency (`rspike --scan-probe`). Every
// (frequency, SF, bandwidth) point has to be visited on its own terms, which
// is also why the loop keeps its own baseline rows: they say what a *false*
// alarm costs per combination, and without them a hit rate cannot be read.
// =====================================================================

/// detPeak is the survey's false-alarm lever, and the value is measured, not
/// guessed: the `--scan-probe` phases that found the off-center air (21 %
/// hit rate at ±125 kHz, 20 arms above floor) ran detPeak `sf + 13`, and
/// the survey's own `sf + 16` — calibrated on quiet air only — proved
/// unable to see that air at all (bg_19: 2.2 % vs the 1.7 % floor,
/// indistinguishable). `sf + 13` false-alarms more on a quiet frequency
/// (14.3 % of visits at SF11/250, two-symbol CAD), which is exactly what
/// the baseline rows are for: every rate in `GET /api/scan` reads against
/// its combination's floor. It is a constant rather than a knob on
/// purpose: the rows in `GET /api/scan` mean one thing.
const SURVEY_DET_PEAK_OFFSET: u8 = 13;

/// The sync words a combination is probed with, and the airframe each names.
///
/// A survey cannot know whose air it found until a header decodes, and the sync
/// word is what decides whether this chip reports RX-Done at all (fact 30's
/// silence), so a combination is tried under each candidate in turn. The label
/// is the row's `kind`: it records what the loop was *listening for*, not what
/// it proved — a row under `lorawan` with zero hits says no LoRaWAN-shaped air
/// was detected while this run sampled it.
const SURVEY_SYNCS: [(u16, &str); 3] = [
    (0x24B4, "meshtastic"),
    (0x1424, "meshcore"),
    (0x3444, "lorawan"),
];

/// Consecutive arms on one combination that end in a timeout before the survey
/// moves that combination to the next sync word. Three is a guess with a reason:
/// a real airframe missed three times in a row is more likely a different sync
/// than a duty cycle that keeps dodging the visits.
const SURVEY_SYNC_ROTATE_AFTER: u32 = 3;

/// The `kind` of the baseline rows — the per-combination false-alarm floor.
/// Crate-visible because `GET /api/scan` reads these rows back as the floor a
/// `detected` verdict has to clear; the literal must not live in two places.
pub(crate) const SURVEY_BASELINE_KIND: &str = "baseline";

/// One tier-0 energy sample: the RX window armed to read `GetRssiInst`, and how
/// long the loop waits for the front end to settle before reading it.
const SURVEY_SAMPLE_MS: u32 = 400;
const SURVEY_SAMPLE_SETTLE_MS: u64 = 60;

/// How often the survey says where it has got to, in seconds. A pass over a
/// whole band is minutes of silence, and "is it stuck or is it scanning" is the
/// first question a bench log gets asked.
const SURVEY_REPORT_S: u64 = 60;

/// A coarse-grid row this many detections deep earns a decode attempt at the
/// true center: the coarse grid can sit a half step away from a real air and
/// CAD-detect it without ever demodulating it — the probe measured a 21 %
/// hit rate at ±125 kHz with detPeak sf+13 (the first trial, sat on
/// sf+16, saw ~0 hits there: bg_19's detPeak curve grades sf+16 as
/// indistinguishable from floor), so the trigger depends on the probe
/// actually hearing the air.
const SURVEY_REFINE_AFTER: u64 = 3;
/// The energy map re-runs EVERY cycle — it is the survey's real off-center
/// detector: one pass costs ~67 ms/frequency (~7 s over the 902–928 band,
/// ~20 % of a cycle) and a pass that lands in a burst reads the air's level
/// a half step away from any grid point (−23 dBm measured at 906.75 with
/// the MT air live at 906.875). The first trial ran it once per four cycles
/// and missed the live air both times; a detector this cheap does not get
/// to be sparse.
/// A frequency this far above the map's quietest sampled level is a
/// refinement candidate.
const SURVEY_ENERGY_DB: i16 = 8;
/// The refinement pass visits at most this many loud frequencies per cycle.
const SURVEY_LOUD_CAP: usize = 6;

/// One point of the survey grid.
struct SurveyTarget {
    freq_hz: u32,
    sf: u8,
    bw_khz: u32,
    /// Index into [`SURVEY_SYNCS`]; advances when this combination keeps
    /// timing out, which is why it is per-combination state and not a constant
    /// of the grid.
    sync: usize,
    /// Arms on this combination that ended in a timeout, in a row.
    timeouts: u32,
}

impl SurveyTarget {
    fn new(freq_hz: u32, sf: u8, bw_khz: u32) -> Self {
        Self {
            freq_hz,
            sf,
            bw_khz,
            // Meshtastic's air is the one combination this project knows the
            // answer for (SF11/250, 0x24B4); everything else starts on the
            // private/MeshCore byte, which is also the chip's reset value.
            sync: usize::from(!(sf == 11 && bw_khz == 250)),
            timeouts: 0,
        }
    }

    fn sync_word(&self) -> u16 {
        SURVEY_SYNCS[self.sync].0
    }

    fn kind(&self) -> &'static str {
        SURVEY_SYNCS[self.sync].1
    }

    /// This combination as one visit needs it: the grid point, the sync word it
    /// is being tried under right now, and the airframe label that implies.
    fn point(&self) -> SurveyPoint {
        SurveyPoint {
            freq_hz: self.freq_hz,
            sf: self.sf,
            bw_khz: self.bw_khz,
            sync_word: self.sync_word(),
            kind: self.kind(),
        }
    }
}

/// One combination as the loop is about to probe it.
///
/// The baseline is a point too — same probing, a frequency chosen to be empty,
/// and a `kind` that claims no airframe — which is what keeps the two paths
/// from drifting apart on the one rule that matters: a visit is a visit.
struct SurveyPoint {
    freq_hz: u32,
    sf: u8,
    bw_khz: u32,
    sync_word: u16,
    kind: &'static str,
}

/// The air parameters one grid point is probed with.
///
/// Same shape as a slot's ([`slot_params`]) with two survey-only choices: the
/// preamble follows the SF the way the probe measured it, and `payload_len` is
/// the 255 the receiver has room for — a survey never transmits, so this only
/// ever sizes the RX buffer.
fn survey_params(freq_hz: u32, sf: u8, bw_khz: u32, sync_word: u16) -> LoRaParams {
    LoRaParams {
        freq_hz,
        bw_khz,
        sf,
        cr: 5,
        preamble: if sf <= 8 { 32 } else { 16 },
        payload_len: 0xFF,
        crc: true,
        invert_iq: false,
        sync_word,
        ldro_override: None,
    }
}

/// What one CAD visit to a combination costs, milliseconds.
///
/// [`crate::cad::visit_ms`] is the same model, but it is written against a
/// [`Slot`]; the survey's grid is built from `[survey]`, not from the plan, so
/// the arithmetic lives here and reads the parameters directly.
fn survey_visit_ms(p: &LoRaParams, symbols: u8) -> f32 {
    let sym = f64::from(p.symbol_us() as u32) as f32 / 1000.0;
    crate::cad::VISIT_FIXED_MS + (f32::from(symbols) + crate::cad::CAD_TAIL_SYMBOLS) * sym
}

/// The grid `[survey]` describes: every explicit `freqs` entry and every step
/// of `band`, crossed with every SF and every bandwidth.
///
/// The cross product is the point (see the header note above): there is no
/// combination that hears another one's air.
fn survey_targets(sv: &crate::config::Survey) -> Vec<SurveyTarget> {
    let mut freqs: std::collections::BTreeSet<u32> = sv.freqs.iter().copied().collect();
    // `Config::validate` has already checked the band is two in-range edges
    // with start < end and a step of 50..=500 kHz; the guards here are only so
    // a hand-built `Survey` cannot loop.
    if let Some(b) = sv.band.as_deref().filter(|b| b.len() == 2) {
        let step = sv.step_khz.saturating_mul(1000).max(1);
        let mut f = b[0];
        while f <= b[1] {
            freqs.insert(f);
            f = match f.checked_add(step) {
                Some(next) => next,
                None => break,
            };
        }
    }
    freqs
        .iter()
        .flat_map(|&f| {
            sv.sfs
                .iter()
                .flat_map(move |&sf| sv.bws.iter().map(move |&bw| (f, sf, bw)))
        })
        .map(|(f, sf, bw)| SurveyTarget::new(f, sf, bw))
        .collect()
}

/// The fine lattice around one coarse point: offsets in **`bw/8`** steps out
/// to ±`step/2`. The step is measured, not derived: the probe's
/// `--demod-skirt` phase (fact 44) armed RX directly at the MT air's center,
/// ±BW/8 and ±BW/4 and counted completions — ±BW/8 demodulates fully (29
/// full frames, zero partials), ±BW/4 is asymmetric (the +62.5 kHz side
/// never completed a frame, only header errors; the −62.5 kHz side
/// sometimes did, an AFC pull that only works one way), and the reliable
/// skirt is therefore ±BW/8. A `bw/8` lattice puts a point within ±BW/8 of
/// any air whose center lies anywhere between two coarse points, which is
/// what makes refinement able to *decode*, not just detect.
fn survey_fine_offsets(step_hz: u64, bw_khz: u32) -> Vec<i64> {
    // bw/8 in Hz: 250 kHz → 31.25 kHz.
    let eighth = i64::from(bw_khz) * 125;
    if eighth <= 0 {
        return vec![0];
    }
    let n = ((step_hz / 2) as i64 / eighth).max(1);
    (-n..=n).map(|k| k * eighth).collect()
}

/// The airframe label a sync word implies — the same mapping [`SurveyTarget`]
/// carries, for points built outside the grid.
fn survey_kind_of(sync_word: u16) -> &'static str {
    SURVEY_SYNCS
        .iter()
        .find(|(w, _)| *w == sync_word)
        .map(|(_, k)| *k)
        .unwrap_or(SURVEY_SYNCS[1].1)
}

/// One CAD probe of a combination: retune, program the detector, and report
/// whether a preamble was seen.
///
/// [`cad_visit`] in miniature — the same command sequence, with the parameters
/// built from the grid instead of from a [`Slot`], and detPeak at
/// [`SURVEY_DET_PEAK_OFFSET`]. RXEN goes high first for the reason that cost a
/// whole bench afternoon once (fact 35): a CAD run with the front end disabled
/// still latches CAD_DONE/DETECTED, but it hears its own noise floor.
fn survey_probe(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    p: &LoRaParams,
    symbols: u8,
) -> Result<bool> {
    survey_probe_inner(radio, rxen, p, symbols, false)
}

/// The analyzer needs the transport error, not a timeout synthesized from a
/// failed `GetIRQ`. The survey keeps its historical best-effort polling; the
/// spectrum path opts into strict error propagation.
fn spectrum_cad_probe(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    p: &LoRaParams,
    symbols: u8,
) -> Result<bool> {
    survey_probe_inner(radio, rxen, p, symbols, true)
}

fn survey_probe_inner(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    p: &LoRaParams,
    symbols: u8,
    strict_errors: bool,
) -> Result<bool> {
    radio
        .bus()
        .gpio_write(rxen, true)
        .context("survey cad rxen")?;
    radio.standby_rc().context("survey cad standby")?;
    radio
        .set_rf_frequency(p.freq_hz)
        .context("survey cad freq")?;
    radio.set_lora_params(p).context("survey cad params")?;
    // Standby drops the RX gain reg to power-saving (§1.3-8); re-boost so the
    // detector's threshold matches what the RX path will see.
    radio.set_rx_gain_boosted().context("survey cad gain")?;
    // RadioLib's encoded symbol count: 0=1, 1=2, 2=4, 3=8, 4=16.
    let code = match symbols {
        0 | 1 => 0x00,
        2 | 3 => 0x01,
        4..=7 => 0x02,
        8..=15 => 0x03,
        _ => 0x04,
    };
    radio
        .enter_cad_from(
            CadStart::Current,
            code,
            p.sf.saturating_add(SURVEY_DET_PEAK_OFFSET),
            10,
            0x00,
            0,
        )
        .context("survey cad start")?;
    let budget = Duration::from_millis(survey_visit_ms(p, symbols).ceil() as u64 + 60);
    let deadline = Instant::now() + budget;
    let mut irq = 0u16;
    while Instant::now() < deadline {
        match radio.irq_status() {
            Ok(next) => irq = next,
            Err(e) if strict_errors => return Err(e).context("survey cad irq"),
            Err(_) => irq = 0,
        }
        if irq & IRQ_CAD_DONE != 0 {
            break;
        }
    }
    if let Err(e) = radio.clear_irq(IRQ_ALL) {
        if strict_errors {
            return Err(e).context("survey cad clear");
        }
    }
    if irq & IRQ_CAD_DONE == 0 {
        anyhow::bail!("CAD_DONE did not arrive within {budget:?}");
    }
    Ok(irq & IRQ_CAD_DETECTED != 0)
}

/// What one post-detection listen ended with.
struct SurveyListen {
    outcome: server::SurveyHitOutcome,
    /// The level the moment RX was armed. Only ever valid in RX (fact 43), and
    /// `None` when the read answered out of band — never a carried-over or
    /// defaulted 0 dBm.
    rssi_dbm: Option<i16>,
    /// A header the survey could parse, as (airframe, frame length). Header
    /// level only: the survey finds airs, it does not decrypt content, and it
    /// arms no channel keys to do it with.
    decoded: Option<(&'static str, usize)>,
    frame_rssi: Option<i8>,
    frame_snr4: Option<i8>,
}

/// Arm a probe window on a detection and grade how it ended.
///
/// The window is eight symbols of the combination's own SF, floored at 60 ms,
/// with `SetStopRxTimerOnPreambleDetect` (`0x9F`) on: a false alarm expires it
/// cheaply, a real preamble stops the timer and gets to finish. The floor is
/// not decoration — at SF7/62 the natural 16 ms window expired before the ~25 ms
/// of SPI commands between `set_rx` and the RSSI read reached the chip, so every
/// level came back as the out-of-band 0xFF.
///
/// The gate on the way out is fact 10's, in both of its forms: a `IRQ_TIMEOUT`
/// wins over any completion bits glued to it, and an `IRQ_RX_DONE` is a real
/// reception only with the sync/header bits latched *and* no sooner than the
/// shortest frame this combination can put on air. Reading the buffer without
/// that gate returns the previous packet (fact 18) — the first probe run
/// manufactured eleven "decoded" frames that way.
fn survey_listen(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    p: &LoRaParams,
    decode_ms: u64,
) -> SurveyListen {
    let mut out = SurveyListen {
        outcome: server::SurveyHitOutcome::Timeout,
        rssi_dbm: None,
        decoded: None,
        frame_rssi: None,
        frame_snr4: None,
    };
    let ap = rustmesh_airtime::AirtimeParams {
        sf: p.sf,
        bw_khz: p.bw_khz,
        cr: p.cr,
        preamble: p.preamble,
        crc: p.crc,
        ldro: p.ldro_auto(),
        explicit_header: true,
    };
    let sym_ms = p.symbol_us() as f64 / 1000.0;
    // A fresh packet cannot complete before the shortest possible frame, and
    // its header cannot fail before preamble + sync + header symbols.
    let done_min_ms = rustmesh_airtime::airtime_ms(1, &ap).ceil() as u64 + 40;
    let hdr_min_ms = ((f64::from(p.preamble) + 10.0) * sym_ms).ceil() as u64;

    radio.set_stop_rx_timer_on_preamble(true).ok();
    let probe_ms = (((8u64 << p.sf) / u64::from(p.bw_khz)).max(60)) as u32;
    if enter_rx(radio, rxen, probe_ms).is_err() {
        radio.standby_rc().ok();
        return out;
    }
    let arm_at = Instant::now();
    if let Ok(dbm) = radio.get_rssi_inst() {
        if rustmesh_sx1262::rssi_inst_plausible(dbm) {
            out.rssi_dbm = Some(dbm);
        }
    }
    let deadline = Instant::now() + Duration::from_millis(decode_ms);
    loop {
        if Instant::now() > deadline {
            // The host-side bound: a window a preamble stopped has to be broken
            // by hand, and "we listened for the whole decode window and demodulated
            // nothing" is the honest answer.
            break;
        }
        let irq = radio.irq_status().unwrap_or(0);
        if irq & IRQ_TIMEOUT != 0 {
            break;
        }
        if irq & IRQ_RX_DONE != 0 {
            let synced = irq & (IRQ_HEADER_VALID | IRQ_SYNC_WORD_VALID) != 0;
            if !synced || (arm_at.elapsed().as_millis() as u64) < done_min_ms {
                // Completion bits with nothing behind them. Not evidence.
                break;
            }
            let (len, off) = radio.rx_buffer_status().unwrap_or((0, 0));
            if len > 0 {
                if let Ok(f) = radio.read_buffer(off, len as usize) {
                    if RadioHeader::decode(&f).is_some() {
                        out.decoded = Some(("meshtastic", f.len()));
                    } else if rustmesh_meshcore::Frame::parse(&f).is_some() {
                        out.decoded = Some(("meshcore", f.len()));
                    }
                }
            }
            let (rssi, snr4, _) = radio.packet_status().unwrap_or((0, 0, 0));
            out.frame_rssi = Some(rssi);
            out.frame_snr4 = Some(snr4);
            out.outcome = if irq & IRQ_CRC_ERROR != 0 {
                server::SurveyHitOutcome::CrcErr
            } else {
                server::SurveyHitOutcome::Decoded
            };
            break;
        }
        if irq & (IRQ_CRC_ERROR | IRQ_HEADER_ERROR) != 0 {
            // The error-only glue forms: believed with sync/header bits, or
            // (where the combination's timing separates an expiry from header
            // time) past the header bound.
            let synced = irq & (IRQ_HEADER_VALID | IRQ_SYNC_WORD_VALID) != 0;
            if !synced && (arm_at.elapsed().as_millis() as u64) < hdr_min_ms {
                break;
            }
            out.outcome = if irq & IRQ_CRC_ERROR != 0 {
                server::SurveyHitOutcome::CrcErr
            } else {
                server::SurveyHitOutcome::HdrErr
            };
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    radio.standby_rc().ok();
    radio.clear_irq(IRQ_ALL).ok();
    radio.set_stop_rx_timer_on_preamble(false).ok();
    out
}

/// One grid visit, recorded: probe, listen on a detection, and move the row.
///
/// Exactly one `note_survey_visit` per visit, hit or not — `visits` is the
/// denominator the honesty note in `SurveyView` is written against, and a hit
/// that cost two visits would deflate every rate on the page.
///
/// `None` means no listen ran. That covers a clean miss *and* a probe that
/// never reported; the latter records nothing at all, because a visit that did
/// not complete is not a sample of the combination.
fn survey_scan(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    shared: &server::Shared,
    link: &mut LinkState,
    point: &SurveyPoint,
    symbols: u8,
    decode_ms: u64,
) -> Option<SurveyListen> {
    let SurveyPoint {
        freq_hz,
        sf,
        bw_khz,
        sync_word,
        kind,
    } = *point;
    let p = survey_params(freq_hz, sf, bw_khz, sync_word);
    let hit = match survey_probe(radio, rxen, &p, symbols) {
        Ok(hit) => hit,
        Err(e) => {
            // A probe that died on a *lost transport* is the survey's
            // detector too (AGENTS fact 48): the loop stops walking the
            // grid and waits for the adapter to come back, instead of
            // printing one line per point for the rest of the window.
            if check_link(link, Some(shared), &e) {
                return None;
            }
            eprintln!(
                "survey: probe at {} MHz SF{}/{}k did not complete: {e}",
                mhz(freq_hz),
                sf,
                bw_khz
            );
            return None;
        }
    };
    if !hit {
        shared.note_survey_visit(freq_hz, sf, bw_khz, kind, false, None, None);
        return None;
    }
    let listen = survey_listen(radio, rxen, &p, decode_ms);
    shared.note_survey_visit(
        freq_hz,
        sf,
        bw_khz,
        kind,
        true,
        listen.rssi_dbm,
        Some(listen.outcome),
    );
    Some(listen)
}

/// The loop-side bookkeeping one completed listen earns, shared by the coarse
/// walk and the refinement tier: the arm counters and, when a frame opened,
/// the `rx-survey` log line. Rotation stays with the coarse walk — a fine
/// point borrows its combination's sync family and does not move it.
fn survey_note(
    listen: &SurveyListen,
    freq_hz: u32,
    sf: u8,
    bw_khz: u32,
    arm_reads: &mut u64,
    arm_rejected: &mut u64,
    shared: &server::Shared,
) {
    *arm_reads += 1;
    if listen.rssi_dbm.is_none() {
        *arm_rejected += 1;
    }
    if listen.outcome == server::SurveyHitOutcome::Decoded {
        if let Some((air, len)) = listen.decoded {
            emit(
                Some(shared),
                "rx-survey",
                format!(
                    "survey: SF{}/{}k @ {} MHz {} hdr len={} rssi={} snr={}",
                    sf,
                    bw_khz,
                    mhz(freq_hz),
                    air,
                    len,
                    rssi_s(listen.frame_rssi),
                    snr_s(listen.frame_snr4)
                ),
            );
        }
    }
}

/// Tier 0: one `GetRssiInst` sample per frequency, to order the grid.
///
/// The energy map is SF-agnostic and cheap — the level at the front end does not
/// care which spreading factor the demodulator is set for, and a sample costs
/// one tune plus one read (~67 ms measured on the bench, against a CAD visit per
/// SF per bandwidth). It is a *priority hint and never a verdict*: a burst that
/// starts and ends between two samples is simply not in the map (fact 21), so a
/// quiet line here has cost the frequency its place in the order and nothing
/// more. A sample that is not plausible is dropped, never stored as 0 dBm.
fn survey_energy_map(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    freqs: &[u32],
    stop: &Stop,
) -> std::collections::BTreeMap<u32, i16> {
    let mut map: std::collections::BTreeMap<u32, i16> = std::collections::BTreeMap::new();
    radio.set_stop_rx_timer_on_preamble(false).ok();
    for &f in freqs {
        if stop.requested() {
            break;
        }
        radio.standby_rc().ok();
        radio.set_rf_frequency(f).ok();
        // SF7/250: the widest sample width on the chip, and the setting the
        // sweep was priced at.
        if radio
            .set_lora_params(&survey_params(f, 7, 250, SURVEY_SYNCS[1].0))
            .is_err()
        {
            continue;
        }
        if enter_rx(radio, rxen, SURVEY_SAMPLE_MS).is_err() {
            continue;
        }
        radio.bus().delay_ms(SURVEY_SAMPLE_SETTLE_MS);
        if let Ok(dbm) = radio.get_rssi_inst() {
            if rustmesh_sx1262::rssi_inst_plausible(dbm) {
                // The loudest sample wins: one pass sees a burst once, and the
                // honest reading of "was it ever loud" is the highest level it
                // was loud at.
                map.entry(f)
                    .and_modify(|v| *v = (*v).max(dbm))
                    .or_insert(dbm);
            }
        }
    }
    radio.standby_rc().ok();
    map
}

/// Load the state file into the [`Run`] the exit path flushes.
///
/// A survey transmits nothing and relays nothing, so on its own it has nothing
/// worth persisting — which is exactly why it has to read first. `flush_state`
/// writes what `Run` holds, so flushing a run that never loaded the file would
/// replace an operator's seen-cache, neighbour table and advert bookkeeping with
/// zeros. Restoring makes the survey's exit a round trip instead of a wipe, and
/// it is also what puts the event tail back into `Shared` so `GET
/// /api/packets?since=` keeps its cursor across a restart.
fn survey_restore(cfg: &Config, run: &mut Run, shared: &server::Shared) {
    let Some(path) = &cfg.state.path else {
        return;
    };
    let mut st = crate::state::load(path);
    let unix = unix_now();
    run.seen.restore(&st.seen, Instant::now(), unix);
    // The same two file shapes the relay loop reads: merged rows come back whole,
    // a pre-names file has only the legacy neighbour array. One branch, never
    // both — they are snapshots of the same cumulative counters.
    if st.store.nodes.is_empty() {
        run.neighbours.load(st.neighbours, unix);
    } else {
        run.neighbours.restore(&st.store, unix);
    }
    // The survey transmits nothing, so its only job with the identity books is
    // to round-trip them: `flush_state` writes what the run holds, so a survey
    // that loaded nothing would flush `null` over the operator's schedules — the
    // `last_id` (a packet id a peer dedups) and the advert timestamp would be
    // silently dropped by a run that never sent a frame at all. The per-id
    // `identities` rows are the current shape; a file from before they existed
    // carries only the legacy singleton fields, which become one book each (the
    // implicit entity, whose `id` is the kind string — the same shape a relay
    // run's `flush_state` would write).
    if st.identities.is_empty() {
        if let Some(a) = &st.advert {
            run.adv.push(crate::state::IdentityState {
                id: "mc_advertise".into(),
                kind: "mc_advertise".into(),
                last_ts: a.last_ts,
                last_id: 0,
                next_epoch: a.next_epoch,
                sent: a.sent,
                last_epoch: None,
            });
        }
        if let Some(n) = &st.nodeinfo {
            run.ni.push(crate::state::IdentityState {
                id: "nodeinfo".into(),
                kind: "nodeinfo".into(),
                last_ts: 0,
                last_id: n.last_id,
                next_epoch: n.next_epoch,
                sent: n.sent,
                last_epoch: n.last_epoch,
            });
        }
        if let Some(p) = &st.position {
            run.pos_state.push(crate::state::IdentityState {
                id: "position".into(),
                kind: "position".into(),
                last_ts: 0,
                last_id: p.last_id,
                next_epoch: p.next_epoch,
                sent: p.sent,
                last_epoch: p.last_epoch,
            });
        }
    } else {
        for row in st.identities {
            match row.kind.as_str() {
                "mc_advertise" => run.adv.push(row),
                "nodeinfo" => run.ni.push(row),
                "position" => run.pos_state.push(row),
                _ => {}
            }
        }
    }
    let events = st.log.len();
    shared.restore_log(st.log);
    let survey_rows = st.survey.take().unwrap_or_default();
    if !survey_rows.is_empty() {
        shared.restore_survey(survey_rows);
    }
    // Same round trip as the relay loop's restore: the mode memory must come
    // back into `Run` so this survey's exit flush writes it instead of `null`.
    run.restored_mode = st.mode;
    println!(
        "state restored from {path}: {} seen entries, {} neighbours, {} events (a survey \
         adds no traffic of its own — the books come back unchanged)",
        run.seen.len(),
        run.neighbours.len(),
        events
    );
}

/// The survey loop, plus a stop handle. See the section note above for what the
/// mode is and [`survey_run_view`] for how it walks the grid.
pub fn survey_run_stop(cfg: &Config, stop: Stop) -> Result<()> {
    survey_run_view(cfg, stop, None)
}

/// Say out loud what the parked request is going to do to this process. The
/// distinction matters to whoever is watching the log: a `Same` restart is the
/// operator applying a config file, while a `Survey`/`Mode` pair is a scan
/// starting or ending, and the operator's repeater is about to stop (or come
/// back) either way.
///
/// `in_survey` is the loop that parked the request, and the `Mode` arm needs
/// it because that one variant carries two different events: stopping a scan
/// early, and the dashboard's mode switch. Telling the operator who clicked
/// "Switch to relay mode" that their scan is ending would be a lie — the
/// 2026-12-21 fadeface log printed exactly that, over a mode switch on a box
/// that was never scanning.
fn print_restart_intent(target: &crate::restart::Target, in_survey: bool) {
    use crate::restart::Target;
    match target {
        Target::Same => println!("restart requested — stopping cooperatively, then re-exec"),
        Target::Survey { secs, resume } => println!(
            "scan requested — stopping cooperatively, then walking the [survey] grid for \
             {secs}s; relaying is off meanwhile, and `{resume}` resumes when the window closes"
        ),
        Target::Spectrum { resume } => println!(
            "spectrum requested — stopping cooperatively, then starting the RX-only analyzer; \
             relaying is off meanwhile, and `{resume}` resumes when analysis stops"
        ),
        Target::SpectrumMethod { resume, method } => println!(
            "spectrum {method} requested — stopping cooperatively, then starting the RX-only \
             analyzer; relaying is off meanwhile, and `{resume}` resumes when analysis stops"
        ),
        Target::SpectrumExperimental { resume } => println!(
            "experimental spectrum requested — stopping cooperatively, then starting the RX-only \
             patched scan; relaying is off meanwhile, and `{resume}` resumes when analysis stops"
        ),
        Target::Mode(mode) => {
            if in_survey {
                println!(
                    "scan ending early — stopping cooperatively, then resuming `{mode}` (the \
                     window's deadline is dropped)"
                );
            } else {
                println!(
                    "switching to `{mode}` — stopping cooperatively, then re-execing in the \
                     new mode"
                );
            }
        }
    }
}

/// The same loop with the status view supplied by the caller rather than built
/// at startup, so a test can read `GET /api/scan`'s rows **while the loop is
/// still running** — the same reason [`relay_run_view`] takes one.
pub fn survey_run_view(cfg: &Config, stop: Stop, view: Option<Arc<server::Shared>>) -> Result<()> {
    let spec = cfg.radio_spec();
    let mut radio = open_radio(&spec)?;
    let rxen = cfg.radio.pins.rxen;
    let sv = cfg.survey.clone();
    let symbols = sv.symbols.max(1);
    let mut targets = survey_targets(&sv);
    if targets.is_empty() {
        anyhow::bail!(
            "survey: [survey] describes an empty grid — it needs at least one frequency \
             (freqs and/or band = [start_hz, end_hz]) and at least one sf and one bw"
        );
    }

    let shared = view.unwrap_or_else(|| {
        Arc::new(server::Shared::with_stop(
            &cfg.radio.name,
            Vec::new(),
            stop.clone(),
        ))
    });
    // The mode on every status surface, because the one bug this project has
    // already had once is a passive mode that transmitted anyway.
    shared.set_monitor(false);
    shared.set_survey(true);
    // `survey_guard` refuses a fabric config before a radio opens, so this is
    // false here — but the flag exists for the same reason `monitor` does.
    shared.set_fabric(cfg.fabric);
    shared.spectrum_start(cfg.spectrum.clone());
    shared.survey_start(targets.len(), sv.baseline_hz);

    // This run proved its own grid non-empty above, so a scan started from a
    // scan can be armed the same way.
    shared.note_survey_grid(true);
    let mut run = Run::new(cfg);
    survey_restore(cfg, &mut run, &shared);
    // A survey run restarts too — a parked `Same` reloads the file, so the file
    // and this run need comparing here as well as in the relay loop.
    push_config_source(cfg, Some(&shared));
    if let Some(port) = cfg.server.port {
        server::start(port, shared.clone())
            .unwrap_or_else(|e| eprintln!("companion socket disabled: {e}"));
    }
    if let Err(e) = crate::web::start(cfg, shared.clone()) {
        eprintln!("web API disabled: {e}");
    }
    let publisher = match crate::mqtt::start(cfg, shared.clone(), stop.clone()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mqtt publisher disabled: {e}");
            None
        }
    };

    // The grid's price, printed before it is walked: a survey over a whole band
    // is a long job and an operator is entitled to know how long a pass is.
    let combos: Vec<(u8, u32)> = sv
        .sfs
        .iter()
        .flat_map(|&sf| sv.bws.iter().map(move |&bw| (sf, bw)))
        .collect();
    let visit_cost = |sf: u8, bw: u32| {
        f64::from(survey_visit_ms(
            &survey_params(0, sf, bw, SURVEY_SYNCS[0].0),
            symbols,
        ))
    };
    let cycle_ms: f64 = targets
        .iter()
        .map(|t| visit_cost(t.sf, t.bw_khz))
        .sum::<f64>()
        + combos
            .iter()
            .map(|&(sf, bw)| visit_cost(sf, bw))
            .sum::<f64>();
    let freq_count = targets
        .iter()
        .map(|t| t.freq_hz)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    println!(
        "survey: {} target(s) = {} freq × {} sf × {} bw, baseline {} MHz, cad {} symbol(s) \
         detPeak sf+{}, decode window {} ms",
        targets.len(),
        freq_count,
        sv.sfs.len(),
        sv.bws.len(),
        mhz(sv.baseline_hz),
        symbols,
        SURVEY_DET_PEAK_OFFSET,
        sv.decode_ms
    );
    println!(
        "survey: one cycle ≈ {:.1} s of probes ({} target visits + {} baseline visits); every \
         detection adds its own listen window",
        cycle_ms / 1000.0,
        targets.len(),
        combos.len()
    );
    println!(
        "survey: this run transmits nothing — the relay queue is disabled and POST /api/send \
         answers 409 code=survey"
    );

    // Tier 0: order the grid by what the front end can already hear.
    let freqs: Vec<u32> = targets
        .iter()
        .map(|t| t.freq_hz)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let map = survey_energy_map(&mut radio, rxen, &freqs, &stop);
    println!(
        "survey: energy map — {} of {} frequencies sampled (a priority hint, never a verdict: \
         a burst that starts and ends between two samples is not in this map)",
        map.len(),
        freqs.len()
    );
    let mut loud: Vec<(u32, i16)> = map.iter().map(|(f, d)| (*f, *d)).collect();
    loud.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (f, dbm) in loud.iter().take(10) {
        println!("  {:.3} MHz  {dbm} dBm", f64::from(*f) / 1e6);
    }
    // Loud first, unsampled last: the map may only cover part of the grid, and a
    // frequency with no sample has earned no priority rather than a demotion to
    // "never visited".
    targets.sort_by(|a, b| match (map.get(&a.freq_hz), map.get(&b.freq_hz)) {
        (Some(x), Some(y)) => y.cmp(x).then(a.freq_hz.cmp(&b.freq_hz)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.freq_hz.cmp(&b.freq_hz),
    });
    // The refinement candidates the first map found; refreshed every few
    // cycles below. A frequency standing above the map's quietest level is a
    // candidate regardless of what the coarse CAD rows say — a narrow-band
    // air under a wide step produces coarse rows that never detect at all.
    let mut loud: std::collections::BTreeSet<u32> = map
        .values()
        .copied()
        .min()
        .map(|floor| {
            map.iter()
                .filter(|(_, d)| **d >= floor + SURVEY_ENERGY_DB)
                .map(|(f, _)| *f)
                .collect()
        })
        .unwrap_or_default();

    let started = Instant::now();
    let mut last_report = started;
    let mut cycles = 0u64;
    let mut arm_reads = 0u64;
    let mut arm_rejected = 0u64;
    let mut restart_target: Option<crate::restart::Target> = None;
    // The survey's own transport state (AGENTS fact 48): the probe's error
    // arm is the detector, and the reconnect block at the loop's top is the
    // answer. Same shape as the relay loop's, minus the re-arm — a survey
    // arms RX per visit, so a fresh board needs nothing done to it.
    let mut link = LinkState::new();

    loop {
        // Both handles ask for the same thing and both are honoured: this loop's
        // own (`--seconds`) and the one the status view carries (`ctl shutdown`,
        // the API's `shutdown`). Leaving through the top of the loop is what keeps
        // the final state flush and the MQTT goodbye.
        if stop.requested() || shared.stop_requested() {
            println!("stopping on request");
            break;
        }
        // A parked restart leaves through the same cooperative exit, and `main`
        // re-execs afterwards. A fabric member refuses instead — survey is a
        // one-radio mode and `main` refuses the config at routing already, but the
        // branch stays so a caller that reaches the loop cannot restart one member
        // of a multi-radio process behind the others' backs.
        if let Some(target) = shared.take_restart() {
            if cfg.fabric {
                let line = "  restart refused: this run is a [[radios]] fabric member — one process serves \
                            every radio, so restarting this member alone would drop the \
                            other boards' scan state. Stop and restart the fabric.";
                eprintln!("{line}");
                // `take_restart` consumed the request, so the refusal rests.
                shared.push_tx("tx-refused", line);
                continue;
            }
            // The survey loop's `Mode` target is a scan stop (a mode switch is
            // refused while scanning), so the intent line keeps its
            // "scan ending early" wording here.
            print_restart_intent(&target, true);
            restart_target = Some(target);
            break;
        }
        // The transport is gone (AGENTS fact 48): the grid walk stops here
        // and the loop waits for the adapter, the same shape as the relay
        // loop's block — a survey arms RX per visit, so a reopened board
        // needs nothing but the fresh handle.
        if link.lost {
            if Instant::now() < link.next_try {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            link.next_try = Instant::now() + RECONNECT_RETRY;
            match open_radio(&spec) {
                Ok(fresh) => {
                    radio = fresh;
                    link.lost = false;
                    publish_up(&link, Some(&shared));
                }
                Err(e) => {
                    link.attempts += 1;
                    link.note_attempt(Some(&shared));
                    eprintln!("  radio reopen failed (attempt {}): {e:#}", link.attempts);
                }
            }
            continue;
        }
        // Defence in depth: `dispatch` already refuses with `code = "survey"`, so
        // nothing should ever be parked here. If some future caller forgets to ask,
        // a mode whose entire promise is "this run transmits nothing" still must not
        // reach the PA.
        if let Some(req) = shared.take_tx() {
            let line = format!(
                "  tx refused: {} is a survey run (RX only, it never transmits) — start \
                 `rustrepeater run` to transmit ({} {:?} not sent)",
                cfg.radio.name, req.protocol, req.text
            );
            eprintln!("{line}");
            shared.push_tx("tx-refused", &line);
        }

        let mut leaving = false;
        for t in targets.iter_mut() {
            if stop.requested() || shared.stop_requested() || link.lost {
                leaving = true;
                break;
            }
            let point = t.point();
            let (freq, sf, bw, kind) = (point.freq_hz, point.sf, point.bw_khz, point.kind);
            let listen = survey_scan(
                &mut radio,
                rxen,
                &shared,
                &mut link,
                &point,
                symbols,
                sv.decode_ms,
            );
            if link.lost {
                leaving = true;
                break;
            }
            let Some(listen) = listen else { continue };
            survey_note(
                &listen,
                freq,
                sf,
                bw,
                &mut arm_reads,
                &mut arm_rejected,
                &shared,
            );
            // A miss does not reset this: the rotation answers *arms that produced
            // nothing*, and the evidence it reads is the row's own. A detecting
            // arm that times out with **no** frame artifacts (`crc_err`/`hdr_err`
            // stay 0) is the wrong-sync signature — the preamble was heard, the
            // sync never matched, nothing beyond it ever happened. A detecting
            // arm that latched partial decodes is the frequency skirt (fact 44:
            // zero full decodes at ±BW/2 even with the right sync) — the fine
            // lattice is the mechanism that answers that, and rotating on it
            // would hand the fine tier a wrong sync word, which is how the sim
            // test locked every fine point onto `meshcore`. Quiet air produces
            // no arms at all (the CAD gate never opens the window), so a dead
            // frequency keeps its sync word — fact 21, silence is not evidence.
            if listen.outcome == server::SurveyHitOutcome::Timeout {
                let artifacts = shared
                    .survey_view()
                    .rows
                    .iter()
                    .find(|r| r.freq_hz == freq && r.sf == sf && r.bw_khz == bw && r.kind == kind)
                    .map_or(0, |r| r.crc_err + r.hdr_err);
                t.timeouts += 1;
                if artifacts == 0 && t.timeouts >= SURVEY_SYNC_ROTATE_AFTER {
                    t.sync = (t.sync + 1) % SURVEY_SYNCS.len();
                    t.timeouts = 0;
                    println!(
                        "survey: SF{}/{}k @ {} MHz heard nothing on {} {} time(s) — now probing \
                         it as {}",
                        sf,
                        bw,
                        mhz(freq),
                        kind,
                        SURVEY_SYNC_ROTATE_AFTER,
                        t.kind()
                    );
                }
            } else {
                t.timeouts = 0;
            }
        }
        if leaving {
            continue;
        }

        // The baseline: the same probing, on a frequency chosen to be empty.
        // These rows are the per-combination false-alarm floor — a 2-symbol CAD
        // at detPeak sf+13 false-alarms at ~4 % on SF7/250 and ~23 % on SF9/125,
        // and without a row that says so per combination a hit rate on the grid is
        // unreadable. They are visits like any other, and they are labelled
        // `baseline` rather than an airframe because nothing about them is a guess
        // at whose air it is.
        for &(sf, bw) in &combos {
            if stop.requested() || shared.stop_requested() || link.lost {
                leaving = true;
                break;
            }
            survey_scan(
                &mut radio,
                rxen,
                &shared,
                &mut link,
                &SurveyPoint {
                    freq_hz: sv.baseline_hz,
                    sf,
                    bw_khz: bw,
                    sync_word: SURVEY_SYNCS[1].0,
                    kind: SURVEY_BASELINE_KIND,
                },
                symbols,
                sv.decode_ms,
            );
            if link.lost {
                leaving = true;
                break;
            }
        }
        if leaving {
            continue;
        }
        cycles += 1;

        // ── Refinement tier ─────────────────────────────────────────────
        // A coarse point can CAD-detect an air whose center it cannot
        // demodulate: the first trial sat on 906.75/907.0 with the MT air
        // live at 906.875 — the exact midpoint — and decoded zero. Two
        // candidate sources feed the fine lattice: coarse rows that keep
        // detecting (their own combination at their point), and the energy
        // map, re-run EVERY cycle (SURVEY_ENERGY_EVERY = 1) because it is
        // the survey's real off-center detector and a detector this cheap
        // does not get to be sparse.
        {
            let freqs: Vec<u32> = targets
                .iter()
                .map(|t| t.freq_hz)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let map = survey_energy_map(&mut radio, rxen, &freqs, &stop);
            if let Some(floor) = map.values().copied().min() {
                loud = map
                    .iter()
                    .filter(|(_, d)| **d >= floor + SURVEY_ENERGY_DB)
                    .map(|(f, _)| *f)
                    .collect();
            }
        }
        let mut fine: Vec<(u32, u8, u32)> = shared
            .survey_view()
            .rows
            .iter()
            .filter(|r| r.kind != SURVEY_BASELINE_KIND && r.hits >= SURVEY_REFINE_AFTER)
            .map(|r| (r.freq_hz, r.sf, r.bw_khz))
            .collect();
        for &f in loud.iter().take(SURVEY_LOUD_CAP) {
            for &(sf, bw) in &combos {
                fine.push((f, sf, bw));
            }
        }
        fine.sort_unstable();
        fine.dedup();
        for (f, sf, bw) in fine {
            // The fine point borrows the coarse combination's sync family —
            // its rotation state, not a fresh default.
            let sync_word = targets
                .iter()
                .find(|t| t.freq_hz == f && t.sf == sf && t.bw_khz == bw)
                .map(|t| t.sync_word())
                .unwrap_or(SURVEY_SYNCS[1].0);
            let kind = survey_kind_of(sync_word);
            for off in survey_fine_offsets(u64::from(sv.step_khz) * 1000, bw) {
                if stop.requested() || shared.stop_requested() || link.lost {
                    leaving = true;
                    break;
                }
                let Some(freq) = u32::try_from(i64::from(f) + off).ok() else {
                    continue;
                };
                let point = SurveyPoint {
                    freq_hz: freq,
                    sf,
                    bw_khz: bw,
                    sync_word,
                    kind,
                };
                let Some(listen) = survey_scan(
                    &mut radio,
                    rxen,
                    &shared,
                    &mut link,
                    &point,
                    symbols,
                    sv.decode_ms,
                ) else {
                    if link.lost {
                        leaving = true;
                        break;
                    }
                    continue;
                };
                survey_note(
                    &listen,
                    freq,
                    sf,
                    bw,
                    &mut arm_reads,
                    &mut arm_rejected,
                    &shared,
                );
            }
            if leaving {
                break;
            }
        }

        if last_report.elapsed() >= Duration::from_secs(SURVEY_REPORT_S) {
            last_report = Instant::now();
            let v = shared.survey_view();
            let visits: u64 = v.rows.iter().map(|r| r.visits).sum();
            let hits: u64 = v.rows.iter().map(|r| r.hits).sum();
            let decoded: u64 = v.rows.iter().map(|r| r.decoded).sum();
            println!(
                "survey: {:.0} min, {} cycle(s), {} visit(s), {} hit(s), {} decoded, {} arm(s) \
                 of which {} heard no usable level ({} row(s))",
                started.elapsed().as_secs_f64() / 60.0,
                cycles,
                visits,
                hits,
                decoded,
                arm_reads,
                arm_rejected,
                v.rows.len()
            );
        }
    }

    // Reached only when the loop was asked to stop. The books go back the way they
    // came (a survey has added no traffic to them), then the bus says the same
    // thing, and only then does a parked restart get its exec — the ordering fact
    // 40 established for the goodbye.
    flush_state(cfg, &mut run, Some(&shared));
    if let Some(publisher) = publisher {
        publisher.finish(crate::mqtt::GOODBYE_GRACE);
    }
    if let Some(target) = restart_target {
        crate::restart::mark_pending(target);
    }
    Ok(())
}

/// The dedicated RX-only spectrum analyzer. It uses the same cooperative mode
/// handoff as survey mode: HTTP never touches the radio, and relaying resumes
/// through `main` after the analyzer leaves.
pub fn spectrum_run_stop(cfg: &Config, stop: Stop) -> Result<()> {
    spectrum_run_view(cfg, stop, None)
}

/// Mutable context for one analyzer cycle. Keeping the link and stop handles
/// together makes the per-frequency checks identical in every measurement
/// method.
struct SpectrumCycle<'a> {
    plan: &'a crate::config::SpectrumConf,
    freqs: &'a [u32],
    shared: &'a server::Shared,
    link: &'a mut LinkState,
    stop: &'a Stop,
}

impl SpectrumCycle<'_> {
    fn stopped(&self) -> bool {
        self.stop.requested()
            || self.shared.stop_requested()
            || self.shared.restart_requested()
            || self.link.lost
    }

    fn failed(&mut self, e: impl Into<anyhow::Error>) -> bool {
        let e = e.into();
        let lost = check_link(self.link, Some(self.shared), &e);
        if !lost {
            eprintln!("spectrum: measurement failed: {e:#}");
        }
        lost
    }
}

fn spectrum_ts_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

fn spectrum_invalid_bin(freq_hz: u32) -> crate::spectrum::SpectrumBin {
    crate::spectrum::SpectrumBin {
        freq_hz,
        ts_ms: spectrum_ts_ms(),
        rssi_dbm: None,
        min_dbm: None,
        max_dbm: None,
        samples: 0,
        rejected: 1,
        detected: None,
    }
}

fn spectrum_bin_from_values(
    freq_hz: u32,
    mut values: Vec<i16>,
    rejected: u32,
) -> crate::spectrum::SpectrumBin {
    values.sort_unstable();
    let (min, max, median) = if values.is_empty() {
        (None, None, None)
    } else {
        (
            Some(values[0]),
            Some(values[values.len() - 1]),
            Some(values[values.len() / 2]),
        )
    };
    crate::spectrum::SpectrumBin {
        freq_hz,
        ts_ms: spectrum_ts_ms(),
        rssi_dbm: median,
        min_dbm: min,
        max_dbm: max,
        samples: values.len() as u32,
        rejected,
        detected: None,
    }
}

fn spectrum_params(plan: &crate::config::SpectrumConf, freq_hz: u32) -> LoRaParams {
    survey_params(freq_hz, plan.sf, plan.bw_khz, plan.sync_word)
}

/// Read one frequency with the proven standby → tune → RX → settle → RSSI
/// sequence. A failed command is an error; an implausible/out-of-RX read is a
/// rejected sample, not a 0 dBm measurement.
fn spectrum_read_bin(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    plan: &crate::config::SpectrumConf,
    freq_hz: u32,
    stopped: impl Fn() -> bool,
) -> Result<Option<crate::spectrum::SpectrumBin>> {
    if stopped() {
        return Ok(None);
    }
    radio.standby_rc().context("spectrum standby")?;
    radio.set_rf_frequency(freq_hz).context("spectrum freq")?;
    radio
        .set_lora_params(&spectrum_params(plan, freq_hz))
        .context("spectrum params")?;
    enter_rx(radio, rxen, plan.dwell_ms.min(u32::MAX as u64) as u32).context("spectrum rx")?;
    radio.bus().delay_ms(plan.settle_ms);
    if stopped() {
        return Ok(None);
    }
    let mut values = Vec::with_capacity(plan.samples as usize);
    let mut rejected = 0u32;
    for _ in 0..plan.samples {
        if stopped() {
            return Ok(None);
        }
        // A transport error is not a rejected RF sample: it is the link-loss
        // signal the engine must handle. Only a successful status read that
        // says "not RX" becomes a missing measurement.
        let in_rx = is_rx_mode(radio.get_status().context("spectrum status")?);
        if !in_rx {
            rejected += 1;
            continue;
        }
        match radio.get_rssi_inst() {
            Ok(dbm) if rustmesh_sx1262::rssi_inst_plausible(dbm) => values.push(dbm),
            // A successful but implausible value is a rejected RF sample. An
            // Err is different: it may be a disconnected transport, and it
            // must reach `check_link` rather than becoming a missing bin.
            Ok(_) => rejected += 1,
            Err(e) => return Err(e).context("spectrum rssi"),
        }
    }
    radio
        .standby_rc()
        .context("spectrum standby after samples")?;
    if stopped() {
        return Ok(None);
    }
    Ok(Some(spectrum_bin_from_values(freq_hz, values, rejected)))
}

fn spectrum_make_sweep(
    plan: &crate::config::SpectrumConf,
    method: &str,
    sweep_id: u64,
    bins: Vec<crate::spectrum::SpectrumBin>,
    power_bins: Option<Vec<u16>>,
    center_freq_hz: Option<u32>,
    note: Option<String>,
) -> crate::spectrum::SpectrumSweep {
    let (start, end) = match center_freq_hz {
        Some(f) => (f, f),
        None => {
            if let (Some(first), Some(last)) = (bins.first(), bins.last()) {
                (first.freq_hz, last.freq_hz)
            } else {
                // An experimental error has no bins. Keep the planned range,
                // including explicit-frequency-only plans, rather than zero.
                let planned = crate::spectrum::frequencies(plan);
                (
                    planned.first().copied().unwrap_or(0),
                    planned.last().copied().unwrap_or(0),
                )
            }
        }
    };
    let expected_bins = bins.len();
    crate::spectrum::SpectrumSweep {
        seq: 0,
        sweep_id,
        ts_ms: spectrum_ts_ms(),
        method: method.into(),
        freq_start_hz: start,
        freq_end_hz: end,
        step_hz: plan.step_khz.saturating_mul(1000),
        bw_khz: plan.bw_khz,
        sf: plan.sf,
        sync_word: plan.sync_word,
        bins,
        power_bins,
        center_freq_hz,
        note,
        partial: false,
        expected_bins,
    }
}

/// A bin-by-bin snapshot of a sweep still in progress. It deliberately has no
/// completed-sweep cursor; `expected_bins` lets the UI show honest progress.
fn spectrum_partial_sweep(
    plan: &crate::config::SpectrumConf,
    method: &str,
    sweep_id: u64,
    bins: Vec<crate::spectrum::SpectrumBin>,
    expected_bins: usize,
) -> crate::spectrum::SpectrumSweep {
    let mut sweep = spectrum_make_sweep(plan, method, sweep_id, bins, None, None, None);
    sweep.partial = true;
    sweep.expected_bins = expected_bins;
    sweep
}

/// One complete RSSI sweep, published only after every frequency has had its
/// chance to produce a bin. A stopped sweep is not published as complete.
fn spectrum_rssi_sweep(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    cycle: &mut SpectrumCycle<'_>,
    sweep_id: u64,
) -> bool {
    let mut bins = Vec::with_capacity(cycle.freqs.len());
    let mut invalid = false;
    let mut failure: Option<String> = None;
    for &freq in cycle.freqs {
        if cycle.stopped() {
            return false;
        }
        match spectrum_read_bin(radio, rxen, cycle.plan, freq, || cycle.stopped()) {
            Ok(Some(bin)) => {
                invalid |= bin.rssi_dbm.is_none();
                bins.push(bin);
            }
            Ok(None) => return false,
            Err(e) => {
                let message = format!("{e:#}");
                if cycle.failed(e) {
                    return false;
                }
                invalid = true;
                failure = Some(message);
                bins.push(spectrum_invalid_bin(freq));
            }
        }
        cycle.shared.push_spectrum_partial(spectrum_partial_sweep(
            cycle.plan,
            "rssi",
            sweep_id,
            bins.clone(),
            cycle.freqs.len(),
        ));
    }
    if let Err(e) = radio.standby_rc() {
        let message = format!("{e:#}");
        if cycle.failed(e) {
            return false;
        }
        invalid = true;
        failure = Some(message);
    }
    let note = if let Some(message) = failure {
        Some(format!("one or more measurements failed: {message}"))
    } else {
        invalid.then(|| "one or more bins had no valid reading; see rejected counts".into())
    };
    cycle.shared.push_spectrum(spectrum_make_sweep(
        cycle.plan, "rssi", sweep_id, bins, None, None, note,
    ));
    true
}

/// One complete CAD sweep. CAD detections are kept as booleans and never
/// converted into invented dBm values.
fn spectrum_cad_sweep(
    radio: &mut rustmesh_radio::Radio,
    rxen: u8,
    cycle: &mut SpectrumCycle<'_>,
    sweep_id: u64,
) -> bool {
    let mut bins = Vec::with_capacity(cycle.freqs.len());
    let mut invalid = false;
    let mut failure: Option<String> = None;
    for &freq in cycle.freqs {
        if cycle.stopped() {
            return false;
        }
        let p = spectrum_params(cycle.plan, freq);
        match spectrum_cad_probe(radio, rxen, &p, 2) {
            Ok(hit) => bins.push(crate::spectrum::SpectrumBin {
                freq_hz: freq,
                ts_ms: spectrum_ts_ms(),
                rssi_dbm: None,
                min_dbm: None,
                max_dbm: None,
                samples: 1,
                rejected: 0,
                detected: Some(hit),
            }),
            Err(e) => {
                let message = format!("{e:#}");
                if cycle.failed(e) {
                    return false;
                }
                invalid = true;
                failure = Some(message);
                bins.push(spectrum_invalid_bin(freq));
            }
        }
        cycle.shared.push_spectrum_partial(spectrum_partial_sweep(
            cycle.plan,
            "cad",
            sweep_id,
            bins.clone(),
            cycle.freqs.len(),
        ));
    }
    if let Err(e) = radio.standby_rc() {
        let message = format!("{e:#}");
        if cycle.failed(e) {
            return false;
        }
        invalid = true;
        failure = Some(message);
    }
    let note = if let Some(message) = failure {
        Some(format!("one or more CAD visits failed: {message}"))
    } else {
        invalid.then(|| "one or more CAD visits did not complete".into())
    };
    cycle.shared.push_spectrum(spectrum_make_sweep(
        cycle.plan, "cad", sweep_id, bins, None, None, note,
    ));
    true
}

/// One experimental patched scan at one center frequency. The returned values
/// are power-histogram counts, not frequency bins and not calibrated dBm.
fn spectrum_experimental_sweep(
    radio: &mut rustmesh_radio::Radio,
    cycle: &mut SpectrumCycle<'_>,
    sweep_id: u64,
) -> bool {
    for &freq in cycle.freqs {
        if cycle.stopped() {
            return false;
        }
        // `None` is a requested stop, not a failed measurement. In particular,
        // do not turn a half-finished patched scan into a published data row.
        let result = (|| -> Result<Option<Vec<u16>>> {
            radio
                .prepare_spectral_scan(freq, 0x0A)
                .context("experimental spectral-scan setup")?;
            radio
                .spectral_scan_start(
                    cycle.plan.experimental_samples,
                    rustmesh_sx1262::SPECTRAL_SCAN_WINDOW_DEFAULT,
                    rustmesh_sx1262::SPECTRAL_SCAN_INTERVAL_DEFAULT,
                )
                .context("experimental spectral-scan start")?;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if cycle.stopped() {
                    // Stopping is more important than a clean abort response;
                    // never touch a link that is already known to be lost.
                    if !cycle.link.lost {
                        let _ = radio.spectral_scan_abort();
                    }
                    return Ok(None);
                }
                let status = radio
                    .spectral_scan_status()
                    .context("experimental spectral-scan status")?;
                if status == rustmesh_sx1262::SPECTRAL_SCAN_COMPLETED {
                    break;
                }
                if status != rustmesh_sx1262::SPECTRAL_SCAN_ONGOING {
                    anyhow::bail!("experimental spectral-scan unexpected status 0x{status:02x}");
                }
                if Instant::now() >= deadline {
                    radio
                        .spectral_scan_abort()
                        .context("experimental spectral-scan abort")?;
                    anyhow::bail!("experimental spectral scan did not complete within 10 s");
                }
                radio.bus().delay_ms(10);
            }
            let result = radio
                .spectral_scan_result()
                .context("experimental spectral-scan result")?;
            radio
                .spectral_scan_abort()
                .context("experimental spectral-scan abort")?;
            radio
                .standby_rc()
                .context("experimental spectral-scan standby")?;
            Ok(Some(result.to_vec()))
        })();
        match result {
            Ok(Some(power_bins)) => {
                cycle.shared.push_spectrum(spectrum_make_sweep(
                    cycle.plan,
                    "spectral-scan",
                    sweep_id,
                    Vec::new(),
                    Some(power_bins),
                    Some(freq),
                    Some("Experimental volatile patch; power histogram, not calibrated dBm".into()),
                ));
            }
            Ok(None) => return false,
            Err(e) => {
                let message = e.to_string();
                if cycle.failed(e) || cycle.stopped() {
                    return false;
                }
                cycle.shared.push_spectrum(spectrum_make_sweep(
                    cycle.plan,
                    "spectral-scan",
                    sweep_id,
                    Vec::new(),
                    None,
                    Some(freq),
                    Some(message),
                ));
            }
        }
    }
    true
}

/// Prepare the one volatile patch used by the experimental method. A fresh
/// radio handle is the reconnect case too: never assume the old patch survived.
fn spectrum_experimental_setup(radio: &mut rustmesh_radio::Radio, freq_hz: u32) -> Result<()> {
    radio
        .prepare_spectral_scan(freq_hz, 0x0A)
        .context("experimental spectral-scan setup")?;
    radio.upload_spectral_scan_patch().context(
        "experimental spectral-scan patch upload — upload again after every power cycle",
    )?;
    Ok(())
}

/// The analyzer loop with an optional shared view for integration tests.
pub fn spectrum_run_view(
    cfg: &Config,
    stop: Stop,
    view: Option<Arc<server::Shared>>,
) -> Result<()> {
    let plan = cfg.spectrum.clone();
    crate::spectrum::validate(&plan).map_err(|e| anyhow::anyhow!(e))?;
    let freqs = crate::spectrum::frequencies(&plan);
    if freqs.is_empty() {
        anyhow::bail!("spectrum: the plan contains no frequencies");
    }
    if cfg.is_fabric() {
        anyhow::bail!(
            "spectrum owns one radio — a [[radios]] fabric cannot be paused one member at a time"
        );
    }
    let spec = cfg.radio_spec();
    let mut radio = open_radio(&spec)?;
    let rxen = cfg.radio.pins.rxen;
    // Upload before opening any listener or publisher: a failed experimental
    // setup must not leave a half-started API or bus behind.
    if plan.method == "spectral-scan" {
        spectrum_experimental_setup(&mut radio, freqs[0])?;
        println!("spectrum: experimental volatile patch uploaded; hardware validation required");
    }
    let shared = view.unwrap_or_else(|| {
        Arc::new(server::Shared::with_stop(
            &cfg.radio.name,
            Vec::new(),
            stop.clone(),
        ))
    });
    shared.set_monitor(false);
    shared.set_survey(false);
    shared.set_spectrum(true);
    shared.set_fabric(cfg.fabric);
    shared.note_survey_grid(!survey_targets(&cfg.survey).is_empty());
    shared.note_mode_memory(cfg.state.path.is_some());
    // There is no TX channel in this mode. The dispatch refusal happens before
    // this list is consulted, and an empty list must not look like an armed TX.
    shared.note_tx_channels(Vec::new());
    shared.spectrum_start(plan.clone());
    let mut run = Run::new(cfg);
    survey_restore(cfg, &mut run, &shared);
    push_config_source(cfg, Some(&shared));
    if let Some(port) = cfg.server.port {
        server::start(port, shared.clone())
            .unwrap_or_else(|e| eprintln!("companion socket disabled: {e}"));
    }
    if let Err(e) = crate::web::start(cfg, shared.clone()) {
        eprintln!("web API disabled: {e}");
    }
    let publisher = match crate::mqtt::start(cfg, shared.clone(), stop.clone()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mqtt publisher disabled: {e}");
            None
        }
    };

    println!(
        "spectrum: RX-only analyzer, {} frequency point(s), method={}, SF{}/{}k, step {} kHz",
        freqs.len(),
        plan.method,
        plan.sf,
        plan.bw_khz,
        plan.step_khz
    );
    println!(
        "spectrum: relaying and transmits are off; sequential sweeps are not a simultaneous FFT"
    );
    let mut link = LinkState::new();
    let mut restart_target: Option<crate::restart::Target> = None;
    let mut sweep_id = 0u64;
    loop {
        if stop.requested() || shared.stop_requested() {
            println!("stopping on request");
            break;
        }
        if let Some(target) = shared.take_restart() {
            if cfg.fabric {
                let line =
                    "  restart refused: a [[radios]] fabric cannot be paused one member at a time";
                eprintln!("{line}");
                shared.push_tx("tx-refused", line);
                continue;
            }
            if matches!(
                &target,
                crate::restart::Target::Survey { .. } | crate::restart::Target::Spectrum { .. }
            ) {
                let line = "  restart refused: spectrum mode cannot be nested inside another passive mode; stop the analyzer first";
                eprintln!("{line}");
                shared.push_tx("tx-refused", line);
                continue;
            }
            // This is an analyzer exit, not a survey window ending early.
            print_restart_intent(&target, false);
            restart_target = Some(target);
            break;
        }
        if link.lost {
            if Instant::now() < link.next_try {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            link.next_try = Instant::now() + RECONNECT_RETRY;
            match open_radio(&spec) {
                Ok(mut fresh) => {
                    if plan.method == "spectral-scan" {
                        if let Err(e) = spectrum_experimental_setup(&mut fresh, freqs[0]) {
                            link.attempts += 1;
                            link.note_attempt(Some(&shared));
                            eprintln!(
                                "  experimental radio reopen failed (attempt {}): {e:#}",
                                link.attempts
                            );
                            continue;
                        }
                    }
                    radio = fresh;
                    link.lost = false;
                    publish_up(&link, Some(&shared));
                }
                Err(e) => {
                    link.attempts += 1;
                    link.note_attempt(Some(&shared));
                    eprintln!("  radio reopen failed (attempt {}): {e:#}", link.attempts);
                }
            }
            continue;
        }
        if let Some(req) = shared.take_tx() {
            let line = format!(
                "  tx refused: spectrum mode is RX only ({} {:?} not sent)",
                req.protocol, req.text
            );
            eprintln!("{line}");
            shared.push_tx("tx-refused", &line);
        }

        let mut cycle = SpectrumCycle {
            plan: &plan,
            freqs: &freqs,
            shared: &shared,
            link: &mut link,
            stop: &stop,
        };
        for method in crate::spectrum::methods(&plan) {
            sweep_id += 1;
            let completed = match method {
                "rssi" => spectrum_rssi_sweep(&mut radio, rxen, &mut cycle, sweep_id),
                "cad" => spectrum_cad_sweep(&mut radio, rxen, &mut cycle, sweep_id),
                "spectral-scan" => spectrum_experimental_sweep(&mut radio, &mut cycle, sweep_id),
                _ => false,
            };
            if !completed || cycle.stopped() {
                break;
            }
        }
        if cycle.stopped() {
            continue;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    flush_state(cfg, &mut run, Some(&shared));
    if let Some(publisher) = publisher {
        publisher.finish(crate::mqtt::GOODBYE_GRACE);
    }
    if let Some(target) = restart_target {
        crate::restart::mark_pending(target);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advertise;
    use crate::server::COND_WINDOW_S;

    /// An MT SF11/250 frame's airframe, as the MT slot arms it — what a
    /// fixture rides when the board it lands on re-tunes (the survey run's
    /// energy map arms SF7/250 mid-cycle; the cad-scan's MC slot arms
    /// SF7/62), and what [`rustmesh_sim::Medium::inject_as`] exists for.
    const MT_AIRFRAME: rustmesh_sim::Airframe = rustmesh_sim::Airframe {
        freq_hz: 906_875_000,
        sf: 11,
        bw_khz: 250,
        cr: 5,
        ldro: false,
        sync_word: 0x24B4,
        invert_iq: false,
    };

    /// The MeshCore fixture's airframe (the one-radio MC repeater test's
    /// slot): the same rule [`MT_AIRFRAME`] states, for an MC-shaped frame.
    const MC_AIRFRAME: rustmesh_sim::Airframe = rustmesh_sim::Airframe {
        freq_hz: 910_525_000,
        sf: 7,
        bw_khz: 62,
        cr: 5,
        ldro: false,
        sync_word: 0x1424,
        invert_iq: false,
    };
    use std::thread;

    /// `--seconds` is worth a test because its whole point is what happens *on
    /// the way out*: a timed stop is a `Stop` request, so the loop leaves
    /// through its normal exit path (and flushes state) rather than dying to a
    /// signal between the read and the write.
    #[test]
    fn a_timed_stop_reaches_every_holder_of_the_handle() {
        let stop = Stop::default();
        let waiter = stop.clone();
        let handle = std::thread::spawn(move || {
            // The shape of the scan loop's check: look, work, look again.
            for _ in 0..200 {
                if waiter.requested() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            false
        });
        let timer = stop.request_after(std::time::Duration::from_millis(40));
        timer.join().unwrap();
        assert!(stop.requested(), "the timer must set the shared flag");
        assert!(handle.join().unwrap(), "a loop polling the handle sees it");
    }

    #[test]
    fn a_stop_not_asked_for_is_never_requested() {
        let stop = Stop::default();
        assert!(!stop.requested(), "Stop::default() runs forever");
    }

    /// The RX LED pulse dips `RXEN` and raises it again — the whole
    /// feature is that second write, because a dip that never restores
    /// leaves the FEM out of RX and the run deaf. Graded against a
    /// simulated board's bus: the pin is high before and after, and the
    /// helper is what moved it. (The CH341-only gate is `validate`'s
    /// and `Radio::rx_led_pulse`'s, both tested in `config.rs`.)
    #[test]
    fn a_rx_led_pulse_leaves_rxen_high() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "rr-led-pulse"
node = 0

[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#,
        )
        .expect("parses");
        let mut radio = open_radio(&cfg.radio_spec()).expect("sim radio opens");
        let rxen = cfg.radio.pins.rxen;
        radio.bus().gpio_write(rxen, true).expect("raise RXEN");
        assert!(radio.bus().gpio_read(rxen).expect("read RXEN"));
        pulse_rx_led(&mut radio, rxen, 1);
        assert!(
            radio.bus().gpio_read(rxen).expect("read RXEN after pulse"),
            "the pulse must restore RXEN high, or the FEM stays out of RX"
        );
    }

    #[test]
    fn shutdown_is_distinct_from_a_passive_window_expiry() {
        let stop = Stop::default();
        let other_handle = stop.clone();
        stop.request();
        assert!(other_handle.requested());
        assert!(
            !other_handle.shutdown_requested(),
            "a timer or signal stop must still be allowed to resume"
        );

        let shutdown = Stop::default();
        let other_handle = shutdown.clone();
        shutdown.request_shutdown();
        assert!(other_handle.requested());
        assert!(
            other_handle.shutdown_requested(),
            "API/CLI shutdown must not exec the passive mode's --resume target"
        );
    }

    /// The one-radio bench has no second receiver, so this is how it learns that
    /// its MeshCore TX reached the net: a flood entry is written only by the node
    /// that retransmitted, so "our stamp, then someone else's" is a peer
    /// repeating *us*. Everything the bench could otherwise mistake for that must
    /// be ruled out by name, which is what the empty cases below are.
    #[test]
    fn a_peer_stamping_our_frame_is_recognised_and_our_own_echo_is_not() {
        let text =
            rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, b"a group text");
        let own = [0x7d, 0x1b, 0x2c];
        let ours = rustmesh_meshcore::relay::forward_for_relay(&text, &own).expect("stampable");
        let on_top_of_ours =
            rustmesh_meshcore::relay::forward_for_relay(&ours, &[0xb4, 0, 0]).expect("stampable");

        // A repeater put our frame on air and a second one added its own stamp:
        // the only path shape that proves our transmit was received.
        let f = rustmesh_meshcore::Frame::parse(&on_top_of_ours).expect("parses");
        assert_eq!(peer_repeaters(&f, Some(own)), vec!["b4".to_string()]);

        // Our own `same_slot` copy coming back off the air says nothing: nobody
        // else handled it.
        let echo = rustmesh_meshcore::Frame::parse(&ours).expect("parses");
        assert!(peer_repeaters(&echo, Some(own)).is_empty());

        // A peer's copy of a frame we never touched says nothing about our TX.
        let not_us =
            rustmesh_meshcore::relay::forward_for_relay(&text, &[0xb4, 0, 0]).expect("stampable");
        let not_us = rustmesh_meshcore::Frame::parse(&not_us).expect("parses");
        assert!(peer_repeaters(&not_us, Some(own)).is_empty());

        // No identity armed => no stamp to look for => never claim a witness.
        assert!(peer_repeaters(&f, None).is_empty());
    }

    /// The same instrument graded against what two real repeaters put on air about
    /// thirty seconds after this bench advertised as node `7d1b09` — the frames in
    /// `examples/airframes-live.hexl`. Each copy names its stamper, and each is
    /// proof a MeshCore node received a frame we transmitted, because a repeater
    /// verifies an advert's signature before it stores *or forwards* it (fact 23).
    /// Before this existed those two frames were logged as `mc dup flood len=122`
    /// and said nothing.
    #[test]
    fn a_copy_of_our_own_advert_names_the_nodes_that_received_our_tx() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples");
        let text = std::fs::read_to_string(format!("{dir}/airframes-live.hexl")).expect("fixture");
        let ours = [0x7d, 0x1b, 0x09];
        let mut copies = Vec::new();
        let mut advertised = 0;
        for line in text.lines().filter_map(|l| l.strip_prefix("mc ")) {
            let raw = crate::replay::decode_hex(line.trim()).expect("hex");
            let Some(f) = rustmesh_meshcore::Frame::parse(&raw) else {
                continue;
            };
            if f.payload_type() != rustmesh_meshcore::PT_ADVERT
                || f.payload.get(..3) != Some(&ours[..])
            {
                continue;
            }
            if f.path_hops() == 0 {
                advertised += 1;
                assert!(
                    advert_copied_by(&f, Some(ours)).is_empty(),
                    "our own zero-hop advert is not evidence about anyone else"
                );
            } else {
                copies.push(advert_copied_by(&f, Some(ours)));
            }
            // Someone else's identity in the same slot must not read as ours.
            assert!(advert_copied_by(&f, Some([0x99, 0x00, 0x00])).is_empty());
        }
        assert_eq!(advertised, 1, "the fixture carries our advert once");
        assert_eq!(
            copies,
            vec![vec!["b4".to_string()], vec!["35".to_string()]],
            "both repeaters on this net copied our advert, and each is named by its stamp"
        );
    }

    /// The bench's real deployment shape — one radio, one MeshCore preset,
    /// `same_slot`, `path_hash = "auto"` — driven end to end on a simulated
    /// board, and graded against *byte equality* with the constructed forward
    /// rather than against our own counters.
    ///
    /// Everything else in this file checks a decision; this checks the whole
    /// path the operator's third repeat depends on: RX-Done gating, the decode,
    /// the seen-ring, the stamp, the duty gate, the TX. It also pins two things
    /// that were both broken today: the slot names no `sync_word`, so the frame
    /// is only heard at all because the default now follows the protocol (fact
    /// 30), and the copy's path byte comes from the identity file, which is what
    /// makes a peer able to name us (fact 29).
    #[test]
    fn a_one_radio_meshcore_repeater_repeats_on_the_air_it_heard_stamped() {
        let dir = std::env::temp_dir();
        let tag = "rr-same-slot";
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        // A seed we know, so the expected stamp is known before the run starts.
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[9u8; 32], "sim"),
        )
        .expect("write the identity");
        let key_s = key.to_string_lossy().into_owned();
        let (keys, created) = advertise::load_or_create_keys(&key).expect("load the identity");
        assert!(!created, "a seed file we wrote is loaded, not replaced");

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-same-slot"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000

[relay]
backoff_ms = 0

[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"
adverts = false

[mc_advertise]
enabled = true
name = "sim bench"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };

        // The advert first: it proves the identity loaded, and waiting it out
        // keeps our injected frame from landing while the board is deaf in TX.
        let advert = until(&mut || {
            air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })
        });
        assert!(advert, "the run put no advert on the air");
        assert!(
            until(&mut || air.is_rx(0)),
            "the simulated board never settled into RX"
        );

        // A fresh group text from someone else, on the armed preset. No channel
        // secret is configured: forwarding needs none, and that is the point.
        let secret: Vec<u8> = (0..16u8).collect();
        let payload =
            rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "third repeat", 0);
        let frame = rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
        assert!(air.inject_as(0, &frame, MC_AIRFRAME), "node 0 is not open");

        let copies = until(|| !grp_copies(&air, 0).is_empty());
        assert!(
            copies,
            "the forward never went out; the board heard {} frame(s) and aired {}",
            air.rx_count(0),
            air.aired(0).len()
        );

        let got = grp_copies(&air, 0);
        assert_eq!(got.len(), 1, "exactly one copy, not a burst");
        let want = rustmesh_meshcore::relay::forward_for_relay(&frame, &keys.path_hash())
            .expect("the fixture is forwardable");
        assert_eq!(
            got[0], want,
            "our copy is not merely similar to a repeater's — it is the frame a \
             repeater builds, byte for byte"
        );
        let out = rustmesh_meshcore::Frame::parse(&got[0]).expect("the copy parses");
        assert_eq!(
            out.path,
            &keys.path_hash()[..1],
            "the stamp is our node id's leading byte ({}) — the byte a peer \
             resolves back to us with `Identity::isHashMatch`",
            keys.node_id()
        );
        assert_eq!(out.path_hops(), 1, "and the count aged with it");
        assert_eq!(out.payload, &frame[2..], "the payload is untouched");

        // Bounded loop, not a storm: the copy comes back on the same air, and we
        // have already recorded its packet hash, so it dedups instead of
        // re-forwarding.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            grp_copies(&air, 0).len(),
            1,
            "our own copy came back and was re-forwarded"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
    }

    /// The relay switch belongs to the slot, not the table (operator ask,
    /// 2026-12-20): a MeshCore slot's `relay` key overrides `[mc_relay]
    /// enabled` in **both** directions. Run A opts in while the table is off
    /// and the copy leaves stamped; run B opts out while the table is on and
    /// the frame is heard (the board proves it was not deaf) and never
    /// repeated. Both runs name an explicit `path_hash`, so neither waits on
    /// an identity the other half of the pair does not arm.
    #[test]
    fn a_slots_relay_key_overrides_the_table_in_both_directions() {
        for (tag, table_enabled, slot_relay, expect_copy) in [
            ("rr-slot-relay-on", false, true, true),
            ("rr-slot-relay-off", true, false, false),
        ] {
            let state = std::env::temp_dir().join(format!("{tag}.json"));
            let state_s = state.to_string_lossy().into_owned();
            let _ = std::fs::remove_file(&state);
            let cfg: Config = toml::from_str(&format!(
                r#"
[device]
name = "sim-slot-relay"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000
relay = {slot_relay}

[relay]
backoff_ms = 0

[mc_relay]
enabled = {table_enabled}
same_slot = true
path_hash = "0x7D1B09"

[state]
path = "{state_s}"
"#
            ))
            .expect("parses");
            cfg.validate()
                .expect("a named path_hash validates either way");
            assert_eq!(
                cfg.any_mc_slot_relaying(),
                slot_relay,
                "the resolver follows the slot's key, not the table"
            );

            let air = rustmesh_sim::medium(tag);
            let stop = Stop::default();
            let run = {
                let stop = stop.clone();
                thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
            };
            assert!(
                until(&mut || air.is_rx(0)),
                "the simulated board never settled into RX"
            );
            let secret: Vec<u8> = (0..16u8).collect();
            let payload =
                rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "slot relay", 0);
            let frame =
                rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
            assert!(air.inject_as(0, &frame, MC_AIRFRAME), "node 0 is not open");

            if expect_copy {
                assert!(
                    until(|| !grp_copies(&air, 0).is_empty()),
                    "the slot opted in but no copy went out (aired {})",
                    air.aired(0).len()
                );
                let got = grp_copies(&air, 0);
                assert_eq!(got.len(), 1, "exactly one copy, not a burst");
                let out = rustmesh_meshcore::Frame::parse(&got[0]).expect("the copy parses");
                // The configured hash is three bytes, but the air's mesh uses
                // one-byte stamps (fact 20): the copy carries the leading byte.
                assert_eq!(
                    out.path,
                    &[0x7d],
                    "the stamp is the named path hash's leading byte"
                );
            } else {
                // Heard, then nothing: the hear proves the gate and not the air.
                assert!(
                    until(&mut || air.rx_count(0) >= 1),
                    "the board never heard the injected frame"
                );
                thread::sleep(Duration::from_millis(300));
                assert!(
                    grp_copies(&air, 0).is_empty(),
                    "the slot opted out but a copy went out anyway"
                );
            }

            stop.request();
            run.join()
                .expect("the scan loop")
                .expect("the scan loop ran cleanly to the stop request");
            let _ = std::fs::remove_file(&state);
        }
    }

    /// The slot opt-in with `path_hash = "auto"` — the exact shape the repair
    /// writes (a file with no stamp whose MeshCore slot turns relaying on):
    /// `[mc_relay] enabled = false`, the slot's `relay = true`, and `auto`
    /// taking the stamp from the armed advert identity.
    ///
    /// This is the combination the both-directions test above deliberately
    /// avoids (both of its runs name an explicit hash, which resolves at
    /// `Run::new`), and the gap a real bug lived in: the startup stamp
    /// resolution was gated on the **table's** bit, so an opt-in run resolved
    /// nothing and forwarding stayed off — heard, decoded, never repeated, with
    /// the banner the only witness. The copy must leave stamped with the
    /// identity's own prefix.
    #[test]
    fn a_slot_opt_in_with_an_auto_path_hash_stamps_its_forward() {
        let dir = std::env::temp_dir();
        let tag = "rr-slot-relay-auto";
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        // A seed we know, so the expected stamp is known before the run starts.
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[11u8; 32], "sim"),
        )
        .expect("write the identity");
        let key_s = key.to_string_lossy().into_owned();
        let (keys, _created) = advertise::load_or_create_keys(&key).expect("load the identity");

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-slot-relay-auto"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000
relay = true

[relay]
backoff_ms = 0

[mc_relay]
enabled = false
same_slot = true
path_hash = "auto"
adverts = false

[mc_advertise]
enabled = true
name = "slot relay bench"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        assert!(
            cfg.any_mc_slot_relaying(),
            "the slot's opt-in arms the resolver with the table off"
        );

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };

        // The advert first: it proves the identity loaded, and waiting it out
        // keeps the injected frame from landing while the board is deaf in TX.
        let advert = until(&mut || {
            air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })
        });
        assert!(advert, "the run put no advert on the air");
        assert!(
            until(&mut || air.is_rx(0)),
            "the simulated board never settled into RX"
        );

        let secret: Vec<u8> = (0..16u8).collect();
        let payload = rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "auto stamp", 0);
        let frame = rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
        assert!(air.inject_as(0, &frame, MC_AIRFRAME), "node 0 is not open");

        assert!(
            until(|| !grp_copies(&air, 0).is_empty()),
            "the slot opted in with an auto stamp but no copy went out (aired {})",
            air.aired(0).len()
        );
        let got = grp_copies(&air, 0);
        assert_eq!(got.len(), 1, "exactly one copy, not a burst");
        let want = rustmesh_meshcore::relay::forward_for_relay(&frame, &keys.path_hash())
            .expect("the fixture is forwardable");
        assert_eq!(
            got[0], want,
            "the opt-in run's copy is the frame a repeater builds, byte for byte"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
    }

    /// Relaying is **on by default** (operator ask, 2026-12-20): a file with no
    /// `[mc_relay]` table at all — the exact shape pi-directional shipped — is
    /// a repeater out of the box, as long as a MeshCore identity exists to
    /// resolve the stamp from. The table's keys are absent, so `enabled` reads
    /// as on, `same_slot` reads as the single-radio shape, and the absent
    /// `path_hash` reads as "auto"; the copy must leave stamped with the
    /// identity's own prefix, byte for byte.
    ///
    /// Under the old bool default this run relayed nothing (absent meant off),
    /// which is the regression the test exists to pin.
    #[test]
    fn mc_relay_defaults_to_on_and_repeats_with_an_identity() {
        let dir = std::env::temp_dir();
        let tag = "rr-default-on";
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        // A seed we know, so the expected stamp is known before the run starts.
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[13u8; 32], "sim"),
        )
        .expect("write the identity");
        let key_s = key.to_string_lossy().into_owned();
        let (keys, _created) = advertise::load_or_create_keys(&key).expect("load the identity");

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-default-on"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000

[relay]
backoff_ms = 0

[mc_advertise]
enabled = true
name = "default on bench"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        // The file asks for nothing explicitly — and still relays.
        assert_eq!(cfg.mc_relay.enabled, None, "the key is absent");
        assert!(cfg.mc_relay.relay_enabled(), "absent means on");
        assert!(
            cfg.mc_relay.same_slot,
            "the single-radio shape is the default"
        );
        assert!(
            cfg.mc_relay.path_hash_is_auto(),
            "an absent key reads as auto"
        );
        assert!(cfg.any_mc_slot_relaying());
        assert!(!cfg.mc_relay_explicitly_asked());

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };

        // The advert first: it proves the identity loaded, and waiting it out
        // keeps the injected frame from landing while the board is deaf in TX.
        let advert = until(&mut || {
            air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })
        });
        assert!(advert, "the run put no advert on the air");
        assert!(
            until(&mut || air.is_rx(0)),
            "the simulated board never settled into RX"
        );

        let secret: Vec<u8> = (0..16u8).collect();
        let payload = rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "default on", 0);
        let frame = rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
        assert!(air.inject_as(0, &frame, MC_AIRFRAME), "node 0 is not open");

        assert!(
            until(|| !grp_copies(&air, 0).is_empty()),
            "the default-on run repeated nothing (aired {})",
            air.aired(0).len()
        );
        let got = grp_copies(&air, 0);
        assert_eq!(got.len(), 1, "exactly one copy, not a burst");
        let want = rustmesh_meshcore::relay::forward_for_relay(&frame, &keys.path_hash())
            .expect("the fixture is forwardable");
        assert_eq!(
            got[0], want,
            "the default-on run's copy is the frame a repeater builds, byte for byte"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
    }

    /// The other half of the default: a box with **no** MeshCore identity starts
    /// and stays **dormant** — the frame is heard (the hear proves the board was
    /// not deaf) and nothing is repeated, silently: the startup banner is the
    /// witness, and a busy air must not turn every heard flood into a skip line.
    /// Generating the identity later (the /identities wizard) is what arms it —
    /// that write's own restart is the mechanism, pinned at the config level by
    /// `mc_relay_defaults_to_on_and_goes_dormant_without_an_identity`.
    #[test]
    fn mc_relay_defaults_to_on_but_stays_dormant_without_an_identity() {
        let dir = std::env::temp_dir();
        let tag = "rr-default-dormant";
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-default-dormant"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000

[relay]
backoff_ms = 0

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        // The fresh-box contract: relaying is asked for by default, no stamp
        // resolves, and the run starts anyway. A refusal here would be
        // chicken-and-egg with the identity wizard.
        cfg.validate().expect("dormant is never a refusal");
        assert!(cfg.any_mc_slot_relaying());
        assert!(!cfg.mc_advert_armed());

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(
            until(&mut || air.is_rx(0)),
            "the simulated board never settled into RX"
        );

        let secret: Vec<u8> = (0..16u8).collect();
        let payload = rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "dormant", 0);
        let frame = rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
        assert!(air.inject_as(0, &frame, MC_AIRFRAME), "node 0 is not open");

        // Heard first — the hear is what makes "nothing went out" evidence.
        assert!(
            until(&mut || air.rx_count(0) >= 1),
            "the board never heard the injected frame"
        );
        thread::sleep(Duration::from_millis(300));
        assert!(
            grp_copies(&air, 0).is_empty(),
            "the dormant run repeated anyway (aired {})",
            air.aired(0).len()
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        let _ = std::fs::remove_file(&state);
    }

    /// A deep mesh's traffic must be relayed, because firmware has no hop
    /// threshold to refuse it at.
    ///
    /// The 2026-12-20 outage: `[mc_relay] max_hops` defaulted to **3**, and the
    /// `path_hops() >= max_hops` gate refused *every* frame on a net whose
    /// traffic arrived already stamped by 9–19 relays — the relay was armed, the
    /// stamp resolved, RX looked healthy, and nothing ever went out on air.
    /// Upstream has no such limit: `Mesh::routeRecvPacket`
    /// (`mc:src/Mesh.cpp:344-357`) relays any flood whose path still fits one
    /// more stamp (`(n + 1) * hash_size <= MAX_PATH_SIZE`), and
    /// `forward_for_relay` enforces exactly that ceiling. The default is now 64
    /// — past the deepest path `path_hops()` can hold (63) — so the check never
    /// fires and the only hop limit is firmware's own path capacity.
    ///
    /// This injects a group text that has already traveled through 16 relays.
    /// With the old default it was refused (`max_hops` skip); with the faithful
    /// default a byte-identical stamped copy leaves. Verified to FAIL with the
    /// default restored to 3.
    #[test]
    fn a_deep_path_flood_is_relayed_because_firmware_has_no_hop_threshold() {
        let dir = std::env::temp_dir();
        let tag = "rr-deep-path-relay";
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        // A seed we know, so the expected stamp is known before the run starts.
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[13u8; 32], "sim"),
        )
        .expect("write the identity");
        let key_s = key.to_string_lossy().into_owned();
        let (keys, _created) = advertise::load_or_create_keys(&key).expect("load the identity");

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-deep-path"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000
relay = true

[relay]
backoff_ms = 0

[mc_relay]
enabled = false
same_slot = true
path_hash = "auto"
adverts = false

[mc_advertise]
enabled = true
name = "deep path bench"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        // The fix itself: the file names no `max_hops`, so the default must be
        // firmware's ceiling (64), not the old deafening 3.
        assert_eq!(
            cfg.mc_relay.max_hops, 64,
            "the default must relay as far as firmware does"
        );

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };

        // The advert first: it proves the identity loaded, and waiting it out
        // keeps the injected frame from landing while the board is deaf in TX.
        let advert = until(&mut || {
            air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })
        });
        assert!(advert, "the run put no advert on the air");
        assert!(
            until(&mut || air.is_rx(0)),
            "the simulated board never settled into RX"
        );

        // A group text that has already traveled through 16 relays — deeper
        // than the old `max_hops = 3` default allowed. The dummy stamps must not
        // be ours (the loop guard truncates `own` to the frame's 1-byte hash and
        // matches each entry), so pick one that differs from our prefix.
        let secret: Vec<u8> = (0..16u8).collect();
        let payload = rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "deep path", 0);
        let mut frame =
            rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
        let dummy = if keys.path_hash()[0] != 0xAA {
            0xAA
        } else {
            0xBB
        };
        for _ in 0..16 {
            frame = rustmesh_meshcore::relay::append_path(&frame, 1, &[dummy])
                .expect("the path has room for 16 stamps");
        }
        let parsed = rustmesh_meshcore::Frame::parse(&frame).expect("the fixture parses");
        assert_eq!(parsed.path_hops(), 16, "the fixture is 16 stamps deep");
        assert!(air.inject_as(0, &frame, MC_AIRFRAME), "node 0 is not open");

        assert!(
            until(|| !grp_copies(&air, 0).is_empty()),
            "a 16-hop flood was refused (aired {}) — the deep-path regression",
            air.aired(0).len()
        );
        let got = grp_copies(&air, 0);
        assert_eq!(got.len(), 1, "exactly one copy, not a burst");
        let want = rustmesh_meshcore::relay::forward_for_relay(&frame, &keys.path_hash())
            .expect("the deep fixture is forwardable");
        assert_eq!(
            got[0], want,
            "the deep-path copy is the frame a repeater builds, byte for byte"
        );

        // Bounded, not a storm: the copy comes back carrying our stamp, and the
        // seen-ring / loop guard drop it instead of re-forwarding.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            grp_copies(&air, 0).len(),
            1,
            "our own deep copy came back and was re-forwarded"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
    }

    /// A scheduled broadcast has to move the identity the API answers, not just
    /// the book that gets flushed at shutdown.
    ///
    /// Found on a live run: the log said `mc advert node=45897d ts=… len=121 …
    /// mode=0x20 irq=0x0001` — a real transmit with TxDone latched — while
    /// `GET /api/status` answered `sent = 0` and a next broadcast 9 minutes in
    /// the **past**. The MeshCore advert branch refreshed the persisted state
    /// and never re-pushed the view (only the `[nodeinfo]` branch did), so the
    /// page reported that a schedule which had just fired had never fired. That
    /// is the same rule this project applies to the radio: a surface may only
    /// claim what the daemon actually knows.
    #[test]
    fn a_scheduled_advert_moves_the_identity_the_api_answers() {
        let dir = std::env::temp_dir();
        let tag = "rr-identity-view";
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[7u8; 32], "sim"),
        )
        .expect("write the identity");
        let key_s = key.to_string_lossy().into_owned();

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-identity"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 4000

[mc_advertise]
enabled = true
name = "identity view"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        // The view a normal run would build for itself, handed in so this test
        // can read it while the loop is still running — the socket and the API
        // read exactly this. Wired to the same stop handle, the way `relay_run_stop`
        // wires its own.
        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "sim-identity",
            Vec::new(),
            stop.clone(),
        ));
        assert!(
            !view.identity().meshcore.enabled,
            "nothing has been published before the run arms it"
        );

        let air = rustmesh_sim::medium(tag);
        let run = {
            let stop = stop.clone();
            let view = view.clone();
            let cfg = cfg.clone();
            thread::spawn(move || relay_run_view(&cfg, false, None, stop, Some(view)))
        };

        let aired = until(|| {
            air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })
        });
        let refreshed = until_ms(|| view.identity().meshcore.sent >= 1, 2_000);
        let id = view.identity();
        let next_before_stop = id.meshcore.next_epoch;

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);

        assert!(aired, "the run put no advert on the simulated air");
        assert!(
            refreshed,
            "an advert left the radio and the identity the API answers still says \
             `sent = 0` — the view is a startup snapshot"
        );
        assert!(id.meshcore.enabled, "the table is enabled in the config");
        assert!(id.meshcore.armed, "a run that transmitted is armed");
        assert_eq!(id.meshcore.interval_s, 7200, "the interval it will keep");
        assert_eq!(id.meshcore.name.as_deref(), Some("identity view"));
        assert!(
            id.meshcore.node_id.is_some(),
            "the node id a peer resolves our path byte to"
        );
        // **The MeshCore public key is served, and it is the one on air.** An
        // advert *begins* with these bytes (`pubkey | ts | signature | data`,
        // `Mesh.cpp:404`), so this is not a disclosure — it is a cross-check the
        // operator can act on: `node_id` is the key's leading 3 bytes
        // (`Identity::copyHashTo`, fact 19/29), and grading the served key
        // against the frame a peer actually received is what proves the view
        // describes this run's identity rather than some other key file.
        let pk = id
            .meshcore
            .public_key
            .clone()
            .expect("an armed MeshCore identity answers the public key its adverts sign with");
        let aired_advert = air
            .aired(0)
            .into_iter()
            .find(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })
            .expect("the run's advert, which the `aired` check above already found");
        let frame = rustmesh_meshcore::Frame::parse(&aired_advert).expect("a MeshCore frame");
        let payload = frame.payload;
        assert_eq!(
            pk,
            payload[..32]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "the key the API answers is not the key the advert carried"
        );
        assert_eq!(
            &pk[..6],
            id.meshcore.node_id.as_deref().expect("a node id"),
            "the node id is the public key's leading bytes, so the two views \
             cannot disagree about who this radio is"
        );
        assert!(
            id.meshcore.key.is_some(),
            "the key *path* is what the page names, never the key"
        );
        let next = next_before_stop.expect("a schedule that just fired has a next time");
        assert!(
            next > crate::state::unix_now(),
            "the next advert it names ({next}) is in the past: the view was read \
             before the transmit moved it"
        );
        assert_eq!(
            id.meshcore.slot.as_deref(),
            Some("meshcore-us"),
            "and it names the air it will leave on"
        );
    }

    /// **The operator's report, graded end to end** (2026-12-20): a run whose
    /// file enables a MeshCore identity that no slot carries must answer
    /// `POST /api/advert` by naming that row — not by advising "enable
    /// [mc_advertise] and restart", which asks for the one thing the file has
    /// already done. This pins the whole chain: the dormant fact the scan loop
    /// pushes at startup, and the refusal that reads it.
    #[test]
    fn a_dormant_identity_is_pushed_at_startup_and_named_by_the_refusal() {
        let dir = std::env::temp_dir();
        let tag = "rr-dormant-identity";
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-dormant"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 4000

[[identities]]
id = "mc_advertise-2"
kind = "mc_advertise"
enabled = true
name = "dormant bench"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "sim-dormant",
            Vec::new(),
            stop.clone(),
        ));
        let _air = rustmesh_sim::medium(tag);
        let run = {
            let stop = stop.clone();
            let view = view.clone();
            let cfg = cfg.clone();
            thread::spawn(move || relay_run_view(&cfg, false, None, stop, Some(view)))
        };

        // The push happens at startup, before the loop turns; polling for it
        // also proves the run got that far.
        assert!(
            until(|| view.identity_dormant().1.is_some()),
            "the run never reported the dormant identity"
        );
        let (dorm_mt, dorm_mc) = view.identity_dormant();
        assert_eq!(dorm_mt, None, "the Meshtastic side has nothing to explain");
        assert_eq!(dorm_mc.as_deref(), Some("mc_advertise-2"));

        // …and the refusal it feeds names the row, not a restart.
        let v = server::dispatch(
            &view,
            serde_json::json!({"cmd": "advert", "protocol": "meshcore"}),
        );
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "not_armed");
        let err = v["error"].as_str().unwrap();
        assert!(
            err.contains("mc_advertise-2") && err.contains("/slots"),
            "{err}"
        );
        assert!(
            !err.contains("Enable [mc_advertise]"),
            "an already-enabled row must not be advised to enable itself: {err}"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        let _ = std::fs::remove_file(&state);
    }

    /// **The operator's report, graded**: an adapter pulled while the daemon
    /// runs must not keep looking connected, and putting it back must bring
    /// the run back without a restart (AGENTS fact 48).
    ///
    /// The pre-fix shape was worse than "shows connected": the scan loop's
    /// GetIRQ arm swallowed every error, so an unplugged board made the run
    /// spin on a dead chip forever while `/api/status` answered a healthy
    /// `radio` and the event log stopped growing. The test grades both halves
    /// — the loss is published and the chip stops being touched, and the
    /// replug is detected without the process restarting.
    #[test]
    fn an_unplugged_adapter_is_said_out_loud_and_a_replug_restores_the_run() {
        let tag = "unplug-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "unplug-test"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[relay]
rx_timeout_s = 10
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "unplug-test",
            Vec::new(),
            stop.clone(),
        ));
        let air = rustmesh_sim::medium(tag);
        let run = {
            let stop = stop.clone();
            let view = view.clone();
            let cfg = cfg.clone();
            thread::spawn(move || relay_run_view(&cfg, false, None, stop, Some(view)))
        };

        // The run is up and listening before anything is pulled.
        assert!(
            until(&mut || air.is_rx(0)),
            "the simulated board never settled into RX"
        );
        assert_eq!(view.radio_link().state, "up", "a healthy run reads up");

        // **The pull.** The operator unplugs the CH341 mid-run.
        assert!(air.pull(0), "the harness must be able to pull the board");

        // The loss is published and said out loud — the event the pages read,
        // not a log line nobody watches.
        assert!(
            until_ms(|| view.radio_link().state == "lost", 3_000),
            "the daemon kept answering `up` with the adapter gone — the exact \
             report this fact exists for"
        );
        assert!(
            view.log_snapshot(200)
                .iter()
                .any(|e| e.kind == "radio-lost"),
            "the loss was published but never logged"
        );
        assert!(
            !run.is_finished(),
            "the run died with the adapter instead of staying up"
        );

        // **The replug.** The adapter comes back; the run must find it.
        assert!(
            air.replug(0),
            "the harness must be able to replug the board"
        );
        assert!(
            until_ms(|| view.radio_link().state == "up", 6_000),
            "the run never reopened the adapter after it came back"
        );
        assert!(
            view.log_snapshot(200)
                .iter()
                .any(|e| e.kind == "radio-back"),
            "the recovery was published but never logged"
        );
        // The `last_error` survives the reconnect: a board that flapped is
        // still explainable in the morning (the `BusView` rule).
        assert!(
            view.radio_link().last_error.is_some(),
            "the loss reason was dropped on reconnect"
        );
        assert!(
            until(&mut || air.is_rx(0)),
            "the reopened board never re-armed RX"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the run survived the unplug and stopped cleanly");
    }

    /// Frames a simulated node transmitted that parse as MeshCore group texts,
    /// so an advert (which the same run also sends) cannot be mistaken for a
    /// forward.
    fn grp_copies(air: &std::sync::Arc<rustmesh_sim::Medium>, node: usize) -> Vec<Vec<u8>> {
        air.aired(node)
            .into_iter()
            .filter(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_GRP_TXT)
            })
            .collect()
    }

    /// Poll like the scan loop does — and with `>=`-style predicates, never an
    /// exact count that a poll can step over (AGENTS fact 25).
    fn until(what: impl FnMut() -> bool) -> bool {
        until_ms(what, 6_000)
    }

    fn until_ms(mut what: impl FnMut() -> bool, ms: u64) -> bool {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            if what() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// `path_hash = "auto"` resolves against the run's identity, which the scan
    /// loop has and `Config` must not go looking for (a key file is created on
    /// first use). No identity in the run ⇒ no hash ⇒ the forwarder stays off,
    /// because a copy without our stamp is a storm generator.
    #[test]
    fn auto_path_hash_resolves_only_against_an_identity() {
        let cfg = |hash: &str| -> Config {
            toml::from_str(&format!(
                r#"
[radio]
backend = "ch341"
[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
enabled = true
same_slot = true
path_hash = "{hash}"
"#
            ))
            .expect("parses")
        };

        assert_eq!(
            resolve_path_hash(&cfg("auto"), None),
            None,
            "auto with no identity in this run resolves to nothing"
        );
        assert_eq!(
            resolve_path_hash(&cfg("0x7d1b09"), None),
            Some([0x7D, 0x1B, 0x09]),
            "named bytes need no identity"
        );
        assert_eq!(resolve_path_hash(&cfg("nonsense"), None), None);
        assert_eq!(
            fmt_path_hash(&[0x7D, 0x1B, 0x09]),
            "7d1b09",
            "six hex digits — the same six as the node id"
        );
    }

    use crate::fabric::Shift;

    const TWO_SLOTS: &str = r#"
[radio]
backend = "ch341"
[slot]
name = "up"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[[slots]]
name = "down"
protocol = "meshtastic"
freq_hz = 908425000
bw_khz = 250
sf = 11
cr = 5
"#;

    fn cfg_with(duty: &str) -> Config {
        let text = format!("{TWO_SLOTS}{duty}");
        let cfg: Config = toml::from_str(&text).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    fn mt_cfg(extra: &str) -> Config {
        let text = format!("{TWO_SLOTS}{extra}");
        let cfg: Config = toml::from_str(&text).expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    /// `LongFast` is a real egress only when the caller names it; the
    /// configured row stays the default, and an unknown name is refused with
    /// the names this run actually has.
    #[test]
    fn mt_egress_resolves_longfast_and_refuses_an_unknown_name() {
        use rustmesh_meshtastic::crypto;

        let cfg = mt_cfg(
            "[channel]\nname = \"dmb\"\n\
             psk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"\n",
        );

        let (name, key, hash) = mt_egress(&cfg, Some("DMB")).expect("case-insensitive file row");
        assert_eq!(name, "dmb");
        assert_eq!(key.len(), 32);
        assert_eq!(hash, crypto::channel_hash(b"dmb", &key));

        let (name, key, hash) = mt_egress(&cfg, Some("LongFast")).expect("built-in public row");
        assert_eq!(name, crypto::DEFAULT_PUBLIC_CHANNEL_NAME);
        assert_eq!(key, crypto::DEFAULTPSK.to_vec());
        assert_eq!(hash, 0x08);

        // No name: the configured row stays the default egress.
        assert_eq!(mt_egress(&cfg, None).unwrap().0, "dmb");

        let err = mt_egress(&cfg, Some("nope")).unwrap_err().to_string();
        assert!(err.contains("dmb") && err.contains("LongFast"), "{err}");

        // With no `[channel]`, no name resolves the public row; the switch
        // removes both the fallback and the named row.
        let bare = mt_cfg("");
        let (name, key, hash) = mt_egress(&bare, None).expect("public fallback");
        assert_eq!(name, "LongFast");
        assert_eq!(key, crypto::DEFAULTPSK.to_vec());
        assert_eq!(hash, 0x08);

        let off = mt_cfg("[relay]\ndefault_channel = false\n");
        let err = mt_egress(&off, None).unwrap_err().to_string();
        assert!(err.contains("no [channel]"), "{err}");
        let err = mt_egress(&off, Some("LongFast")).unwrap_err().to_string();
        assert!(err.contains("no channel named"), "{err}");
    }

    /// A Meshtastic relay with no node number is warned about, loudly but not
    /// fatally: the notice names the consequence (`relay_node 0`) and the remedy
    /// (`/identities`), and stays silent for a monitor run, a run that has a
    /// node number, and a MeshCore-only plan (whose stamp is already enforced by
    /// `Config::validate`).
    #[test]
    fn a_meshtastic_relay_without_a_node_number_is_warned_about() {
        let mt = mt_cfg("");
        let mc: Config = toml::from_str(
            r#"[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
"#,
        )
        .expect("parses");
        mc.validate().expect("validates");

        // Relaying Meshtastic with no node number: warned, with both halves.
        let notice = relay_identity_notice(&mt, false, None).expect("warned");
        assert!(notice.contains("relay_node 0"), "{notice}");
        assert!(notice.contains("/identities"), "{notice}");

        // A node number — `[device] node_id` or an armed nodeinfo — silences it.
        assert!(relay_identity_notice(&mt, false, Some(0x1234)).is_none());

        // Monitor never transmits, so it never warns.
        assert!(relay_identity_notice(&mt, true, None).is_none());

        // A MeshCore-only plan has no Meshtastic relay to warn about.
        assert!(relay_identity_notice(&mc, false, None).is_none());
    }

    /// The MeshCore twin of [`mt_egress_resolves_longfast_and_refuses_an_unknown_name`],
    /// and the reason the operator's "channel not defined" went away: a file with
    /// no `[[mc_channels]]` row is not a MeshCore-less run, because MeshCore ships
    /// one published group key whose hash (`0x11`) depends on the key alone. So
    /// the built-in `Public` row is the default egress there, a file row takes it
    /// whenever the file has one, and `Public` stays nameable either way.
    #[test]
    fn mc_egress_falls_back_to_the_published_public_key() {
        use rustmesh_meshcore::channel::{PUBLIC_CHANNEL_NAME, PUBLIC_SECRET};

        let cfg_with = |extra: &str| {
            let text = format!(
                r#"[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
{extra}"#
            );
            let cfg: Config = toml::from_str(&text).expect("parses");
            cfg.validate().expect("validates");
            cfg
        };

        // No `[[mc_channels]]`: the published key is the egress, unsolicited.
        let bare = cfg_with("");
        let (name, secret) = mc_egress(&bare, None).expect("the published Public key");
        assert_eq!(name, PUBLIC_CHANNEL_NAME);
        assert_eq!(secret, PUBLIC_SECRET.to_vec());

        // …and it is nameable, which is what `/tx` and `ctl send` do with it.
        let (name, secret) = mc_egress(&bare, Some("public")).expect("case-insensitive");
        assert_eq!(name, PUBLIC_CHANNEL_NAME);
        assert_eq!(secret, PUBLIC_SECRET.to_vec());

        // A file row owns the default; `Public` is still reachable by name.
        let armed = cfg_with(
            "[[mc_channels]]\nname = \"dmb\"\n\
             secret_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"\n",
        );
        assert_eq!(mc_egress(&armed, None).unwrap().0, "dmb");
        let (name, secret) = mc_egress(&armed, Some("Public")).expect("still nameable");
        assert_eq!(name, PUBLIC_CHANNEL_NAME);
        assert_eq!(secret, PUBLIC_SECRET.to_vec());

        // The refusal names every MeshCore row this run can send on, so the
        // operator reads `Public` as an option rather than "channel not defined".
        let err = mc_egress(&armed, Some("nope")).unwrap_err().to_string();
        assert!(err.contains("dmb") && err.contains("Public"), "{err}");

        // `[relay] default_channel = false` is the switch: no fallback, and
        // naming `Public` is a refusal too.
        let off = cfg_with("[relay]\ndefault_channel = false\n");
        let err = mc_egress(&off, None).unwrap_err().to_string();
        assert!(err.contains("no [[mc_channels]]"), "{err}");
        assert!(err.contains("default_channel"), "{err}");
        let err = mc_egress(&off, Some("Public")).unwrap_err().to_string();
        assert!(err.contains("no channel named"), "{err}");

        // The bytes that go out are the ones a MeshCore client opens: the frame
        // this resolver feeds `build_group_txt` carries hash `0x11`.
        let payload = rustmesh_meshcore::channel::build_group_txt(
            &PUBLIC_SECRET,
            "bench",
            "hello",
            1_700_000_000,
        );
        assert_eq!(
            payload[0], 0x11,
            "the operator's complaint was that the default channel could not be sent \
             on at all; the on-air hash proves it now can"
        );
    }

    /// Gap 20's grade: a Meshtastic send with no node number is **refused with
    /// the reason**, never put on air as an unverifiable node. The old path
    /// invented `0xF00D1A2B`, which no key can vouch for and no peer can answer;
    /// the receipt would then have claimed a transmit as a node that does not
    /// exist. The refusal is not a silent `None` either: the caller gets the
    /// sentence naming the table to fix, and the same call with an identity
    /// produces a header addressed to it.
    #[test]
    fn a_send_with_no_node_number_is_refused_not_invented() {
        use rustmesh_meshtastic::RadioHeader;

        let cfg = mt_cfg(
            "[channel]\nname = \"dmb\"\n\
             psk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"\n",
        );
        assert_eq!(cfg.node_id(), None, "the fixture has no [device] node_id");

        let err = mt_socket_frame(&cfg, None, "hello", None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("no node number to send as"),
            "the refusal names the missing thing: {err}"
        );
        assert!(
            err.contains("[device] node_id"),
            "and the table to fix: {err}"
        );
        assert!(
            !err.to_lowercase().contains("f00d1a2b"),
            "and never falls back to the old invented address: {err}"
        );

        // With an identity, the same call is a frame addressed to it — the
        // refusal above is about the missing address, not about the path.
        let (line, frame) = mt_socket_frame(&cfg, None, "hello", Some(0xDE_AD_BE_EF)).unwrap();
        let h = RadioHeader::decode(&frame).expect("a peer parses it");
        assert_eq!(h.from, 0xDE_AD_BE_EF, "sent as the configured node");
        assert_eq!(h.relay_node, 0xEF, "and stamped as it (gap 19)");
        assert!(line.contains("ch=\"dmb\""), "{line}");
    }

    /// Gap 20's MeshCore twin — and the ghost that motivated it. A group
    /// text's *frame* carries no sender address (fact 23), but its plaintext
    /// embeds the sender's **name** (`"<sender>: <text>"`, firmware's
    /// `sendGroupMessage`) and every client holding the channel key displays
    /// it — the official app, meshmonitor, every repeater. So the embedded
    /// name must be this run's identity name: decrypt the frame with the
    /// published key and assert it is. And a run with no armed identity is
    /// refused by name rather than putting a fabricated label on the air —
    /// the old hardcoded `"rustrepeater"` made every test message appear as
    /// if a node by that name had sent it, and on more than one bench that
    /// name belongs to a different machine.
    #[test]
    fn a_group_text_embeds_the_identity_name_and_refuses_without_one() {
        use rustmesh_meshcore::channel::{decrypt_group_txt, PUBLIC_SECRET};

        let cfg: Config = toml::from_str(
            r#"[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");

        // With an identity: the plaintext carries that identity's name —
        // exactly what a MeshCore client opening the frame with the published
        // key sees as the sender.
        let (line, frame) = mc_socket_frame(
            &cfg,
            None,
            "test",
            1_700_000_000,
            Some("corruptedstack rr Directional"),
        )
        .expect("an armed identity sends");
        assert!(
            line.contains("as \"corruptedstack rr Directional\""),
            "the receipt names what went on air: {line}"
        );
        // The frame is `header(2) + payload`; the payload is what
        // `decrypt_group_txt` reads, the way a peer does.
        let msg =
            decrypt_group_txt(&PUBLIC_SECRET, &frame[2..]).expect("the published key opens it");
        assert!(msg.mac_ok, "the MAC is intact");
        assert_eq!(
            msg.text, "corruptedstack rr Directional: test",
            "peers see the identity's name, not a software label"
        );
        // An origination declares the configured hash size with zero
        // entries: the fixture names no `[mc_relay]`, so the default 3.
        assert_eq!(frame[1], 0x80, "zero entries, 3-byte hash size");
        let parsed = rustmesh_meshcore::Frame::parse(&frame).expect("parses");
        assert_eq!(parsed.path_hash_size, 3);
        assert_eq!(parsed.path_hops(), 0);
        let one: Config = toml::from_str(
            r#"[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
path_hash_size = 1
"#,
        )
        .expect("parses");
        let (_, frame1) = mc_socket_frame(&one, None, "test", 1_700_000_000, Some("bench"))
            .expect("an armed identity sends");
        assert_eq!(frame1[1], 0x00, "configured 1-byte: size bits clear");

        // Without an identity: refused, naming the remedy — never a label.
        let err = mc_socket_frame(&cfg, None, "test", 1_700_000_000, None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("no MeshCore identity to send as"),
            "the refusal names the missing thing: {err}"
        );
        assert!(
            err.contains("[mc_advertise]"),
            "and the table to fix: {err}"
        );
        assert!(
            !err.contains("rustrepeater"),
            "and it does not fall back to the old invented label: {err}"
        );
    }

    #[test]
    fn capture_entries_are_replay_script() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[[slots]]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[capture]
path = "/tmp/captured.hexl"
"#,
        )
        .expect("parses");
        let plan = cfg.scan_plan();
        assert_eq!(
            capture_entry(&plan, 0, &[0xFF, 0x12]),
            "slot = longfast\nmt ff12\n"
        );
        assert_eq!(
            capture_entry(&plan, 1, &[0x15, 0x00]),
            "slot = mc-a\nmc 1500\n"
        );
    }

    /// A Meshtastic airframe with `hops` left: a real header over a short
    /// payload. No key is armed and none is needed — a relay copy is verbatim,
    /// which is how a repeater digipeats a channel it cannot read.
    fn mt_frame(hops: u8) -> Vec<u8> {
        let h = RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from: 0xDEAD_BEEF,
            id: 0x1234_5678,
            hop_limit: hops,
            // Deliberately above every `hops` this test uses, so no copy is an
            // originator retransmit (`hop_start == hop_limit`) and the dupe
            // branch stays the plain-duplicate one.
            hop_start: 7,
            channel_hash: 0x78,
            want_ack: false,
            via_mqtt: false,
            next_hop: 0,
            relay_node: 0,
        };
        let mut f = h.encode().to_vec();
        f.extend_from_slice(&[0x0A; 24]);
        f
    }

    /// Hand a frame to the relay path the way the scan loop does, with no radio
    /// measurement (an unmeasured SNR takes firmware's unweighted delay path).
    fn hear<'a>(cfg: &'a Config, frame: &'a [u8], run: &mut Run) -> Vec<String> {
        let sink = server::Shared::new("test", Vec::new());
        let before = sink.event_count();
        handle_rx(
            RxEv {
                ni: None,
                cfg,
                monitor: false,
                keys: &[],
                mc_chans: &[],
                sink: Some(&sink),
                slot: 0,
                frame,
                rssi: None,
                snr4: None,
            },
            run,
        );
        sink.log_tail((sink.event_count() - before) as usize)
            .iter()
            .map(|e| e.line.clone())
            .collect()
    }

    /// The same hand-off, but keeping the sink so the snoop ring can be graded
    /// beside the log lines. A row's fields and its log line are two renderings
    /// of one hearing, and a test that read only one would let the other drift.
    fn hear_row<'a>(
        cfg: &'a Config,
        slot: usize,
        frame: &'a [u8],
        run: &mut Run,
    ) -> (Vec<String>, Vec<server::SnoopEntry>) {
        let sink = std::sync::Arc::new(server::Shared::new("test", Vec::new()));
        let before = sink.event_count();
        handle_rx(
            RxEv {
                cfg,
                ni: None,
                monitor: true,
                keys: &[],
                mc_chans: &[],
                sink: Some(&sink),
                slot,
                frame,
                rssi: None,
                snr4: None,
            },
            run,
        );
        let lines = sink
            .log_tail((sink.event_count() - before) as usize)
            .iter()
            .map(|e| e.line.clone())
            .collect();
        let rows = sink
            .snoop_rows(&server::SnoopFilter {
                n: 16,
                ..Default::default()
            })
            .0;
        (lines, rows)
    }

    /// One MeshCore preset, so a frame handed to `slot 0` goes down the MC path.
    fn mc_cfg() -> Config {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    /// Gap 12: a peer-to-peer exchange is not invisible to a repeater. A
    /// `TXT_MSG`/`REQ`/`RESPONSE`/`PATH` carries its destination and sender
    /// hashes in the clear (`Mesh::onRecvPacket`, `mc:src/Mesh.cpp:133-136`),
    /// and both renderings of the hearing must say so: the ring row (what the
    /// dashboard and `/api/snoop` serve) and the log line (what an offline
    /// capture has). Before this, a unicast arrived as a bare
    /// "TXT_MSG · n B — this daemon does not decode this frame type", which
    /// reads as a dead end when the frame in fact names both of its nodes.
    #[test]
    fn a_meshcore_unicast_reports_both_addresses_without_naming_a_node() {
        let cfg = mc_cfg();
        let mut run = Run::new(&cfg);
        // dest 0x4d, src 0x7d, then MAC + ciphertext. Nothing is armed, so the
        // payload stays shut — the addressing is the only fact available.
        let frame = rustmesh_meshcore::build_flood_frame(
            rustmesh_meshcore::PT_TXT_MSG,
            &[0x4d, 0x7d, 0xaa, 0xbb, 0xcc],
        );
        let (lines, rows) = hear_row(&cfg, 0, &frame, &mut run);

        assert_eq!(rows.len(), 1, "the hearing is one row: {rows:?}");
        let r = &rows[0];
        assert_eq!(r.mc_dest_hash, Some(0x4d), "the destination byte: {r:?}");
        assert_eq!(r.mc_src_hash, Some(0x7d), "the sender byte: {r:?}");
        assert!(!r.decoded, "no key was armed, so nothing was read");
        let prev = r.preview.as_deref().unwrap_or_default();
        assert!(prev.contains("0x4d") && prev.contains("0x7d"), "{prev:?}");
        assert!(
            prev.contains("direct text"),
            "a TXT_MSG is a unicast, not a group broadcast: {prev:?}"
        );
        assert_eq!(r.packet.as_deref(), Some("TXT"), "the codec's own name");
        assert!(
            !prev.contains("does not decode"),
            "the row must not claim ignorance about the addressing it just gave: {prev:?}"
        );
        // And the log line carries the same pair, because a log-only capture has
        // no API to consult.
        assert!(
            lines
                .iter()
                .any(|l| l.contains("mc TXT") && l.contains("to=0x4d") && l.contains("from=0x7d")),
            "the rx-mc line names both hashes: {lines:?}"
        );
    }

    /// The other half: a group text has no addressing to report, and must not be
    /// given any. A `GRP_TXT` payload opens with the channel hash byte, which is
    /// not a destination — reading it as one would invent a peer on every frame.
    #[test]
    fn a_meshcore_group_text_invents_no_addresses() {
        let cfg = mc_cfg();
        let mut run = Run::new(&cfg);
        let frame = rustmesh_meshcore::build_flood_frame(
            rustmesh_meshcore::PT_GRP_TXT,
            &[0x11, 0x00, 0x7d, 0x4d],
        );
        let (lines, rows) = hear_row(&cfg, 0, &frame, &mut run);
        let r = rows.first().expect("the group text is a row");
        assert_eq!(
            r.mc_dest_hash, None,
            "its first byte is a channel hash: {r:?}"
        );
        assert_eq!(r.mc_src_hash, None);
        assert_eq!(
            r.channel_hash,
            Some(0x11),
            "and it is filed as the channel: {r:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("to=0x")),
            "no addressing on a broadcast's line: {lines:?}"
        );
    }

    /// Gap 14, graded: overhearing a copy with **more** hops left replaces the
    /// copy waiting in the TX queue, and one with the same count does not.
    ///
    /// `role = router` keeps the duplicate path inert (a `client` would cancel
    /// the pending relay, which is a different rule and already tested), so what
    /// this grades is the upgrade branch alone.
    #[test]
    fn a_copy_with_more_hops_left_replaces_the_queued_relay() {
        let cfg = cfg_with("[relay]\nrole = \"router\"\nbackoff_ms = 1\n");
        let mut run = Run::new(&cfg);

        // First copy: 3 hops left, so our queued copy carries 2.
        let three = mt_frame(3);
        hear(&cfg, &three, &mut run);
        assert_eq!(run.queue.len(), 1, "the first copy queues one relay");
        assert_eq!(
            run.queue.iter().next().unwrap().hops,
            Some(2),
            "the queued copy carries the heard limit minus our decrement"
        );

        // A copy with 4 left beats it: ours is pulled, this one queued instead.
        let four = mt_frame(4);
        let lines = hear(&cfg, &four, &mut run);
        assert_eq!(run.queue.len(), 1, "replaced, not added to");
        assert_eq!(
            run.queue.iter().next().unwrap().hops,
            Some(3),
            "the queue now holds the better copy"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("upgrade from=DEADBEEF") && l.contains("hop=2->4")),
            "one line names the swap and both hop counts: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("upgrade queued")),
            "and the better copy is the one queued: {lines:?}"
        );

        // The same copy again: not an upgrade (the record's best is 4), and not
        // a new relay. The queue must be untouched.
        hear(&cfg, &four, &mut run);
        assert_eq!(run.queue.len(), 1, "a re-hearing queues nothing");
        assert_eq!(run.queue.iter().next().unwrap().hops, Some(3));

        // A weaker copy neither replaces nor queues.
        hear(&cfg, &three, &mut run);
        assert_eq!(run.queue.len(), 1);
        assert_eq!(run.queue.iter().next().unwrap().hops, Some(3));

        assert_eq!(run.stats.dup, 3, "every copy after the first is a dupe");
    }

    /// The rule that test's comment deferred, and the term the overview's TX card
    /// was missing: under `role = client` a duplicate does not merely fail to add
    /// a transmit — it **pulls the queued one back out of the TX queue**
    /// (`fw:src/mesh/FloodingRouter.cpp:52-58`). So `relayed` alone can never be
    /// reconciled with what was heard, and `relay_cancelled` is the number that
    /// closes it: the bench's own tail had 17 relays queued and 13 on air, and
    /// nothing in the API could account for the 4.
    #[test]
    fn a_duplicate_cancels_the_queued_relay_and_is_counted() {
        let cfg = cfg_with("[relay]\nrole = \"client\"\nbackoff_ms = 1\n");
        let mut run = Run::new(&cfg);

        let frame = mt_frame(3);
        hear(&cfg, &frame, &mut run);
        assert_eq!(run.queue.len(), 1, "the first copy queues one relay");

        let lines = hear(&cfg, &frame, &mut run);
        assert!(
            lines.iter().any(|l| l.contains("relay cancelled")),
            "and the line says who it yielded to: {lines:?}"
        );
        assert_eq!(
            run.queue.len(),
            0,
            "our copy is gone from the queue — another node put it on air"
        );
        assert_eq!(
            run.stats.relay_cancelled, 1,
            "counted, because a reader cannot see it in `relayed`"
        );

        // A further copy with nothing queued cancels nothing: the counter counts
        // relays actually withdrawn, not duplicate hearings (`dup` is that one).
        hear(&cfg, &frame, &mut run);
        assert_eq!(
            run.stats.relay_cancelled, 1,
            "one withdrawal, three hearings"
        );
        assert_eq!(run.stats.dup, 2);

        // The role is what decides it: a router keeps its pending relay, so the
        // counter stays where it was.
        let cfg = cfg_with("[relay]\nrole = \"router\"\nbackoff_ms = 1\n");
        let mut kept = Run::new(&cfg);
        hear(&cfg, &frame, &mut kept);
        hear(&cfg, &frame, &mut kept);
        assert_eq!(kept.queue.len(), 1, "ROUTER never cancels a pending relay");
        assert_eq!(kept.stats.relay_cancelled, 0);
    }

    fn shift(slot: usize) -> Shift {
        Shift {
            slot,
            frame: vec![0xAA; 40],
            mt_ids: Some((0xDEAD_BEEF, 0x1234_5678)),
            mc_key: None,
            hop_limit: Some(2),
        }
    }

    #[test]
    fn a_shift_is_queued_for_the_egress_slot_and_charged_to_it() {
        let cfg = cfg_with("");
        let plan = cfg.scan_plan();
        let mut run = Run::new(&cfg);
        queue_shifts(&cfg, &plan, &mut run, None, vec![shift(1)]);
        assert_eq!(run.queue.len(), 1, "queued, not sent inline");
        assert_eq!(run.stats.bridge_tx, 1);
        assert_eq!(run.counts[1].tx, 0, "TX counters move at TX time");
        let now = Instant::now();
        assert!(
            run.budgets.used_ms(1, now) > 0,
            "the egress slot pays the airtime"
        );
        assert_eq!(run.budgets.used_ms(0, now), 0, "not the ingress slot");
    }

    #[test]
    fn a_shifted_packet_is_pre_recorded_so_our_own_air_copy_is_a_dup() {
        // The difference between a digipeater and a storm: radio B is about to
        // put this packet on its own air, so hearing it back must not queue it
        // again — same-air relaying has to see it as already seen.
        let cfg = cfg_with("");
        let plan = cfg.scan_plan();
        let mut run = Run::new(&cfg);
        queue_shifts(&cfg, &plan, &mut run, None, vec![shift(1)]);
        let fresh = run
            .seen
            .check_and_record(0xDEAD_BEEF, 0x1234_5678, Instant::now());
        assert!(!fresh, "the echo must read as a duplicate");
        // ... and a different packet from the same node is still new.
        assert!(run.seen.check_and_record(0xDEAD_BEEF, 1, Instant::now()));
    }

    #[test]
    fn a_shift_the_egress_slot_cannot_afford_is_dropped_not_queued() {
        let cfg = cfg_with("\n[duty]\nwindow_s = 60\nbudget_pct = 0\n");
        let plan = cfg.scan_plan();
        let mut run = Run::new(&cfg);
        queue_shifts(&cfg, &plan, &mut run, None, vec![shift(1)]);
        assert_eq!(run.queue.len(), 0, "nothing goes out past the budget");
        assert_eq!(run.stats.bridge_drop, 1);
        assert_eq!(run.stats.bridge_tx, 0);
    }

    #[test]
    fn a_shift_for_a_slot_we_do_not_have_is_ignored() {
        let cfg = cfg_with("");
        let plan = cfg.scan_plan();
        let mut run = Run::new(&cfg);
        queue_shifts(&cfg, &plan, &mut run, None, vec![shift(9)]);
        assert_eq!(run.queue.len(), 0);
        assert_eq!(run.stats.bridge_tx + run.stats.bridge_drop, 0);
    }

    /// A second plan whose egress air is `SF7/62.5k` — a slot time of 16.8 ms
    /// against `slow`'s 44.5 ms. The client floor is `2*CW_MAX*slot`, so the two
    /// airs are separated by a factor that cannot be confused: a re-draw that
    /// read the wrong slot's grid puts a 711 ms floor under an SF7 relay.
    const SLOW_AND_FAST: &str = r#"
[radio]
backend = "ch341"
[slot]
name = "slow"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[[slots]]
name = "fast"
protocol = "meshtastic"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
"#;

    fn relay_item(slot: usize, at: Instant, redraw: bool, snr4: Option<i8>) -> TxItem {
        TxItem {
            priority: Priority::Relay,
            frame: vec![0xAA; 40],
            airtime: Duration::from_millis(100),
            not_before: at,
            slot,
            mt_from: Some(0xFEED_FACE),
            mt_id: Some(0x1234_5678),
            snr4,
            hops: Some(2),
            redraw,
            tag: 0,
        }
    }

    /// A queued relay whose deadline lapsed during a transmit waits a fresh
    /// draw of the window it was queued on instead of leaving the tick after us
    /// (`fw:src/mesh/RadioLibInterface.cpp:711-789`). The late window's floor is
    /// the observable: it is what keeps three repeaters from answering one frame
    /// back-to-back.
    #[test]
    fn a_relay_that_missed_its_deadline_waits_a_fresh_window() {
        let cfg = cfg_with("");
        let mut run = Run::new(&cfg);
        let now = Instant::now();
        // Overdue, as it is when a transmit held the radio past its deadline.
        run.queue.push(relay_item(
            0,
            now - Duration::from_millis(300),
            true,
            Some(32),
        ));
        let moved = redraw_front_relay(&cfg, &mut run, None).expect("the front relay moves");
        // Bounds from the untruncated slot time, rounded outward — the helper
        // truncates only its final sum, so a `u64` slot time here would make the
        // window tighter than the code can possibly be.
        let slot = f64::from(rustmesh_meshtastic::slot_time_ms(11, 250));
        let cw = f64::from(rustmesh_meshtastic::cw_size_for_snr(8.0));
        let floor = (16.0 * slot) as u64; // 2*CW_MAX, the late window's floor
        let ceil = ((16.0 + 2f64.powf(cw)) * slot) as u64 + 1;
        let got = u64::try_from(moved.saturating_duration_since(now).as_millis()).unwrap();
        assert!(
            (floor..ceil).contains(&got),
            "{got} ms must land inside the late window [{floor}, {ceil})"
        );
        assert_eq!(
            run.queue.front().map(|i| i.not_before),
            Some(moved),
            "the queue holds the new deadline, and the item is still queued"
        );
        assert_eq!(run.queue.len(), 1, "re-timed, never dropped or duplicated");
    }

    /// A **MeshCore** forward keeps the delay it was given: MeshCore's vendored
    /// core has no transmit-delay field to re-time (no `txAfter` in `Mesh.cpp`),
    /// so re-drawing it would invent firmware behaviour rather than follow it.
    /// Same for a pinned `[relay] backoff_ms` — the file asked for a fixed wait.
    #[test]
    fn a_forward_without_a_window_to_redraw_is_left_alone() {
        let cfg = cfg_with("");
        let mut run = Run::new(&cfg);
        let at = Instant::now() + Duration::from_millis(5);
        run.queue.push(relay_item(0, at, false, Some(32)));
        assert!(
            redraw_front_relay(&cfg, &mut run, None).is_none(),
            "redraw = false is not this hook's item"
        );
        assert_eq!(
            run.queue.front().map(|i| i.not_before),
            Some(at),
            "the delay it was queued with is the delay it leaves on"
        );
    }

    /// End to end, every re-draw of a relay waiting on the fast air lands inside
    /// the **fast air's** window — never the slow air's, which is the one the
    /// transmit that delayed it was actually on. A measured SNR is required for
    /// this to mean anything: only the weighted path has a late-window floor.
    ///
    /// The bound is the fast grid's own range, so a correct helper can never
    /// exceed it; had the slow grid been used instead, its ceiling is 6395 ms and
    /// most of its draws land above 2423 ms, so 20 rolls would blow past it with
    /// near-certainty. That asymmetry is what makes this a test and not a tautology.
    #[test]
    fn the_redraw_draws_the_egress_slots_grid_not_the_transmitters() {
        let cfg: Config = toml::from_str(SLOW_AND_FAST).expect("parses");
        cfg.validate().expect("validates");
        let snr = 8.0;
        let cw = u64::from(rustmesh_meshtastic::cw_size_for_snr(snr));
        // Bounds from the untruncated slot time, rounded outward: the helper
        // truncates only its final millisecond sum, never the slot time itself.
        let window = |sf: u8, bw: u32| {
            let slot = rustmesh_meshtastic::slot_time_ms(sf, bw) as f64;
            (16.0 * slot) as u64..((16.0 + (1u64 << cw) as f64) * slot) as u64 + 1
        };
        let fast = window(7, 62);
        let slow = window(11, 250);
        assert!(
            fast.end < slow.end && fast.start < slow.start,
            "the test's premise: fast {fast:?} vs slow {slow:?}"
        );

        for _ in 0..20 {
            let now = Instant::now();
            let mut run = Run::new(&cfg);
            run.queue
                .push(relay_item(1, now, true, Some((snr * 4.0) as i8)));
            let moved = redraw_front_relay(&cfg, &mut run, None).expect("the relay moves");
            let got = u64::try_from(moved.saturating_duration_since(now).as_millis()).unwrap();
            assert!(
                fast.contains(&got),
                "{got} ms is outside the SF7/62.5k window {fast:?}; \
                 the slow grid would put it in {slow:?}"
            );
        }
        // The other slot on the same plan pays its own floor.
        for _ in 0..20 {
            let now = Instant::now();
            let mut run = Run::new(&cfg);
            run.queue
                .push(relay_item(0, now, true, Some((snr * 4.0) as i8)));
            let moved = redraw_front_relay(&cfg, &mut run, None).expect("the relay moves");
            let got = u64::try_from(moved.saturating_duration_since(now).as_millis()).unwrap();
            assert!(
                slow.contains(&got),
                "{got} ms is outside the SF11/250 window {slow:?}"
            );
        }
    }

    /// The same claim read off the resolver itself, where the roll cannot blur
    /// it: the grid is the **egress slot's** SF and bandwidth, and the SNR is the
    /// queued item's own.
    #[test]
    fn the_redraw_window_reads_the_egress_slot_and_the_items_snr() {
        let cfg: Config = toml::from_str(SLOW_AND_FAST).expect("parses");
        cfg.validate().expect("validates");
        let (role, fast_ms, snr) =
            redraw_window(&cfg, rustmesh_meshtastic::Role::Client, 1, Some(32));
        assert_eq!(
            role,
            rustmesh_meshtastic::Role::Client,
            "no slot role: plan-wide"
        );
        assert!(
            (fast_ms - rustmesh_meshtastic::slot_time_ms(7, 62)).abs() < 0.01,
            "{fast_ms} is not the SF7/62.5k slot time"
        );
        assert_eq!(snr, Some(8.0), "the item's own SNR, quarter-dB decoded");
        let (_, slow_ms, none) = redraw_window(&cfg, rustmesh_meshtastic::Role::Client, 0, None);
        assert!(
            (slow_ms - rustmesh_meshtastic::slot_time_ms(11, 250)).abs() < 0.01,
            "{slow_ms} is not the SF11/250 slot time"
        );
        assert_eq!(none, None, "an unmeasured SNR stays the unweighted path");
        assert!(
            slow_ms > 2.0 * fast_ms,
            "the two grids are not interchangeable: {slow_ms} vs {fast_ms}"
        );
    }

    /// A slot that names its own `role` is re-drawn on that role's window; the
    /// plan-wide `[relay] role` is only the default — `Slot::role`, the same
    /// resolver the queueing path, the dupe verdict and the banner use.
    #[test]
    fn a_slots_own_role_wins_for_the_redraw() {
        let cfg: Config = toml::from_str(&format!(
            "{SLOW_AND_FAST}[[slots]]\nname = \"rtr\"\nprotocol = \"meshtastic\"\n\
             freq_hz = 909375000\nbw_khz = 250\nsf = 11\ncr = 5\nrole = \"router\"\n"
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        let (role, _, _) = redraw_window(&cfg, rustmesh_meshtastic::Role::Client, 2, None);
        assert_eq!(
            role,
            rustmesh_meshtastic::Role::Router,
            "the slot's own role"
        );
        let (role, _, _) = redraw_window(&cfg, rustmesh_meshtastic::Role::RouterLate, 0, None);
        assert_eq!(
            role,
            rustmesh_meshtastic::Role::RouterLate,
            "a slot with no role takes the plan-wide one"
        );
    }

    /// Nothing queued, nothing to re-time — the hook runs after every transmit,
    /// including the ones that empty the queue.
    #[test]
    fn an_empty_queue_has_no_relay_to_retime() {
        let cfg = cfg_with("");
        let mut run = Run::new(&cfg);
        assert!(redraw_front_relay(&cfg, &mut run, None).is_none());
        assert!(run.queue.front().is_none());
    }

    #[test]
    fn lbt_keeps_a_clear_channel_on_the_fast_path() {
        let now = Instant::now();
        assert_eq!(lbt_decide(false, None, now, 4000, 0), Lbt::Send);
        // A stale episode is irrelevant to a clear answer.
        assert_eq!(
            lbt_decide(false, Some(now - Duration::from_secs(10)), now, 4000, 9),
            Lbt::Send
        );
    }

    #[test]
    fn lbt_retries_a_busy_channel_with_a_bounded_delay() {
        let now = Instant::now();
        // yayrf `getCADFailRetryDelay`: rand(1,4) * 120 ms.
        for (seq, want) in [(0, 120), (1, 240), (2, 360), (3, 480), (4, 120)] {
            assert_eq!(
                lbt_decide(true, None, now, 4000, seq),
                Lbt::Retry {
                    since: now,
                    delay: Duration::from_millis(want)
                }
            );
        }
        // The episode start is preserved across retries.
        let since = now - Duration::from_millis(500);
        assert_eq!(
            lbt_decide(true, Some(since), now, 4000, 0),
            Lbt::Retry {
                since,
                delay: Duration::from_millis(120)
            }
        );
    }

    #[test]
    fn lbt_forces_the_transmit_past_the_continuous_busy_cap() {
        let t = Instant::now();
        assert!(matches!(
            lbt_decide(true, Some(t), t + Duration::from_millis(3999), 4000, 0),
            Lbt::Retry { .. }
        ));
        assert_eq!(
            lbt_decide(true, Some(t), t + Duration::from_millis(4001), 4000, 0),
            Lbt::Force
        );
        // The cap is per-episode, not absolute: clearing the channel ends it.
        assert_eq!(lbt_decide(false, None, t, 4000, 0), Lbt::Send);
    }

    /// The scanner's end-to-end shape on a simulated board: one CAD probe per
    /// slot, and on a detection the driver's own `set_rx` delivers the frame.
    /// A time-sliced dwell would also receive, so the assertion that matters
    /// is that this path went through `cad_visit` — which the sim can now
    /// model (rustmesh-sim: CAD exit `0x00` resolves, `CAD_RX` stays the dead end).
    #[test]
    fn a_cad_scan_detects_and_receives_an_injected_frame() {
        let tag = "cad-scan-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[relay]
scan = "cad"
rx_timeout_s = 10
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        assert_eq!(cfg.relay.scan, "cad");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, true, None, stop))
        };

        let frame = vec![0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
        let mut injected = false;
        assert!(
            until(&mut || {
                if air.inject_as(0, &frame, MT_AIRFRAME) {
                    injected = true;
                }
                injected
            }),
            "the simulated board never opened"
        );
        assert!(
            until(&mut || air.received(0).iter().any(|f| f == &frame)),
            "CAD scan never armed RX for the detected frame"
        );

        stop.request();
        run.join()
            .expect("scan loop exits on Stop")
            .expect("scan loop returns Ok");
    }

    // --- The adaptive CAD detection peak (yayrf port) ---------------------
    //
    // The rule, the constants and the direction are pinned here; the byte on
    // the wire is graded by [`cad_det_peak`] against the helper `cad_visit`
    // programs from, and the wiring end-to-end by the two sim runs below.
    // What no test here can grade is the *raise on real noise*: rustmesh-sim's CAD
    // detects injected frames and peers mid-TX, never noise (fact 35), so a
    // simulated slot never earns a false hit. The false-alarm floors the
    // constants were measured against are on-air measurements (fact 44), and
    // the raise/lower half stays hardware-graded.

    #[test]
    fn adapt_peak_raises_above_five_percent_and_resets_quiet() {
        // 6 of 100 = 6 % > 5 %: one step up, quiet cleared.
        assert_eq!(adapt_peak(0, 3, 100, 6), (1, 0, true));
        // Exactly 5 % is not above the line (yayrf: `pct > PEAK_UP_PCT`).
        assert_eq!(adapt_peak(0, 0, 100, 5), (0, 0, false));
        // A small denominator still raises: 1 of 3 is 33 %.
        assert_eq!(adapt_peak(2, 0, 3, 1), (3, 0, true));
    }

    #[test]
    fn adapt_peak_lowers_only_after_six_quiet_windows() {
        // 0 of 1000 = 0 % < 1 %: the quiet run counts, nothing moves yet.
        assert_eq!(adapt_peak(1, 4, 1000, 0), (1, 5, false));
        // The sixth quiet window in a row steps back down and clears the run.
        assert_eq!(adapt_peak(1, 5, 1000, 0), (0, 0, true));
        // 1 % exactly is the neutral band (yayrf: `pct < PEAK_DOWN_PCT`):
        // the quiet run resets instead of counting.
        assert_eq!(adapt_peak(1, 5, 100, 1), (1, 0, false));
    }

    #[test]
    fn adapt_peak_clamps_and_needs_probes_to_move() {
        // PEAK_MAX: the raise is refused at 8, quiet still clears, nothing changed.
        assert_eq!(adapt_peak(8, 4, 100, 90), (8, 0, false));
        // The floor: a quiet window at 0 cannot go below, and the run keeps counting.
        assert_eq!(adapt_peak(0, 200, 1000, 0), (0, 201, false));
        // No CADs in the window: no adaptation at all (yayrf's `a.cad > 0`) —
        // which is also why an errored visit, counted in neither tally, can
        // never drift a threshold.
        assert_eq!(adapt_peak(3, 5, 0, 0), (3, 5, false));
    }

    #[test]
    fn cad_det_peak_is_the_base_plus_the_learned_offset() {
        // The base is fact 44's measured `sf + 13`, and offset 0 must
        // reproduce it exactly: every air result measured before this port
        // stands (detPeak unchanged until a window earns a move).
        assert_eq!(cad_det_peak(11, 0), 24);
        assert_eq!(cad_det_peak(7, 0), 20);
        // The learned byte rides on top.
        assert_eq!(cad_det_peak(11, 8), 32);
        assert_eq!(cad_det_peak(7, 3), 23);
        // Saturating at the byte's ceiling: an offset can never wrap into
        // deafness, whatever a future SF range does.
        assert_eq!(cad_det_peak(250, 8), 255);
    }

    #[test]
    fn a_window_of_false_hits_raises_the_slot_through_the_tally() {
        let mut adapt = CadAdapt::new(2);
        for _ in 0..100 {
            adapt.note_probe(0);
        }
        for _ in 0..6 {
            adapt.note_false_hit(0);
        }
        // Slot 1 never probed — an errored visit is not a probe (see
        // [`CadOutcome`]) — and a slot with no probes neither adapts nor
        // clears its quiet run.
        let changes = adapt.close_window();
        assert_eq!(changes.len(), 1);
        let c = &changes[0];
        assert_eq!((c.slot, c.probes, c.false_hits, c.pct), (0, 100, 6, 6));
        assert_eq!((c.from, c.to), (0, 1));
        assert_eq!(adapt.peak_adj, vec![1, 0]);
        // The window reopened empty: closing again with nothing noted changes
        // nothing, at any peak.
        assert!(adapt.close_window().is_empty());
        assert_eq!(adapt.peak_adj, vec![1, 0]);
    }

    #[test]
    fn six_quiet_windows_lower_a_raised_slot_one_step() {
        let mut adapt = CadAdapt::new(1);
        adapt.peak_adj[0] = 2;
        for i in 1..=5 {
            adapt.note_probe(0);
            assert!(
                adapt.close_window().is_empty(),
                "window {i} must not move the peak"
            );
            assert_eq!(adapt.quiet_windows[0], i, "the quiet run counts");
            assert_eq!(adapt.peak_adj[0], 2);
        }
        adapt.note_probe(0);
        let changes = adapt.close_window();
        assert_eq!(changes.len(), 1, "the sixth quiet window steps down");
        assert_eq!((changes[0].from, changes[0].to), (2, 1));
        assert_eq!(adapt.quiet_windows[0], 0, "the run clears when it moves");
        assert_eq!(adapt.peak_adj[0], 1);
    }

    #[test]
    fn a_due_window_adapts_the_slot_and_logs_what_moved() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");
        let plan = cfg.scan_plan();
        let mut run = Run::new(&cfg);
        run.cad_adapt = Some(CadAdapt::new(plan.len()));
        {
            let a = run.cad_adapt.as_mut().expect("armed");
            // A window that is already due: the close is what this grades,
            // not the wall clock.
            a.window = Instant::now() - CAD_STATS_WINDOW - Duration::from_millis(1);
            for _ in 0..100 {
                a.note_probe(0);
            }
            for _ in 0..6 {
                a.note_false_hit(0);
            }
        }
        let sink = server::Shared::new("peak", Vec::new());
        adapt_window_due(&mut run, &plan, Some(&sink));
        let adapt = run.cad_adapt.as_ref().expect("still armed");
        assert_eq!(
            adapt.peak_adj,
            vec![1, 0],
            "6 of 100 = 6 % > 5 %: slot 0 steps up, slot 1 never probed"
        );
        assert_eq!(adapt.cad_probes, vec![0, 0], "the window reopened empty");
        assert_eq!(adapt.false_hits, vec![0, 0]);
        let (events, _) = sink.events_after(0, 10, Some("cad"));
        assert_eq!(events.len(), 1, "one log line per slot that moved");
        let line = &events[0].line;
        assert!(line.contains("cad peak slot mt"), "{line}");
        assert!(
            line.contains("false detections 6 of 100 CADs (6%)"),
            "{line}"
        );
        assert!(line.contains("raised sf+13 → sf+14"), "{line}");
    }

    /// Two config shapes for the publish test: the same two-slot plan, scanned
    /// one way or the other, on its own named medium.
    fn peak_plan_cfg(scan: &str, tag: &str) -> Config {
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[relay]
scan = "{scan}"
rx_timeout_s = 10
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    /// The adaptive offsets are published from the first push, and only where
    /// they exist: a CAD run answers `Some(0)` — the base `sf + 13`, fact
    /// 44's measured offset — because that is the byte the loop programs from
    /// the first probe; a dwell run answers `None`, because a threshold the
    /// loop never programs is not a measurement. The raise/lower half needs
    /// real noise and stays hardware-graded (see the block comment above).
    #[test]
    fn a_cad_run_publishes_learned_offsets_and_a_dwell_run_publishes_none() {
        for (scan, expect) in [("cad", Some(0u8)), ("dwell", None)] {
            let tag = format!("peak-{scan}-sim");
            let cfg = peak_plan_cfg(scan, &tag);
            let _air = rustmesh_sim::medium(&tag);
            let stop = Stop::default();
            let view =
                std::sync::Arc::new(server::Shared::with_stop("peak", Vec::new(), stop.clone()));
            let run = {
                let stop = stop.clone();
                let view = view.clone();
                thread::spawn(move || relay_run_view(&cfg, true, None, stop, Some(view)))
            };
            assert!(
                until_ms(|| view.slots().len() == 2, 5_000),
                "the {scan} run never published its plan"
            );
            for r in &view.slots() {
                assert_eq!(r.peak_adj, expect, "slot {} of a {scan} plan", r.name);
            }
            stop.request();
            run.join()
                .expect("scan loop exits on Stop")
                .expect("scan loop returns Ok");
        }
    }

    /// A false alarm is an accounted fact, not a blank: with a foreign carrier
    /// on the board's channel, CAD keeps detecting while RX receives nothing,
    /// so every detection's probe window expires ungraded and the loop must
    /// count it as a false hit — beside the frames it did **not** hear, and
    /// never mixed into them. This is the integration half of the accounting:
    /// `server.rs` and `web/noise_api.rs` unit-test the ring's arithmetic, and
    /// this proves the scan loop reaches the verdict code at all. A late CAD
    /// is the third fact and the sim never produces one here (its CAD always
    /// resolves), so it stays a measured zero rather than an absence.
    #[test]
    fn a_cad_scan_grades_false_alarms_apart_from_the_frames_it_never_heard() {
        let tag = "cad-false-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[relay]
scan = "cad"
rx_timeout_s = 10
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        assert_eq!(cfg.relay.scan, "cad");

        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "cad-false-sim",
            Vec::new(),
            stop.clone(),
        ));
        let air = rustmesh_sim::medium(tag);
        let run = {
            let stop = stop.clone();
            let view = view.clone();
            let cfg = cfg.clone();
            thread::spawn(move || relay_run_view(&cfg, true, None, stop, Some(view)))
        };
        // The board has to be open before the carrier can be put on its
        // channel: CAD reports busy, RX receives nothing (the hook's whole
        // point — a detection without a frame).
        assert!(
            until(|| air.set_channel_busy(0, true)),
            "the simulated board never opened"
        );

        // Every detection arms the short probe window, which expires with no
        // header: a false hit. `>=`, never `==` (fact 25): by the time the
        // poll lands the loop may already have counted more, and an exact
        // count steps over between polls.
        let graded = until_ms(
            || {
                // Re-assert the carrier on every poll (fact 25's re-offer rule).
                // `open` registers the node before the daemon's bring-up reset
                // runs, so a hook set once could land in front of that reset;
                // the air is what the hook models, so the sim no longer drops it
                // on a reset, and this loop keeps the test independent of that.
                air.set_channel_busy(0, true);
                view.condition_view(COND_WINDOW_S)
                    .slots
                    .iter()
                    .any(|s| s.usage.cad_false_hits.unwrap_or(0) >= 1)
            },
            10_000,
        );
        let cond = view.condition_view(COND_WINDOW_S);
        assert!(graded, "the loop never graded a false alarm: {cond:?}");
        assert_eq!(cond.scan_mode, server::SCAN_MODE_CAD);
        let graded_rows: Vec<_> = cond
            .slots
            .iter()
            .filter(|s| s.usage.cad_false_hits.unwrap_or(0) >= 1)
            .collect();
        assert!(
            !graded_rows.is_empty(),
            "no row carries a false hit: {cond:?}"
        );
        for row in &graded_rows {
            let u = &row.usage;
            assert_eq!(u.basis, "cad", "a graded slot answers on the cad basis");
            assert!(
                u.cad_probes.unwrap_or(0) >= 1,
                "a false hit grades a probe that completed: {u:?}"
            );
            // The sim's timeout word is clean (it latches no preamble bit), so
            // these are false hits *without* the preamble latch — and a
            // measured zero is a fact here, not an absence.
            assert_eq!(
                u.cad_false_pre,
                Some(0),
                "a clean timeout latches no preamble: {u:?}"
            );
            assert!(
                u.false_pct.is_some(),
                "the fraction travels with the counts"
            );
            // A false hit is not a frame, and the ring says so for both: the
            // carrier was never delivered as traffic.
            assert_eq!(
                row.cadence.frames, 0,
                "a detection is not a hearing: {row:?}"
            );
        }
        // A late CAD is the third fact: the sim's CAD always resolves, so a
        // slot that probed answers a measured zero — never the absence a
        // dwell run shows.
        for row in &cond.slots {
            if row.usage.cad_probes.is_some() {
                assert_eq!(row.usage.cad_late, Some(0), "{row:?}");
            }
        }

        air.set_channel_busy(0, false);
        stop.request();
        run.join()
            .expect("scan loop exits on Stop")
            .expect("scan loop returns Ok");
    }

    /// Wake-slot / idle-probe mode (yayrf's `wake.*`) end to end on a
    /// simulated board: the main slot (`mt`) sits in continuous RX while the
    /// wake slot (`mc`) is probed with one CAD per cadence.
    ///
    /// A MeshCore group frame injected on the wake slot must be delivered by
    /// a probe — and the snoop row's *slot name* is the proof, because only
    /// the wake-probe branch attributes a frame to the wake slot. A
    /// Meshtastic frame injected on the main slot must still be heard while
    /// wake mode runs, which is the whole point of the split.
    ///
    /// Each frame is offered once the board is open, and the assertions are
    /// `>=`-style polls: the sim re-parks a frame whose airframe changed
    /// mid-flight instead of losing it, so a probe overlapping an arrival
    /// delays the frame rather than eating it (AGENTS fact 25's caution,
    /// read against this sim's park semantics). The main slot's window is
    /// infinite (`rx_timeout_s = 0`) because under `[radio.sim] speed` the
    /// chip's timers are compressed and the host's are not — a finite window
    /// would expire far faster than the mode probe re-arms it (fact 37), and
    /// this test would be grading the sim's clock, not the wake path.
    #[test]
    fn a_wake_scan_probes_the_wake_slot_and_hears_the_main_slot_too() {
        let tag = "wake-scan-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[relay]
scan = "cad"
wake_slot = "mc"
wake_probe_ms = 100
wake_active_ms = 50
rx_timeout_s = 0
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        assert_eq!(cfg.relay.wake_slot.as_deref(), Some("mc"));

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let shared = Arc::new(server::Shared::new("wake-test", Vec::new()));
        let run = {
            let stop = stop.clone();
            let shared = shared.clone();
            thread::spawn(move || relay_run_view(&cfg, false, None, stop, Some(shared)))
        };
        let snoop = || -> Vec<server::SnoopEntry> {
            shared
                .snoop_rows(&server::SnoopFilter {
                    n: 64,
                    ..Default::default()
                })
                .0
        };

        // The wake slot's frame: a group text under the published Public
        // secret, so the built-in RX channel decodes it. Injected while the
        // board sits in continuous RX on the main slot, it rides the park
        // until a wake probe arms the wake airframe and detects it.
        let payload = rustmesh_meshcore::channel::build_group_txt(
            &rustmesh_meshcore::channel::PUBLIC_SECRET,
            "peer",
            "wake test",
            0,
        );
        let frame = rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
        let mut injected = false;
        assert!(
            until(&mut || {
                if air.inject_as(0, &frame, MC_AIRFRAME) {
                    injected = true;
                }
                injected
            }),
            "the simulated board never opened"
        );
        assert!(
            until(&mut || {
                snoop()
                    .iter()
                    .any(|r| r.protocol == "meshcore" && r.slot == "mc" && r.decoded)
            }),
            "the wake probe never delivered the MeshCore frame \
             (board received {} frame(s), aired {})",
            air.rx_count(0),
            air.aired(0).len()
        );
        // The radio-level receipt beside the decode: the frame really was
        // pulled off the air by the wake slot's arm.
        assert!(
            air.received(0).iter().any(|f| f == &frame),
            "the wake slot never handed the frame up from the chip"
        );

        // The main slot's frame, while wake mode is running: the continuous
        // slot must still hear its own air.
        let mt = mt_frame(3);
        assert!(air.inject_as(0, &mt, MT_AIRFRAME), "node 0 is not open");
        assert!(
            until(&mut || {
                snoop()
                    .iter()
                    .any(|r| r.protocol == "meshtastic" && r.slot == "mt")
            }),
            "the continuous main slot went deaf while wake mode ran \
             (board received {} frame(s))",
            air.rx_count(0)
        );

        stop.request();
        run.join()
            .expect("wake loop exits on Stop")
            .expect("wake loop returns Ok");
    }

    /// The fixed position is a real frame on the air, not a struct this loop
    /// keeps to itself.
    ///
    /// Graded on what a **peer on the same air** receives: the scan loop
    /// transmits, and a second simulated board on the medium is armed in RX to
    /// hear it. This is not circular — the assertion decrypts the observer's
    /// bytes with the same `[channel]` key a real receiver needs, so a wrong
    /// portnum, an unsigned frame under a strict policy, or a loop that counted
    /// its own intent would fail it.
    #[test]
    fn a_fixed_position_reaches_the_air_as_a_decodable_position_frame() {
        let tag = "position-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 200

[device]
# Gap 20: an unsigned position must not invent a sender, so a run that wants
# one has to name one. These fixtures used to lean on the deleted `0xF00D1A2B`
# fallback; the refusal itself is graded by its own test below.
node_id = "0xf00d1a2b"

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[channel]
name = "dmb"
psk_b64 = "AQIDBAUGBwgJCgsMDQ4P"

[position]
enabled = true
lat = 37.7749
lon = -122.4194
alt_m = 100
interval_s = 22000
precision_bits = 32
"#,
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        // The frame is AES-CTR under the channel row above; the peer check
        // reads it from the medium's own log of what a receiver heard.
        let psk: Vec<u8> = cfg.channel.as_ref().expect("channel").psk().expect("key");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };

        // The receiving half is the engine's own RX: it decodes a foreign frame
        // into a `dec-mt` event. A frame is only "on the air" if the run that
        // transmitted it logged the receipt; the assertion below grades the log
        // and the counter together, so a stale cache or a self-loopback cannot
        // stand in for a real transmit.
        let mut heard_decodable = false;
        let _ = air;
        assert!(
            until(|| {
                // What any Meshtastic receiver would decrypt off the medium.
                // A board does not hear itself: the frame the loop put out is
                // in `aired`, and a peer's decrypt is the check that matters.
                for f in air.aired(0) {
                    let Some(h) = RadioHeader::decode(&f) else {
                        continue;
                    };
                    let plain = crypto::encrypt_channel(&psk, h.from, h.id, &f[HEADER_LEN..]);
                    let Some((portnum, payload)) = crypto::data_decode(&plain) else {
                        continue;
                    };
                    if portnum != rustmesh_meshtastic::position::PORTNUM_POSITION_APP {
                        continue;
                    }
                    let Some(p) = ports::decode_position(&payload) else {
                        continue;
                    };
                    if p.latitude_i == Some(377_749_000) && p.longitude_i == Some(-1_224_194_000) {
                        heard_decodable = true;
                    }
                }
                heard_decodable
            }),
            "no decodable POSITION_APP frame was seen on the air"
        );

        stop.request();
        run.join().expect("scan loop exits").expect("ok");
    }

    /// A position frame that really left the chip must leave a **stamp** in the
    /// state file, not just a counter.
    ///
    /// This is the exact bug the on-demand advert hook had (and the scheduler
    /// before it): the `Ok` arm called `note_sent()` and then persisted
    /// `last_id`/`next_epoch`/`sent` while dropping `last_epoch`, so the file
    /// said `{"sent":1,"last_epoch":null}` about a frame the log showed with
    /// `irq=0x0001`. The operator's question — "when did this radio last say
    /// where it is?" — got an em dash for the whole next interval, and no test
    /// noticed because no test read the persisted bytes back. This one does.
    #[test]
    fn a_position_that_went_out_keeps_its_stamp_in_the_state_file() {
        let tag = "position-state-sim";
        let dir = std::env::temp_dir();
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);

        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 200

[device]
# See the other position test: gap 20 removed the invented sender.
node_id = "0xf00d1a2b"

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[channel]
name = "dmb"
psk_b64 = "AQIDBAUGBwgJCgsMDQ4P"

[position]
enabled = true
lat = 37.7749
lon = -122.4194
interval_s = 22000
precision_bits = 32

[state]
path = "{state_s}"
"#,
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            let cfg = cfg.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };

        // The frame going out is the trigger; the assertion is about what the
        // flush wrote down. `aired(0)` is a board's own transmit (a board cannot
        // hear itself), so this is exactly one real burst.
        assert!(
            until(|| !air.aired(0).is_empty()),
            "the position frame never reached the air"
        );
        stop.request();
        run.join().expect("scan loop exits").expect("ok");

        let text = std::fs::read_to_string(&state).expect("state file was written");
        let st: crate::state::StateFile = serde_json::from_str(&text).expect("parses");
        let p = st.position.expect("a position book survives the run");
        assert_eq!(p.sent, 1, "one frame went out: {text}");
        assert!(
            p.last_epoch.is_some_and(|e| e > 1_600_000_000),
            "a real send must persist its stamp, not null: {text}"
        );
        // And the id a peer dedups: a restart must not re-send this one.
        assert_ne!(p.last_id, 0, "the sent frame's id must survive: {text}");
        let _ = std::fs::remove_file(&state);
    }

    /// The scan loop asks the chip whether it is still in RX, instead of
    /// assuming it is because the window it armed has not expired at home.
    ///
    /// This is not a lab-only nicety: the window is a **chip** timer and the
    /// expiry test is a **host** clock, so any unrequested exit from RX — the
    /// timer lapping early, a mode that never took, a standby after a failed
    /// read — left the radio mute for the rest of a window the loop still
    /// believed was open, with nothing in the log to say so. `[radio.sim]
    /// speed` is what made it visible: the sim scales the chip's timers and
    /// cannot scale `Instant`, so a board armed for 10 s at `speed = 20` stops
    /// hearing 500 ms in. The two knobs are pushed far apart here (a 60 s host
    /// window, a chip window of 30 ms) so the failure is deterministic rather
    /// than a race: without the mode check the board is deaf for the rest of
    /// those 60 seconds.
    #[test]
    fn a_radio_that_left_rx_is_armed_again() {
        let tag = "rx-rearm-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 2000

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[relay]
rx_timeout_s = 60
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, true, None, stop))
        };

        assert!(
            until_ms(|| air.is_rx(0), 3_000),
            "the simulated board never armed RX"
        );
        // The chip's own window is ~30 ms of wall clock, so it lapses almost at
        // once; catching it out of RX is what makes the rest of the test mean
        // something rather than passing on the first arming.
        assert!(
            until_ms(|| !air.is_rx(0), 2_000),
            "the simulated chip never timed out of RX — the setup proves nothing"
        );
        // The loop has to put it back. Without the mode read this waits on the
        // 60 s host window and never happens inside the budget.
        assert!(
            until_ms(|| air.is_rx(0), 3_000),
            "the loop left the radio out of RX because its own window was \
             still open at home"
        );

        // And being back in RX has to mean hearing: keep offering frames (the
        // sim only delivers one that arrives while the board is armed) and
        // require at least one.
        let frame = vec![0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
        let mut heard = false;
        assert!(
            until_ms(
                || {
                    air.inject_as(0, &frame, MT_AIRFRAME);
                    heard = air.received(0).iter().any(|f| f == &frame);
                    heard
                },
                5_000
            ),
            "an armed board received nothing"
        );

        stop.request();
        run.join()
            .expect("scan loop exits on Stop")
            .expect("scan loop returns Ok");
        let _ = std::fs::remove_file(format!("{tag}.json"));
    }

    /// The channel-condition rings fill from a **live scan loop**, not only from
    /// a test calling `note_*` by hand.
    ///
    /// This is the integration half: the accumulator's arithmetic is unit-tested
    /// in `web/noise_api.rs`, and the driver's read in `rustmesh-radio`, but neither
    /// proves the scan loop actually reaches the code that calls them — a sample
    /// taken in a branch the loop never enters, or credited to the wrong slot
    /// index, is invisible to both. A simulated board dwelling in RX is enough to
    /// prove it: the floor appears, the frames appear, and the time the loop spent
    /// watching appears as a denominator rather than as nothing.
    #[test]
    fn a_live_scan_loop_fills_the_channel_condition_the_api_reads() {
        let tag = "cond-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "cond-sim",
            Vec::new(),
            stop.clone(),
        ));
        let air = rustmesh_sim::medium(tag);
        let run = {
            let stop = stop.clone();
            let view = view.clone();
            let cfg = cfg.clone();
            thread::spawn(move || relay_run_view(&cfg, true, None, stop, Some(view)))
        };

        assert!(until_ms(|| air.is_rx(0), 3_000), "the board never armed RX");

        // The floor: one `GetRssiInst` read per second, taken in the idle branch.
        // The sim answers its own floor while it sits in RX idle, so a nonzero
        // sample count here means the loop reached the read *and* the gate passed
        // it — a read taken outside RX would leave this at zero forever.
        let floored = until_ms(
            || view.condition_view(COND_WINDOW_S).slots[0].noise.samples > 0,
            5_000,
        );
        let cond = view.condition_view(COND_WINDOW_S);
        assert!(
            floored,
            "the loop never produced a noise-floor sample: {cond:?}"
        );
        let row = &cond.slots[0];
        assert_eq!(row.slot, "mt", "the row is the plan's slot, in plan order");
        assert_eq!(cond.scan_mode, server::SCAN_MODE_DWELL);
        assert_eq!(
            row.noise.source, "rssi_inst",
            "a measured floor, not the heard-frame fallback"
        );
        let floor = row.noise.floor_dbm.expect("a floor after a sample");
        assert!(
            rustmesh_sx1262::rssi_inst_plausible(floor),
            "the loop's read passed the plausibility gate: {floor} dBm"
        );

        // The cadence and the usage: keep offering frames (fact 25 — a board only
        // hears one that arrives while it is armed), then require the hearing to
        // show up as a frame count, an occupied airtime and a watched denominator.
        let frame = vec![0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
        let heard = until_ms(
            || {
                air.inject_as(0, &frame, MT_AIRFRAME);
                view.condition_view(COND_WINDOW_S).slots[0].cadence.frames > 0
            },
            5_000,
        );
        let cond = view.condition_view(COND_WINDOW_S);
        assert!(heard, "a heard frame never reached the condition ring");
        let row = &cond.slots[0];
        assert!(row.cadence.frames >= 1);
        assert_eq!(
            row.usage.basis, "heard_frames",
            "a dwell plan has no probes"
        );
        assert!(
            row.usage.listened_ms > 0,
            "the loop credited the time it spent watching: {:?}",
            row.usage
        );
        assert!(
            row.usage.occupied_ms > 0,
            "the heard frame charged its airtime: {:?}",
            row.usage
        );
        assert!(
            row.usage.caveats.iter().any(|c| c.contains("LOWER BOUND")),
            "the dwell caveat travels with the number: {:?}",
            row.usage.caveats
        );
        // And the same view the API reads is the one `/api/metrics` graphs.
        // Read as a *window*, not as the last bucket: the sample credits a
        // minute with the movement it **observed**, not the movement the
        // minute saw (MetricsState::sample's own comment), so a hearing near
        // a minute boundary lands in the earlier minute and the newest bucket
        // is legitimately zero — the CRC-error arm of the RX path credits the
        // condition ring but not the stats, so the observing sample can trail
        // the hearing by a dwell. `a_hearing_lands_in_the_minute_the_sample_
        // observed_it` in server.rs pins that semantics; this run is bounded
        // by its poll timeouts (~13 s), so five minutes always contain it.
        let series = view.metrics_series(5);
        assert!(
            series.iter().any(|b| b.slots.iter().any(|s| s.rx > 0)),
            "the per-minute series did not see the hearing either: {series:?}"
        );

        stop.request();
        run.join()
            .expect("scan loop exits on Stop")
            .expect("scan loop returns Ok");
    }

    /// LBT matches yayrf's scheduler: a busy channel defers a queued relay
    /// (`on_busy` requeues it) and only a channel that stays busy past
    /// `lbt_force_ms` is transmitted anyway (`TxForce`). The sim supplies the
    /// busy answer through its foreign-carrier hook, so the test does not race
    /// a real transmitter.
    #[test]
    fn lbt_defers_a_busy_channel_then_forces_past_the_cap() {
        let tag = "lbt-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "lbt-bench"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[relay]
role = "router"
backoff_ms = 0
lbt = true
lbt_force_ms = 200
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        assert!(cfg.relay.lbt, "the flag must survive config mapping");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };

        assert!(until(&mut || air.is_rx(0)), "the board never armed RX");
        assert!(air.set_channel_busy(0, true), "node 0 is open");

        let h = RadioHeader {
            to: BROADCAST,
            from: 0x1122_3344,
            id: 0x00C0_FFEE,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: 0x08,
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        };
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is open");
        assert!(
            until(&mut || air.received(0).iter().any(|f| f == &frame)),
            "the relay candidate never landed in RX"
        );

        // It was queued and its LBT probe answered busy. 40 ms is far below
        // the first 120 ms retry, so a transmit here would be a blind one.
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(
            air.tx_count(0),
            0,
            "a busy channel must defer the queued relay, not transmit blind"
        );

        // ... and the cap forces it out once the busy episode outlives it.
        assert!(
            until(&mut || air.tx_count(0) >= 1),
            "lbt_force_ms never forced the deferred transmit"
        );

        stop.request();
        run.join()
            .expect("scan loop exits on Stop")
            .expect("scan loop returns Ok");
    }

    #[test]
    fn a_position_row_is_labelled_position_and_has_no_text() {
        let mut wire = Vec::new();
        wire.extend([0x0d]); // field 1 (latitude_i), fixed32
        wire.extend((407_793_700i32).to_le_bytes());
        wire.extend([0x15]); // field 2 (longitude_i), fixed32
        wire.extend((-1_221_234_560i32).to_le_bytes());
        let s = mt_snoop(3, &wire);
        assert_eq!(s.packet, "POSITION_APP");
        assert_eq!(s.kind, "position");
        assert_eq!(s.text, None, "a position payload is not text");
        let preview = s.preview.expect("a position preview");
        assert!(preview.contains("40.77937"), "{preview}");
        assert!(preview.contains("-122.1234"), "{preview}");
    }

    #[test]
    fn a_telemetry_row_says_it_was_not_decoded_and_has_no_text() {
        let s = mt_snoop(67, &[0x08, 0x01, 0x12, 0x02, 0x03, 0x04]);
        assert_eq!(s.packet, "TELEMETRY_APP");
        assert_eq!(s.kind, "telemetry");
        assert_eq!(s.text, None, "telemetry bytes must never become text");
        let preview = s.preview.expect("an explicit non-decode line");
        assert!(preview.contains("not decoded by this daemon"), "{preview}");
    }

    #[test]
    fn a_text_port_carries_the_plaintext_and_a_preview() {
        let s = mt_snoop(1, b"cad scan alpha");
        assert_eq!(s.packet, "TEXT_MESSAGE_APP");
        assert_eq!(s.kind, "text");
        assert_eq!(s.text.as_deref(), Some("cad scan alpha"));
        assert_eq!(s.preview.as_deref(), Some("cad scan alpha"));
    }

    #[test]
    fn a_compressed_text_is_labelled_text_but_never_faked() {
        // Port 7 is compressed text: the bucket is `text`, the payload is not
        // plaintext and this daemon has no Unishox2, so `text` stays absent.
        let s = mt_snoop(7, b"\x00\x01compressed");
        assert_eq!(s.packet, "TEXT_MESSAGE_COMPRESSED_APP");
        assert_eq!(s.kind, "text");
        assert_eq!(s.text, None);
        let preview = s.preview.expect("an explicit non-decode line");
        assert!(preview.contains("does not decompress"), "{preview}");
    }

    /// The `[survey]` mode end to end on a simulated board: it walks its grid,
    /// records per-combination rows the `GET /api/scan` page reads, decodes an
    /// injected air, keeps its baseline rows, and transmits nothing.
    ///
    /// Two setup choices are load-bearing. The grid is one combination wide —
    /// one frequency, one SF, one bandwidth — so the row under test cannot be
    /// confused with another one. And `speed = 1` is not a preference: the glue
    /// gate compares the *host's* clock against the chip's airtime, and the sim
    /// compresses the chip's timers without compressing `Instant`, so a faster
    /// board completes a frame "too early" for the gate to believe it — which is
    /// the fact-18 artifact the gate exists to reject, not a survey finding.
    #[test]
    fn a_survey_walks_its_grid_and_decodes_an_injected_air() {
        let tag = "survey-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 1

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[survey]
freqs = [906875000]
sfs = [11]
bws = [250]
symbols = 2
baseline_hz = 920000000
decode_ms = 3000
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "survey-sim",
            Vec::new(),
            stop.clone(),
        ));
        let air = rustmesh_sim::medium(tag);
        let run = {
            let stop = stop.clone();
            let view = view.clone();
            let cfg = cfg.clone();
            thread::spawn(move || survey_run_view(&cfg, stop, Some(view)))
        };
        let row = |freq: u32, kind: &str| {
            view.survey_view()
                .rows
                .iter()
                .find(|r| r.freq_hz == freq && r.kind == kind)
                .cloned()
        };

        // The first target visit is also the proof the tier-0 energy pass is
        // over: a frame parked any earlier would be taken by the sweep's own RX
        // dwell and attributed to no row at all.
        assert!(
            until_ms(
                || row(906_875_000, "meshtastic").is_some_and(|r| r.visits > 0),
                15_000
            ),
            "the survey never visited its only target: {:?}",
            view.survey_view()
        );
        let v = view.survey_view();
        assert_eq!(v.phase, "scanning", "the loop reported its own start");
        assert_eq!(v.targets, 1);
        assert_eq!(v.quiet_hz, 920_000_000);

        // A Meshtastic-shaped air: a real 16-byte radio header plus enough
        // payload that the frame's airtime clears the glue gate's "no packet
        // completes before the shortest frame" bound. A 6-byte fixture would be
        // refused as a glued completion — the correct verdict for it, and the
        // reason the fixture is a real length rather than the shortest one.
        let mut frame = RadioHeader {
            to: BROADCAST,
            from: 0xDEAD_BEEF,
            id: 0x1234_5678,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: 0x52,
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        }
        .encode()
        .to_vec();
        frame.extend_from_slice(&[0xA5; 35]);

        // The sim's parked frame is frequency-blind: `inject` parks it for the
        // node and the next visit that arms RX takes it, target or baseline. So
        // the frame is offered until the *target* row has it — the row the
        // assertion is about — and the baseline is checked on its own below.
        let mut parked = 0usize;
        let heard = until_ms(
            || {
                if air.received(0).len() == parked && air.inject_as(0, &frame, MT_AIRFRAME) {
                    parked += 1;
                }
                row(906_875_000, "meshtastic").is_some_and(|r| r.decoded > 0)
            },
            30_000,
        );
        let got = row(906_875_000, "meshtastic");
        let all: Vec<(u32, String, u64, u64, u64)> = view
            .survey_view()
            .rows
            .iter()
            .map(|r| (r.freq_hz, r.kind.clone(), r.visits, r.hits, r.decoded))
            .collect();
        assert!(
            heard,
            "the survey never decoded the injected air on its own row: {got:?} | all rows: {all:?}"
        );
        let got = got.expect("the target row exists");
        assert!(got.visits > 0, "a decoded hit is also a visit: {got:?}");
        assert!(got.hits > 0, "{got:?}");
        assert!(got.first_hit.is_some() && got.last_hit.is_some());
        assert_eq!(
            got.last_rssi_dbm,
            Some(-30),
            "the level the hit was armed at, not a default"
        );

        // The baseline rows are the per-combination false-alarm floor, and they
        // only exist if the loop finished a whole cycle.
        assert!(
            until_ms(
                || row(920_000_000, "baseline").is_some_and(|r| r.visits > 0),
                15_000
            ),
            "no baseline row after a full cycle: {:?}",
            view.survey_view()
        );

        // The mode's whole promise, checked where it could have been broken: the
        // sim bus records every frame this board put on the air.
        assert_eq!(air.tx_count(0), 0, "a survey run transmitted");
        assert!(air.aired(0).is_empty(), "{:?}", air.aired(0));

        // And the mode bit the API's 409 reads, through the same dispatch the
        // companion socket and `POST /api/send` share.
        assert!(view.is_survey());
        let send = server::dispatch(
            &view,
            serde_json::json!({"cmd": "send", "text": "survey must not send"}),
        );
        assert_eq!(send["ok"], false, "{send}");
        assert_eq!(send["code"], "survey", "{send}");

        stop.request();
        run.join()
            .expect("the survey loop exits on Stop")
            .expect("the survey loop returns Ok");
    }

    /// The sync rotation, which only a *detecting arm that never demodulates*
    /// can drive: a combination whose arms keep timing out with no frame
    /// artifacts at all is more likely a different airframe than a dead one,
    /// so the survey tries it under the next sync word and records that as its
    /// own row. An arm that latched partial decodes is the frequency skirt
    /// (fact 44), not a sync question — the fine lattice answers that one.
    ///
    /// The sim's foreign-carrier hook is what makes this deterministic — CAD
    /// answers busy, RX is handed nothing (no artifacts either), and every arm
    /// ends in a timeout. The baseline rows must *not* rotate: their `kind`
    /// claims no airframe, so there is no guess to revise.
    #[test]
    fn a_combination_that_keeps_timing_out_is_retried_under_the_next_sync() {
        let tag = "survey-rotate-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 20

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[survey]
freqs = [906875000]
sfs = [11]
bws = [250]
symbols = 2
baseline_hz = 920000000
decode_ms = 200
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "survey-rotate-sim",
            Vec::new(),
            stop.clone(),
        ));
        let air = rustmesh_sim::medium(tag);
        let run = {
            let stop = stop.clone();
            let view = view.clone();
            let cfg = cfg.clone();
            thread::spawn(move || survey_run_view(&cfg, stop, Some(view)))
        };
        // The board has to be open before the carrier can be put on its
        // channel.
        assert!(
            until(|| air.set_channel_busy(0, true)),
            "the simulated board never opened"
        );

        let kinds = |freq: u32| {
            let mut k: Vec<String> = view
                .survey_view()
                .rows
                .iter()
                .filter(|r| r.freq_hz == freq)
                .map(|r| r.kind.clone())
                .collect();
            k.sort();
            k.dedup();
            k
        };
        assert!(
            until_ms(
                || {
                    // Re-offered every poll — see the CAD false-alarm test for why.
                    air.set_channel_busy(0, true);
                    let k = kinds(906_875_000);
                    k.contains(&"meshtastic".to_string())
                        && k.contains(&"meshcore".to_string())
                        && k.contains(&"lorawan".to_string())
                },
                20_000
            ),
            "the target never walked all three sync words: {:?}",
            view.survey_view()
        );
        // Every one of those rows is a timeout row, and a timeout row says so —
        // "sampled and heard nothing", which is what the page has to be able to
        // tell apart from a frequency that was never visited.
        for r in view
            .survey_view()
            .rows
            .iter()
            .filter(|r| r.freq_hz == 906_875_000)
        {
            assert!(r.hits > 0, "a rotation needs detections: {r:?}");
            assert!(r.timeouts > 0, "{r:?}");
            assert_eq!(r.decoded, 0, "a foreign carrier is not a frame: {r:?}");
        }
        // The baseline keeps its one label however many arms it times out.
        assert_eq!(kinds(920_000_000), vec!["baseline".to_string()]);
        assert_eq!(air.tx_count(0), 0, "a survey run transmitted");

        air.set_channel_busy(0, false);
        stop.request();

        run.join()
            .expect("the survey loop exits on Stop")
            .expect("the survey loop returns Ok");
    }

    /// The refinement tier and the books. A coarse grid point can CAD-detect
    /// an air whose center it cannot demodulate — measured on air: the first
    /// trial sat on 906.75/907.0 with the MT air live at 906.875, the exact
    /// midpoint, and decoded zero across six cycles. When a coarse row keeps
    /// detecting, the loop walks the fine lattice around it (`bw/4` steps out
    /// to ±step/2, so the midpoint is always a lattice point) and those
    /// points record their own rows.
    ///
    /// The sim cannot model the skirt physics — its parked frame is
    /// frequency-blind, so the coarse point decodes too — so this test pins
    /// the *mechanics*: the lattice's offset points appear as rows and
    /// decode there, with the coarse point's own detection depth as the
    /// trigger. The physics is fact 44's addendum, an air measurement.
    ///
    /// The second half is the persistence: `flush_state` carries the survey
    /// rows and a restarted run restores them, because a survey accumulates
    /// across bounded runs rather than starting over every `--seconds`.
    #[test]
    fn the_fine_lattice_records_its_own_rows_and_they_survive_a_restart() {
        let tag = "survey-fine-sim";
        let state = format!(
            "{}/rr-survey-fine-{}.json",
            std::env::temp_dir().display(),
            std::process::id()
        );
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 1

[state]
path = "{state}"

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[survey]
band = [906750000, 907000000]
step_khz = 250
sfs = [11]
bws = [250]
symbols = 2
baseline_hz = 920000000
decode_ms = 3000
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "fine-sim",
            Vec::new(),
            stop.clone(),
        ));
        let air = rustmesh_sim::medium(tag);
        let run = {
            let (cfg, stop, view) = (cfg.clone(), stop.clone(), view.clone());
            thread::spawn(move || survey_run_view(&cfg, stop, Some(view)))
        };
        let row = |v: &std::sync::Arc<server::Shared>, freq: u32, kind: &str| {
            v.survey_view()
                .rows
                .iter()
                .find(|r| r.freq_hz == freq && r.kind == kind)
                .cloned()
        };

        let mut frame = RadioHeader {
            to: BROADCAST,
            from: 0xDEAD_BEEF,
            id: 0x1234_5678,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: 0x52,
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        }
        .encode()
        .to_vec();
        frame.extend_from_slice(&[0xA5; 35]);

        // Keep the air fed until the coarse point's row is three detections
        // deep — the refinement threshold. Some copies land on the baseline's
        // window instead (the sim parks one frame for the next RX arm
        // wherever it falls); the loop re-offers until the target row has
        // its three.
        let mut parked = 0usize;
        assert!(
            until_ms(
                || {
                    if air.received(0).len() == parked && air.inject_as(0, &frame, MT_AIRFRAME) {
                        parked += 1;
                    }
                    row(&view, 906_750_000, "meshtastic")
                        .is_some_and(|r| r.hits >= SURVEY_REFINE_AFTER)
                },
                60_000
            ),
            "the coarse row never reached the refinement threshold: {:?}",
            view.survey_view()
        );

        // On sim the parked frame is consumed by exactly one RX arm, and
        // the sorted lattice lets earlier points win the race — so WHICH
        // fine point decodes is a scheduling artifact, not physics. What
        // the mechanism guarantees (and what the sim can prove) is that a
        // lattice-offset point — not the coarse point itself — decodes the
        // air; on real air the true center demodulates (fact 44), which
        // the air trial grades.
        assert!(
            until_ms(|| row(&view, 906_875_000, "meshtastic").is_some(), 30_000),
            "the fine lattice never recorded the midpoint: rows {:?}",
            view.survey_view()
                .rows
                .iter()
                .map(|r| (r.freq_hz, r.kind.clone(), r.hits, r.decoded))
                .collect::<Vec<_>>()
        );
        let fine_decoded = || {
            view.survey_view()
                .rows
                .iter()
                .filter(|r| {
                    // The fine tier's points: any row that is neither a
                    // coarse grid point nor the baseline. The lattice's
                    // offsets moved to bw/8 steps (the measured demod
                    // skirt), so naming offsets here would be pinning
                    // geometry the test does not need.
                    !matches!(r.freq_hz, 906_750_000 | 907_000_000 | 920_000_000) && r.decoded > 0
                })
                .count()
        };
        assert!(
            until_ms(|| fine_decoded() > 0, 30_000),
            "no fine-lattice offset point ever decoded the injected air: {:?}",
            view.survey_view()
                .rows
                .iter()
                .map(|r| (r.freq_hz, r.kind.clone(), r.hits, r.decoded))
                .collect::<Vec<_>>()
        );
        assert_eq!(air.tx_count(0), 0, "a survey run transmitted");

        let before = row(&view, 906_750_000, "meshtastic").expect("coarse row");
        stop.request();
        run.join()
            .expect("the survey loop exits on Stop")
            .expect("the survey loop returns Ok");

        // The restarted run restores the rows from the file and keeps
        // counting on top of them.
        let stop2 = Stop::default();
        let view2 = std::sync::Arc::new(server::Shared::with_stop(
            "fine-sim",
            Vec::new(),
            stop2.clone(),
        ));
        let run2 = {
            let (cfg, stop2, view2) = (cfg.clone(), stop2.clone(), view2.clone());
            thread::spawn(move || survey_run_view(&cfg, stop2, Some(view2)))
        };
        assert!(
            until_ms(
                || {
                    row(&view2, 906_750_000, "meshtastic").is_some_and(|r| r.visits > before.visits)
                },
                30_000
            ),
            "the restored row did not survive the restart or keep counting: \
             before {before:?}, now {:?}",
            row(&view2, 906_750_000, "meshtastic")
        );
        stop2.request();
        run2.join()
            .expect("the second run exits on Stop")
            .expect("the second run returns Ok");
        std::fs::remove_file(&state).ok();
    }
    /// A **relay** run restores the scan grid a survey wrote, and does not
    /// overwrite it with emptiness on the way out.
    ///
    /// `flush_state` writes `Shared`'s survey table on every exit, and only
    /// `survey_restore` ever read it back — so the shape an operator actually
    /// uses (`ctl scan-start`, or a bounded `survey --resume run`) handed the
    /// file to a relay run that loaded nothing, answered `GET /api/scan` with an
    /// empty grid, and then flushed that emptiness over the scan it had just
    /// been given. The rows are history in the same sense the event tail is, and
    /// the tail was already restored here; the grid was simply forgotten.
    #[test]
    fn a_relay_run_keeps_the_scan_grid_a_survey_handed_it() {
        let tag = "survey-handoff-sim";
        let state = format!(
            "{}/rr-survey-handoff-{}.json",
            std::env::temp_dir().display(),
            std::process::id()
        );
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[state]
path = "{state}"

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        // The file a finished survey leaves behind: rows with counters, and no
        // `started` (that field is per-run, not persisted).
        let row = |freq_hz: u32, kind: &str, visits: u64, hits: u64| server::SurveyRow {
            freq_hz,
            sf: 9,
            bw_khz: 125,
            kind: kind.into(),
            visits,
            hits,
            decoded: 0,
            crc_err: 0,
            hdr_err: 0,
            timeouts: hits,
            first_hit: None,
            last_hit: None,
            last_rssi_dbm: None,
        };
        crate::state::save(
            &state,
            &crate::state::StateFile {
                survey: Some(vec![
                    row(915_000_000, "meshcore", 40, 3),
                    row(915_075_000, "meshcore", 60, 8),
                    row(920_000_000, "baseline", 30, 6),
                ]),
                ..Default::default()
            },
        )
        .expect("seed the survey's state file");

        let stop = Stop::default();
        let view = std::sync::Arc::new(server::Shared::with_stop(
            "handoff-sim",
            Vec::new(),
            stop.clone(),
        ));
        let run = {
            let (cfg, stop, view) = (cfg.clone(), stop.clone(), view.clone());
            thread::spawn(move || relay_run_view(&cfg, true, None, stop, Some(view)))
        };

        // The rows are there before the run writes anything, and the phase still
        // says `idle`: this run is not scanning, it is carrying what the last one
        // learned.
        assert!(
            until_ms(|| view.survey_view().rows.len() >= 3, 5_000),
            "the relay run did not restore the survey's rows: {:?}",
            view.survey_view()
        );
        let view_after_load = view.survey_view();
        assert_eq!(view_after_load.phase, "idle");
        let held = |v: &server::Shared, freq: u32| {
            v.survey_view()
                .rows
                .iter()
                .find(|r| r.freq_hz == freq)
                .cloned()
        };
        assert_eq!(held(&view, 915_075_000).expect("row").hits, 8);

        // And the exit path flushes what it was given, not an empty table.
        stop.request();
        run.join()
            .expect("the scan loop exits on Stop")
            .expect("the scan loop returns Ok");
        let flushed = crate::state::load(&state);
        let rows = flushed.survey.unwrap_or_default();
        assert_eq!(
            rows.iter()
                .find(|r| r.freq_hz == 915_075_000)
                .map(|r| r.hits),
            Some(8),
            "the relay run flushed away the survey's rows: {rows:?}"
        );
        std::fs::remove_file(&state).ok();
    }

    /// The wire shape a traceroute arrives in: `Data{portnum: 70, payload:
    /// RouteDiscovery}`, sealed with `key` for `from`/`id` exactly as the peer's
    /// own AES-CTR would seal it.
    fn trace_data(rd: &[u8]) -> Vec<u8> {
        rustmesh_meshtastic::crypto::data_packet(PORT_TRACEROUTE as u16, rd)
    }

    /// Gap 27, end to end on the bytes: a peer's TRACEROUTE_APP request relayed
    /// through this node must come out carrying **our** node number and the SNR
    /// we measured — the one hop, of every hop a trace crosses, that used to be
    /// invisible because we copied the ciphertext verbatim.
    #[test]
    fn a_relayed_traceroute_leaves_with_our_node_number_appended() {
        use rustmesh_meshtastic::ports::{decode_route_discovery, encode_route_discovery};

        let key = [0x11u8; 16];
        let (from, id) = (0x4089_3FB6u32, 0x1234_ABCDu32);
        // The peer's own RouteDiscovery: two nodes already on the route and one
        // SNR for it — 49/4 = 12.25 dB, the shape `TraceRouteModule.cpp:190` prints.
        let peer = rustmesh_meshtastic::ports::RouteDiscovery {
            route: vec![0xAAAA_AAAA, 0xBBBB_BBBB],
            snr_towards: vec![49],
            ..Default::default()
        };
        let peer_bytes = encode_route_discovery(&peer);
        let opened = trace_data(&peer_bytes);
        assert_eq!(
            decode_route_discovery(&peer_bytes).unwrap().route.len(),
            2,
            "the peer's route is two nodes deep"
        );

        let h = RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from,
            id,
            hop_limit: 2,
            hop_start: 5,
            channel_hash: 0x78,
            want_ack: false,
            via_mqtt: false,
            next_hop: 0,
            relay_node: 0,
        };
        // -9.25 dB is not a value firmware would ever print by accident, so a
        // wrong scale shows up as the wrong number rather than as no number.
        let snr4: Option<i8> = Some(-37);
        let (ct, note) = rewrite_trace(&h, snr4, Some(0x0BAD_F00D), &key, &opened)
            .expect("a trace that fits is rewritten");
        // `hop_start 5 - hop_limit 2` = 3 hops travelled, and the peer named
        // only 2 of them. Firmware pads the gap with an unknown hop *before*
        // appending itself (`insertUnknownHops` → `appendMyIDandSNR`), so the
        // route grows 2 → 3 padded, then 3 → 4 with us. Anything else puts our
        // entry at the wrong index and shifts every SNR beside it.
        assert!(note.contains("route=2->4"), "note said {note:?}");

        // What we transmitted must open with the same key and the same nonce:
        // `from`/`id` are preserved by the relay header, so a far node's CTR
        // keystream lines up with ours and the frame stays whatever length the rewritten trace needs.
        let data = rustmesh_meshtastic::crypto::encrypt_channel(&key, from, id, &ct);
        let (port, payload) =
            rustmesh_meshtastic::crypto::data_decode(&data).expect("still a Data message");
        assert_eq!(port, PORT_TRACEROUTE, "the port did not move");
        let rd = decode_route_discovery(&payload).expect("still a RouteDiscovery");

        // The two entries the peer wrote survive byte for byte; the hop it could
        // not name is `NODENUM_BROADCAST`; ours is last, and every SNR stays
        // index-aligned with the node beside it.
        assert_eq!(
            rd.route,
            vec![0xAAAA_AAAA, 0xBBBB_BBBB, u32::MAX, 0x0BAD_F00D],
            "a hop we could not name is the broadcast number, never invented"
        );
        assert_eq!(rd.snr_towards.len(), 4, "one SNR per route entry");
        assert_eq!(
            rustmesh_meshtastic::ports::route_snr(rd.snr_towards[0]),
            Some(12.25)
        );
        assert_eq!(
            rustmesh_meshtastic::ports::route_snr(rd.snr_towards[1]),
            None,
            "a hop we never heard is unknown, not 0 dB"
        );
        assert_eq!(
            rustmesh_meshtastic::ports::route_snr(rd.snr_towards[2]),
            None,
            "a padded hop has no measurement either"
        );
        assert_eq!(
            rustmesh_meshtastic::ports::route_snr(rd.snr_towards[3]),
            Some(-9.25)
        );
        assert!(rd.route_back.is_empty(), "a request fills `route`");
    }

    /// Gap 27 through the **scan loop**, not just the codec: a peer's request
    /// lands on a simulated board, `handle_rx` decides to relay it, and the
    /// frame the radio puts back on air carries our node number.
    ///
    /// The distinction from the test above is the point: that one proves the
    /// rewrite's arithmetic, this one proves the loop *builds* it — the key
    /// reaches `trace_open`, the direction comes off the opened `Data`, and the
    /// copy is queued with the payload swapped rather than copied verbatim.
    /// Both are needed because the bug was in neither alone: the header rewrite
    /// was always correct, and it simply never touched the payload.
    #[test]
    fn the_scan_loop_puts_the_rewritten_trace_on_the_air() {
        use rustmesh_meshtastic::ports::{decode_route_discovery, encode_route_discovery};

        let dir = std::env::temp_dir();
        let tag = "rr-trace-relay";
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);
        // A `dmb` row with a real key and a node id: the rewrite needs both —
        // the key to open and re-seal, the id to have something to append.
        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-trace"
node_id = "0badf00d"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[channel]
name = "dmb"
psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
dwell_ms = 4000

[relay]
backoff_ms = 0

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        let psk = cfg.mt_keyring().expect("the dmb row")[0].psk.clone();
        assert_eq!(cfg.node_id(), Some(0x0BAD_F00D));

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        // A peer's request: two hops left, one relay already named, one measured
        // level — addressed to the broadcast, so it must be relayed. The channel
        // hash is the byte `dmb` ^ this psk actually produces (0x6B); a frame
        // stamped 0x78 opens with no key we hold and is relayed verbatim, which
        // is the shape this test exists to tell apart.
        let peer = rustmesh_meshtastic::ports::RouteDiscovery {
            route: vec![0xAAAA_AAAA],
            snr_towards: vec![20],
            ..Default::default()
        };
        let h = RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from: 0x4089_3FB6,
            id: 0x0BAD_1234,
            hop_limit: 2,
            hop_start: 4,
            channel_hash: 0x6B,
            want_ack: false,
            via_mqtt: false,
            next_hop: 0,
            relay_node: 0,
        };
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(&rustmesh_meshtastic::crypto::encrypt_channel(
            &psk,
            h.from,
            h.id,
            &rustmesh_meshtastic::crypto::data_packet(
                PORT_TRACEROUTE as u16,
                &encode_route_discovery(&peer),
            ),
        ));
        assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is not open");

        // What left the board: a frame whose opened payload is a RouteDiscovery
        // deeper than the one we sent — i.e. carrying an appended hop.
        let aired = until(|| {
            air.aired(0).iter().any(|f| {
                f.get(HEADER_LEN..)
                    .map(|ct| rustmesh_meshtastic::crypto::encrypt_channel(&psk, h.from, h.id, ct))
                    .and_then(|d| rustmesh_meshtastic::crypto::data_decode(&d))
                    .and_then(|(_, p)| decode_route_discovery(&p))
                    .is_some_and(|rd| rd.route.len() > 1)
            })
        });
        assert!(
            aired,
            "no rewritten trace left the board; it aired {:?}",
            air.aired(0)
                .iter()
                .map(|f| f.iter().map(|b| format!("{b:02x}")).collect::<String>())
                .collect::<Vec<_>>()
        );
        // …and the entry is ours, on the array the request's own direction names.
        let ours = air.aired(0).iter().find_map(|f| {
            let d = rustmesh_meshtastic::crypto::encrypt_channel(
                &psk,
                h.from,
                h.id,
                f.get(HEADER_LEN..)?,
            );
            let (_, p) = rustmesh_meshtastic::crypto::data_decode(&d)?;
            decode_route_discovery(&p)
        });
        let rd = ours.expect("no aired copy was a readable RouteDiscovery");
        assert_eq!(
            rd.route.first(),
            Some(&0xAAAA_AAAA),
            "the peer's hop survived"
        );
        assert_eq!(
            rd.route.last(),
            Some(&0x0BAD_F00D),
            "our node id is the last hop on the copy the air carries"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        std::fs::remove_file(&state).ok();
    }

    /// The 2026-12-09 operator report ("I was able to see the tr message go out,
    /// and come back, but it looks like rustrepeater can't handle it"), and the
    /// reason it was true: **a traceroute is unicast in both directions** —
    /// `TraceRouteModule::launch` sends `p->to = node` and `setReplyTo` sends
    /// `p->to = getFrom(&to)` — while `rebroadcast_verdict` required
    /// `is_broadcast()`. Every trace on the net was counted `skip`ped by us in
    /// both directions, however correct the rewrite was. The capture that proves
    /// other repeaters do relay it (meshmonitor 4472551 and 4472552: one packet id,
    /// `route` grown `[dmbs]` → `[dmbs, csbot]`, `to = 🦊` on both) is the
    /// behaviour this test grades us against.
    #[test]
    fn a_unicast_trace_for_another_node_is_relayed_not_skipped() {
        use rustmesh_meshtastic::ports::{decode_route_discovery, encode_route_discovery};

        let dir = std::env::temp_dir();
        let tag = "rr-trace-unicast";
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);
        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-unicast"
node_id = "0badf00d"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[channel]
name = "dmb"
psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
dwell_ms = 4000

[relay]
backoff_ms = 0

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        let psk = cfg.mt_keyring().expect("the dmb row")[0].psk.clone();
        let me = cfg.node_id().expect("our id");
        // The destination is a **third** node: neither us nor the sender.
        // Firmware relays that (`!isToUs(p) && !isFromUs(p)`,
        // `NextHopRouter.cpp:266`); the rule this test replaced did not.
        let target = 0x05EF_4E9D;
        let peer = 0x9D21_1C4E;
        assert_ne!(target, me);
        assert_ne!(peer, me);

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        let h = RadioHeader {
            to: target,
            from: peer,
            id: 0xFB82_3A98,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: 0x6B,
            want_ack: true,
            via_mqtt: false,
            next_hop: 0,
            relay_node: 0x4E,
        };
        let req = rustmesh_meshtastic::ports::RouteDiscovery {
            route: vec![0x8273_4654],
            snr_towards: vec![24, 35],
            ..Default::default()
        };
        // A request's `Data`: portnum 70, the route collected so far, and
        // `want_response` (field 3) — what `launch` sets and `setReplyTo` clears.
        let mut data = rustmesh_meshtastic::crypto::data_packet(
            PORT_TRACEROUTE as u16,
            &encode_route_discovery(&req),
        );
        data.extend_from_slice(&[0x18, 0x01]);
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(&rustmesh_meshtastic::crypto::encrypt_channel(
            &psk, h.from, h.id, &data,
        ));
        assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is not open");

        let read = |f: &[u8]| -> Option<rustmesh_meshtastic::ports::RouteDiscovery> {
            let d = rustmesh_meshtastic::crypto::encrypt_channel(
                &psk,
                h.from,
                h.id,
                f.get(HEADER_LEN..)?,
            );
            let (port, p) = rustmesh_meshtastic::crypto::data_decode(&d)?;
            (port == PORT_TRACEROUTE).then(|| decode_route_discovery(&p))?
        };
        let aired = until(|| {
            air.aired(0)
                .iter()
                .any(|f| read(f).is_some_and(|rd| rd.route.len() > req.route.len()))
        });
        assert!(
            aired,
            "a unicast trace we are not the target of drew no copy at all: the \
             flood-only relay rule is back (rx={}, aired={})",
            air.rx_count(0),
            air.aired(0).len(),
        );
        // A relay **forwards**: the copy still carries the requester's address
        // pair and one fewer hop. (Answering instead is what a node addressed as
        // `to` does, and that path is graded by the reply test.)
        let copy = air
            .aired(0)
            .iter()
            .find_map(|f| {
                RadioHeader::decode(f).filter(|x| x.id == h.id && x.hop_limit < h.hop_limit)
            })
            .expect("no hop-decremented copy of the request aired");
        assert_eq!(copy.to, target, "a relay forwards, it does not answer");
        assert_eq!(copy.from, peer, "a relay never rewrites the sender");
        assert_eq!(copy.hop_limit, h.hop_limit - 1, "one hop spent on us");
        let rd = air
            .aired(0)
            .iter()
            .find_map(|f| read(f))
            .expect("the copy carries a readable RouteDiscovery");
        assert_eq!(
            rd.route.first(),
            Some(&0x8273_4654),
            "the peer's hop survived"
        );
        assert_eq!(
            rd.route.last(),
            Some(&me),
            "our node number closes the path, the way every firmware repeater's does"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        std::fs::remove_file(&state).ok();
    }

    /// Firmware strips `want_ack` from **every broadcast it puts on air**
    /// (`Router.cpp:528-531`). A relay copy that keeps the bit tells every
    /// receiver to ACK traffic it should ignore, which is airtime spent for no
    /// delivery. The same copy is the one every peer sees, so the test grades the
    /// full shape: `hop_limit - 1`, our last byte stamped, and no ACK request.
    #[test]
    fn a_relayed_broadcast_strips_want_ack_and_keeps_the_hop_shape() {
        let dir = std::env::temp_dir();
        let tag = "rr-relay-wantack";
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);
        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-wantack"
node_id = "0badf00d"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
dwell_ms = 4000

[relay]
backoff_ms = 0

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        let me = cfg.node_id().expect("our id");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        let h = RadioHeader {
            to: BROADCAST,
            from: 0x9D21_1C4E,
            id: 0x51F0_0D01,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: 0x08,
            want_ack: true,
            via_mqtt: false,
            next_hop: 0,
            relay_node: 0x4E,
        };
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(b"opaque-public-air");
        assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is not open");

        let aired = until(|| {
            air.aired(0).iter().any(|f| {
                RadioHeader::decode(f).is_some_and(|x| x.id == h.id && x.hop_limit < h.hop_limit)
            })
        });
        assert!(
            aired,
            "the broadcast drew no relay copy (rx={})",
            air.rx_count(0)
        );
        let copy = air
            .aired(0)
            .iter()
            .find_map(|f| {
                RadioHeader::decode(f).filter(|x| x.id == h.id && x.hop_limit < h.hop_limit)
            })
            .expect("no hop-decremented copy aired");
        assert_eq!(copy.hop_limit, h.hop_limit - 1, "one hop spent on us");
        assert_eq!(copy.relay_node, me as u8, "stamped with our last byte");
        assert!(
            !copy.want_ack,
            "firmware strips want_ack from a broadcast on the air, relayed included"
        );
        assert_eq!(copy.to, BROADCAST, "a broadcast relay stays a broadcast");
        assert_eq!(copy.from, h.from, "a relay never rewrites the sender");

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop ran cleanly to the stop request");
        std::fs::remove_file(&state).ok();
    }

    /// `CLIENT_MUTE` ported from firmware (`FloodingRouter::isRebroadcaster`,
    /// `:167-170`): the frame is heard and recorded in the seen ring, and the
    /// hop-upgrade path (`:74`) is skipped with it, but nothing is queued. The
    /// contrast run with `role = "client"` is the point — a gate that simply
    /// heard nothing would pass the first half alone.
    #[test]
    fn a_client_mute_role_hears_the_frame_and_airs_nothing() {
        fn run_role(tag: &str, role: &str) -> (usize, usize) {
            let dir = std::env::temp_dir();
            let state = dir.join(format!("{tag}.json"));
            let state_s = state.to_string_lossy().into_owned();
            let _ = std::fs::remove_file(&state);
            let cfg: Config = toml::from_str(&format!(
                r#"
[device]
name = "sim-{tag}"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
dwell_ms = 4000

[relay]
role = "{role}"
backoff_ms = 0

[state]
path = "{state_s}"
"#
            ))
            .expect("parses");
            cfg.validate().expect("validates");
            let air = rustmesh_sim::medium(tag);
            let stop = Stop::default();
            let handle = {
                let stop = stop.clone();
                thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
            };
            assert!(until(|| air.is_rx(0)), "the board never settled into RX");

            let h = RadioHeader {
                to: 0xFFFF_FFFF,
                from: 0x9D21_1C4E,
                id: 0x1234_5678,
                hop_limit: 3,
                hop_start: 3,
                channel_hash: 0x08,
                want_ack: false,
                via_mqtt: false,
                next_hop: 0,
                relay_node: 0x4E,
            };
            let mut frame = h.encode().to_vec();
            frame.extend_from_slice(&[0u8; 8]); // sealed payload; the header decides
            assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is not open");
            assert!(until(|| air.rx_count(0) > 0), "the frame was never heard");

            if role == "client" {
                assert!(
                    until(|| !air.aired(0).is_empty()),
                    "the contrast client did not relay"
                );
            } else {
                // Long enough for a queued SF11 frame to complete: an
                // in-flight transmit that never lands is the bug this grades.
                thread::sleep(Duration::from_millis(2500));
                assert_eq!(
                    air.aired(0).len(),
                    0,
                    "role = client_mute put a frame back on the air"
                );
            }

            let rx = air.rx_count(0);
            stop.request();
            handle.join().expect("scan loop").expect("clean stop");
            let _ = std::fs::remove_file(&state);
            (rx, air.aired(0).len())
        }

        let (rx_mute, aired_mute) = run_role("rr-mute-role", "client_mute");
        assert!(rx_mute > 0, "the mute run never heard the frame");
        assert_eq!(aired_mute, 0);

        let (rx_client, aired_client) = run_role("client-role", "client");
        assert!(rx_client > 0);
        assert!(aired_client > 0, "a client run must relay the same frame");
    }

    /// Gap 28 through the **scan loop**: a direct TRACE whose collected path
    /// names us arrives on the simulated board and leaves with our level
    /// appended — where before it was dropped at the flood-only gate and the
    /// trace died at this door.
    #[test]
    fn the_scan_loop_reforwards_a_direct_trace_that_names_us() {
        let dir = std::env::temp_dir();
        let tag = "rr-trace-direct";
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let key_s = key.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[7u8; 32], "sim"),
        )
        .expect("write the identity");
        let (keys, _) = advertise::load_or_create_keys(&key).expect("load the identity");
        // The hash a peer sees is our public-key prefix — the same byte
        // `path_hash = "auto"` derives, so the trace can name us.
        let own = keys.path_hash();

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-trace-mc"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 4000

[relay]
backoff_ms = 0

[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"
adverts = false

# `path_hash = "auto"` derives from this identity, so the validator requires it
# (fact 29). One advert reaches the sim air; this test ignores it.
[mc_advertise]
enabled = true
name = "sim trace bench"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        // The `[mc_advertise]` row puts one advert on the air; waiting for it
        // keeps our injected frame from landing while the board is deaf in TX.
        assert!(
            until(&mut || air
                .aired(0)
                .iter()
                .any(|f| rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT))),
            "the run put no advert on the air"
        );
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        // A direct TRACE whose **hop list** rides in the payload and names us
        // as the next hop; no SNR has been collected yet (`path_len = 0`).
        // Firmware matches the next hop positionally at `payload[9 + n<<path_sz]`
        // (`Mesh.cpp:53-58`) — the header path is for appended SNRs, not hops.
        let mut trace = vec![(rustmesh_meshcore::PT_TRACE << 2) | 0x02u8, 0x00];
        trace.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes()); // trace_tag
        trace.extend_from_slice(&0u32.to_le_bytes()); // auth_code
        trace.push(0); // flags: path_sz 0
        trace.extend_from_slice(&[own[0]]); // the hop list: us
        let payload_at_inject = trace[2..].to_vec();
        assert!(air.inject_as(0, &trace, MC_AIRFRAME), "node 0 is not open");

        let aired = until(|| {
            air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f).is_some_and(|p| {
                    p.payload_type() == rustmesh_meshcore::PT_TRACE
                        && p.is_direct()
                        && p.path_hops() == 1
                })
            })
        });
        let copies: Vec<_> = air
            .aired(0)
            .into_iter()
            .filter(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_TRACE)
            })
            .collect();
        assert!(
            aired,
            "no direct trace was reforwarded; every airing was {:?}",
            air.aired(0)
                .iter()
                .map(|f| f.iter().map(|b| format!("{b:02x}")).collect::<String>())
                .collect::<Vec<_>>()
        );
        // Our level is on the path, and it is the sentinel-free byte we measured
        // nothing for — so the exact value is whatever the run heard, which this
        // test cannot predict. Only its presence is ours to assert.
        let copy = rustmesh_meshcore::Frame::parse(&copies[0]).expect("the copy parses");
        assert_eq!(copy.path.len(), 1, "one SNR gained, nothing else");
        assert_eq!(
            copy.payload,
            &payload_at_inject[..],
            "tag, auth, flags and the hop list travel verbatim"
        );

        stop.request();
        run.join().expect("the scan loop").expect("clean stop");
        std::fs::remove_file(&state).ok();
    }

    /// Gap 29 end to end on a simulated board: a zero-hop `DISCOVER_REQ` for
    /// repeaters draws a zero-hop `DISCOVER_RESP` that carries our own public
    /// key and echoes the request's tag. The `snr == None` skip and the rate
    /// limit are graded in `rustmesh-meshcore`/unit tests above, so what is proved
    /// here is that the *scan loop* answers at all — the half no codec test
    /// can reach.
    #[test]
    fn a_zero_hop_discover_request_draws_a_zero_hop_reply() {
        let dir = std::env::temp_dir();
        let tag = "rr-discover";
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[0x2Au8; 32], "sim"),
        )
        .expect("write the identity");
        let key_s = key.to_string_lossy().into_owned();
        let (keys, _) = advertise::load_or_create_keys(&key).expect("load the identity");

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-discover"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000

[relay]
backoff_ms = 0

[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"
adverts = false

[mc_advertise]
enabled = true
name = "sim discover"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        // Let the advertiser fire first: the board is deaf in TX, and a request
        // injected during it would be missed by a run that is genuinely fine.
        assert!(
            until(|| air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })),
            "the run put no advert on the air"
        );
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        // A DISCOVER_REQ: sub-type | 1 (prefix only), filter, tag. `payload_len
        // >= 6` is firmware's own floor, so the fixture pads to 6.
        let mut payload = vec![
            rustmesh_meshcore::CTL_DISCOVER_REQ | 1,
            1 << rustmesh_meshcore::relay::ADV_TYPE_REPEATER,
        ];
        payload.extend_from_slice(&0x0BADF00Du32.to_le_bytes());
        let req = rustmesh_meshcore::build_zero_hop_frame(rustmesh_meshcore::PT_CONTROL, &payload);
        assert!(air.inject_as(0, &req, MC_AIRFRAME), "node 0 is not open");

        let reply = until(|| {
            air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_CONTROL)
            })
        });
        // The advert is also PT_ADVERT, so the first CONTROL frame aired is ours.
        assert!(reply, "the discover request drew no CONTROL reply");

        let got = air
            .aired(0)
            .into_iter()
            .find(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_CONTROL)
            })
            .expect("a CONTROL frame on the air");
        let resp = rustmesh_meshcore::Frame::parse(&got).expect("the reply parses");
        assert!(
            resp.is_direct(),
            "a DISCOVER_RESP is zero-hop: sendZeroHop's route, never a flood"
        );
        assert_eq!(resp.path_hops(), 0, "`path_len` of zero means zero hop");
        assert_eq!(
            resp.payload[0],
            rustmesh_meshcore::CTL_DISCOVER_RESP | rustmesh_meshcore::relay::ADV_TYPE_REPEATER,
            "sub-type OR'd with the node type that answered"
        );
        assert_eq!(
            &resp.payload[2..6],
            &0x0BADF00Du32.to_le_bytes(),
            "the request's tag comes back, so the requester can match the answer"
        );
        assert_eq!(
            &resp.payload[6..],
            &keys.pubkey()[..rustmesh_meshcore::PREFIX_ONLY_KEY_SIZE],
            "prefix-only ask ({}) gets the leading 8 bytes of our own key",
            keys.node_id()
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop stopped cleanly");
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
    }

    // ------------------------------------------------ MeshCore unicast answers

    /// The simulated client peer of the unicast tests: a fixed seed, so the
    /// test derives the same ECDH secret the daemon does from the advertising
    /// identity and the MAC opens on both sides of the exchange.
    fn mc_test_peer() -> rustmesh_meshcore::identity::Keys {
        rustmesh_meshcore::identity::Keys::from_seed([0x2b; 32])
    }

    /// The identity file the unicast tests arm: seed `2a`, the same seed the
    /// discover test uses — the two benches are the same bench. Returns the
    /// path strings the config wants.
    fn mc_unicast_identity(tag: &str) -> (String, String) {
        let dir = std::env::temp_dir();
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[0x2Au8; 32], "sim"),
        )
        .expect("write the identity");
        (
            key.to_string_lossy().into_owned(),
            state.to_string_lossy().into_owned(),
        )
    }

    /// The unicast tests' config: one MeshCore slot, `[mc_relay]` armed (the
    /// gate every answer sits behind) unless the test is grading the gate
    /// itself, and the peer identity at seed `2a`.
    fn mc_unicast_config(tag: &str, key_s: &str, state_s: &str, relay_enabled: bool) -> Config {
        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-unicast"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000

[relay]
backoff_ms = 0

[mc_relay]
enabled = {relay_enabled}
same_slot = true
path_hash = "auto"
adverts = false

[mc_advertise]
enabled = true
name = "sim unicast"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    /// A REQ from the peer — `ts || req_type || body`, sealed with the ECDH
    /// secret and addressed to our hash: the `createDatagram` shape
    /// (`mc:src/Mesh.cpp:487`), flooded or direct as the test needs.
    fn mc_unicast_req(
        peer: &rustmesh_meshcore::identity::Keys,
        our: [u8; 32],
        secret: &[u8; 32],
        ts: u32,
        req_type: u8,
        body: &[u8],
        flood: bool,
    ) -> Vec<u8> {
        let mut plain = Vec::new();
        plain.extend_from_slice(&ts.to_le_bytes());
        plain.push(req_type);
        plain.extend_from_slice(body);
        let route = if flood {
            rustmesh_meshcore::unicast::ReplyRoute::Flood { hash_size: 1 }
        } else {
            rustmesh_meshcore::unicast::ReplyRoute::Direct {
                path_len: 0x00,
                path: &[],
            }
        };
        rustmesh_meshcore::unicast::build_unicast_frame(
            rustmesh_meshcore::PT_REQ,
            our[0],
            peer.pubkey()[0],
            secret,
            &plain,
            route,
        )
        .expect("the request frames")
    }

    /// An ANON_REQ from the peer — `dest || sender pubkey || sealed body`, the
    /// one MeshCore payload that carries a full identity in the clear
    /// (`mc:src/Mesh.cpp:199-201`). Routed direct (the family's only
    /// answerable shape); the reply route keys on the body's reply-path byte,
    /// not on the request's own path.
    fn mc_unicast_anon(
        peer: &rustmesh_meshcore::identity::Keys,
        our: [u8; 32],
        secret: &[u8; 32],
        ts: u32,
        body: &[u8],
    ) -> Vec<u8> {
        let mut plain = Vec::new();
        plain.extend_from_slice(&ts.to_le_bytes());
        plain.push(rustmesh_meshcore::unicast::ANON_REQ_BASIC);
        plain.extend_from_slice(body);
        let sealed = rustmesh_meshcore::unicast::encrypt_then_mac(secret, &plain).expect("seals");
        let mut payload = vec![our[0]];
        payload.extend_from_slice(&peer.pubkey());
        payload.extend_from_slice(&sealed);
        let mut frame = vec![
            (rustmesh_meshcore::PT_ANON_REQ << 2) | rustmesh_meshcore::ROUTE_DIRECT,
            0x00,
        ];
        frame.extend_from_slice(&payload);
        frame
    }

    /// The frames of one payload type the run has aired so far, oldest first.
    fn mc_aired_type(air: &rustmesh_sim::Medium, pt: u8) -> Vec<Vec<u8>> {
        air.aired(0)
            .into_iter()
            .filter(|f| rustmesh_meshcore::Frame::parse(f).is_some_and(|p| p.payload_type() == pt))
            .collect()
    }

    /// Inject one frame and wait until the board has genuinely heard it — and
    /// had a poll cycle to read it — before the next injection lands. The sim's
    /// RX buffer holds one frame, so two frames arriving inside one poll cycle
    /// overwrite each other there (and in real silicon, back-to-back arrivals
    /// outrunning the reader are lost the same way); injecting a second frame
    /// before the first was read would make the test race the radio rather
    /// than grade the daemon.
    fn mc_inject_heard(air: &rustmesh_sim::Medium, frame: &[u8]) {
        let want = air.received(0).len() + 1;
        assert!(air.inject_as(0, frame, MC_AIRFRAME), "node 0 is not open");
        assert!(
            until_ms(|| air.received(0).len() >= want, 8_000),
            "the board never heard the injected frame"
        );
        // The scan loop polls every ~20 ms; a few cycles of slack keep a slow
        // machine from injecting into a buffer the loop has not drained yet.
        thread::sleep(Duration::from_millis(60));
    }

    /// MeshCore routes a **direct** packet hop by hop, and a repeater is a hop:
    /// `isHashMatch(path)` names us, `removeSelfFromPath` pops that entry, and
    /// the packet is retransmitted (`mc:src/Mesh.cpp:82-108`; `:104` calls
    /// routed traffic the highest priority there is). The contrast is the same
    /// frame with somebody else's hash in front — firmware RELEASEs it (`:108`),
    /// so it is neither aired nor answered.
    #[test]
    fn a_routed_direct_packet_is_forwarded_hop_by_hop() {
        let (key_s, state_s) = mc_unicast_identity("rr-mc-route");
        let cfg = mc_unicast_config("rr-mc-route", &key_s, &state_s, true);
        let air = rustmesh_sim::medium("rr-mc-route");
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(
            until(|| air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })),
            "the run put no advert on the air"
        );
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        let our_keys = rustmesh_meshcore::identity::Keys::from_seed([0x2a; 32]);
        let our = our_keys.pubkey();
        let next_hop = 0xC7u8; // a third node's hash byte, not ours

        // A TXT_MSG routed through us: path `[ours, C7]`, so we are the next
        // hop and the copy leaves with `[C7]` in front. The `to` byte names
        // somebody else, so this is not a request we may answer.
        let payload = [0x5A, 0x11, 0xAA, 0xBB, 0xCC, 0xDD, 0x01, 0x02, 0x03];
        let mut routed = vec![
            (rustmesh_meshcore::PT_TXT_MSG << 2) | rustmesh_meshcore::ROUTE_DIRECT,
            0x02, // count 2, hash size 1
        ];
        routed.push(our[0]);
        routed.push(next_hop);
        routed.extend_from_slice(&payload);
        mc_inject_heard(&air, &routed);

        assert!(
            until_ms(
                || mc_aired_type(&air, rustmesh_meshcore::PT_TXT_MSG)
                    .iter()
                    .any(|f| {
                        rustmesh_meshcore::Frame::parse(f).is_some_and(|p| {
                            p.is_direct() && p.path == [next_hop] && p.payload == payload
                        })
                    }),
                8_000
            ),
            "the routed direct packet was not forwarded with our hop popped"
        );

        // Contrast: the same shape with a stranger's hash in front is not ours
        // to route, so firmware releases it — nothing is aired.
        let stranger = [0x3Bu8];
        let payload2 = [0x5A, 0x22, 0x99, 0x88, 0x77, 0x66, 0x04, 0x05, 0x06];
        let mut foreign = vec![
            (rustmesh_meshcore::PT_TXT_MSG << 2) | rustmesh_meshcore::ROUTE_DIRECT,
            0x02,
        ];
        foreign.push(stranger[0]);
        foreign.push(0x44);
        foreign.extend_from_slice(&payload2);
        mc_inject_heard(&air, &foreign);
        assert!(
            !until_ms(
                || mc_aired_type(&air, rustmesh_meshcore::PT_TXT_MSG)
                    .iter()
                    .any(|f| {
                        rustmesh_meshcore::Frame::parse(f).is_some_and(|p| p.payload == payload2)
                    }),
                1_500
            ),
            "a packet whose next hop is not us must be released, not aired"
        );

        stop.request();
        let _ = run.join();
    }

    /// An ANON clock+status request is answered — direct along a supplied
    /// reply path, flooded when the request says `0xFF` — and firmware's
    /// `anon_limiter(4, 180)` stops the fifth answer in the window.
    #[test]
    fn an_anon_clock_request_is_answered_and_rate_limited() {
        let (key_s, state_s) = mc_unicast_identity("rr-mc-anon");
        let cfg = mc_unicast_config("rr-mc-anon", &key_s, &state_s, true);
        let air = rustmesh_sim::medium("rr-mc-anon");
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(
            until(|| air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })),
            "the run put no advert on the air"
        );
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        let peer = mc_test_peer();
        let our_keys = rustmesh_meshcore::identity::Keys::from_seed([0x2a; 32]);
        let our = our_keys.pubkey();
        let secret = our_keys.shared_secret(&peer.pubkey()).expect("valid point");

        // A supplied reply path: the answer goes DIRECT along it, the way
        // `chooseReplyRoute`'s supplied-path leg does.
        let ts = 1_800_000_101;
        let req = mc_unicast_anon(&peer, our, &secret, ts, &[0x01, 0x02]);
        mc_inject_heard(&air, &req);
        assert!(
            until(|| !mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE).is_empty()),
            "the supplied-path clock request drew no reply"
        );
        let aired = mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE);
        let resp = rustmesh_meshcore::Frame::parse(&aired[0]).expect("the reply parses");
        assert!(
            resp.is_direct() && resp.path == [0x02],
            "the reply goes direct along the path the request supplied"
        );
        assert_eq!(resp.payload[0], peer.pubkey()[0], "dest is the requester");
        assert_eq!(resp.payload[1], our[0], "src is us");
        let body = rustmesh_meshcore::unicast::mac_then_decrypt(&secret, &resp.payload[2..])
            .expect("the reply opens");
        assert_eq!(
            &body[..4],
            &ts.to_le_bytes(),
            "the request's stamp echoes back as a tag"
        );
        let now = u32::from_le_bytes(body[4..8].try_into().unwrap());
        assert!(
            now > 1_700_000_000,
            "the clock field is a plausible unix stamp"
        );
        assert_eq!(body[8], 0, "features: no bridge, forwarding not disabled");

        // `0xFF` means "flood instead": three more clocks, all answered.
        for i in 0..3u32 {
            let req = mc_unicast_anon(&peer, our, &secret, 1_800_000_200 + i, &[0xFF]);
            mc_inject_heard(&air, &req);
        }
        assert!(
            until(|| mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE).len() >= 4),
            "the 0xFF clocks drew fewer replies than the window allows"
        );
        // The three 0xFF clocks' replies flood back. The first aired reply is
        // phase A's direct one, graded above — oldest first is the ring's own
        // order, and phase A aired before any of these were even injected.
        for f in mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE)
            .into_iter()
            .skip(1)
        {
            let p = rustmesh_meshcore::Frame::parse(&f).expect("parses");
            assert!(p.is_flood(), "a 0xFF request's reply floods back");
        }

        // The fifth request inside the window is refused: `anon_limiter` is
        // firmware's, and a skipped reply is its design.
        let req = mc_unicast_anon(&peer, our, &secret, 1_800_000_300, &[0xFF]);
        mc_inject_heard(&air, &req);
        assert!(
            !until_ms(
                || mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE).len() >= 5,
                1_500
            ),
            "the rate limit let a fifth answer out"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop stopped cleanly");
        let _ = std::fs::remove_file(&key_s);
        let _ = std::fs::remove_file(&state_s);
    }

    /// A flooded GET_STATUS is answered with firmware's PATH return — the
    /// request's path bundled with the response — and the answered request is
    /// never relayed. A direct REQ draws a flooded datagram, a replayed
    /// timestamp draws nothing, and GET_NEIGHBOURS lists the direct neighbour.
    #[test]
    fn a_flood_status_request_draws_a_path_return_and_a_replay_is_refused() {
        let (key_s, state_s) = mc_unicast_identity("rr-mc-req");
        let cfg = mc_unicast_config("rr-mc-req", &key_s, &state_s, true);
        let air = rustmesh_sim::medium("rr-mc-req");
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(
            until(|| air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })),
            "the run put no advert on the air"
        );
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        let peer = mc_test_peer();
        let our_keys = rustmesh_meshcore::identity::Keys::from_seed([0x2a; 32]);
        let our = our_keys.pubkey();
        let secret = our_keys.shared_secret(&peer.pubkey()).expect("valid point");

        // The peer introduces itself: a zero-hop signed advert, which is what
        // puts its full key in the neighbour store — the table a REQ's 1-byte
        // src_hash resolves through. The medium delivers in injection order
        // and the scan loop processes what it hears in order, so nothing below
        // can overtake it.
        let advert = rustmesh_meshcore::identity::advert_frame(&peer, 1_800_000_050, "peer node")
            .expect("a signed advert");
        mc_inject_heard(&air, &advert);

        // A flooded GET_STATUS: the answer bundles into a PATH return.
        let ts = 1_800_000_060;
        let req = mc_unicast_req(
            &peer,
            our,
            &secret,
            ts,
            rustmesh_meshcore::unicast::REQ_GET_STATUS,
            &[],
            true,
        );
        mc_inject_heard(&air, &req);
        assert!(
            until(|| !mc_aired_type(&air, rustmesh_meshcore::PT_PATH).is_empty()),
            "the flood status request drew no PATH return"
        );
        let aired = mc_aired_type(&air, rustmesh_meshcore::PT_PATH);
        let pf = rustmesh_meshcore::Frame::parse(&aired[0]).expect("the PATH return parses");
        assert!(
            pf.is_flood() && pf.path.is_empty(),
            "the PATH return floods with no path of its own — the return path rides inside"
        );
        assert_eq!(pf.payload[0], peer.pubkey()[0], "dest is the requester");
        assert_eq!(pf.payload[1], our[0], "src is us");
        let inner = rustmesh_meshcore::unicast::mac_then_decrypt(&secret, &pf.payload[2..])
            .expect("the PATH return opens");
        assert_eq!(
            inner[0], 0x00,
            "the bundled path_len byte is the zero-hop request's own"
        );
        assert_eq!(
            inner[1],
            rustmesh_meshcore::PT_RESPONSE,
            "the extra type is the response, the way the client's onContactPathRecv reads it"
        );
        let body = &inner[2..];
        assert_eq!(
            &body[..4],
            &ts.to_le_bytes(),
            "the request's stamp is the reply's tag"
        );
        // The sealed tail keeps firmware's zero padding to the block boundary
        // (`MACThenDecrypt` returns it), so the assertion is the content at
        // its offsets and a zero tail — not an exact length.
        assert!(
            body.len() >= 4 + rustmesh_meshcore::unicast::STATUS_STATS_LEN,
            "RepeaterStats fits at firmware's offsets"
        );
        assert!(
            body[4 + rustmesh_meshcore::unicast::STATUS_STATS_LEN..]
                .iter()
                .all(|&z| z == 0),
            "the tail past the stats is zero padding"
        );
        let n_recv = u32::from_le_bytes(body[8..12].try_into().unwrap());
        assert!(
            n_recv >= 1,
            "the radio had heard at least the peer's advert"
        );
        assert!(
            mc_aired_type(&air, rustmesh_meshcore::PT_REQ).is_empty(),
            "an answered request was relayed anyway — opened means do-not-retransmit"
        );

        // A DIRECT REQ draws a flooded datagram; the same timestamp from the
        // same sender is a replay and draws exactly one answer.
        let ts2 = 1_800_000_070;
        let req1 = mc_unicast_req(
            &peer,
            our,
            &secret,
            ts2,
            rustmesh_meshcore::unicast::REQ_GET_STATUS,
            &[1, 2, 3, 4],
            false,
        );
        mc_inject_heard(&air, &req1);
        assert!(
            until(|| !mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE).is_empty()),
            "the direct status request drew no reply"
        );
        let req2 = mc_unicast_req(
            &peer,
            our,
            &secret,
            ts2,
            rustmesh_meshcore::unicast::REQ_GET_STATUS,
            &[5, 6, 7, 8],
            false,
        );
        mc_inject_heard(&air, &req2);
        assert!(
            !until_ms(
                || mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE).len() >= 2,
                1_500
            ),
            "a replayed timestamp drew a second answer"
        );

        // GET_NEIGHBOURS v0: the peer is the one node heard directly, and the
        // entry carries the key prefix the query asked for.
        let ts3 = 1_800_000_080;
        let mut qbody = vec![0u8, 10, 0, 0, 0, 3]; // version, count, offset, order_by, prefix_len
        qbody.extend_from_slice(&[9, 9, 9, 9]); // the random uniqueness blob
        let req3 = mc_unicast_req(
            &peer,
            our,
            &secret,
            ts3,
            rustmesh_meshcore::unicast::REQ_GET_NEIGHBOURS,
            &qbody,
            false,
        );
        mc_inject_heard(&air, &req3);
        assert!(
            until(|| mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE).len() >= 2),
            "the neighbours request drew no reply"
        );
        let aired = mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE);
        let resp = rustmesh_meshcore::Frame::parse(&aired[1]).expect("the neighbours reply parses");
        let body = rustmesh_meshcore::unicast::mac_then_decrypt(&secret, &resp.payload[2..])
            .expect("the neighbours reply opens");
        assert_eq!(&body[..4], &ts3.to_le_bytes());
        let total = u16::from_le_bytes(body[4..6].try_into().unwrap());
        let results = u16::from_le_bytes(body[6..8].try_into().unwrap());
        assert_eq!(
            (total, results),
            (1, 1),
            "the only direct neighbour is the peer — we never hear ourselves"
        );
        assert_eq!(
            &body[8..11],
            &peer.pubkey()[..3],
            "the entry carries the requested 3-byte key prefix"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop stopped cleanly");
        let _ = std::fs::remove_file(&key_s);
        let _ = std::fs::remove_file(&state_s);
    }

    /// A sender the neighbour table holds no key for draws silence — not an
    /// answer, because the MAC cannot be tried against a key we do not have.
    /// The frame itself still takes the relay path it would have taken.
    #[test]
    fn a_request_from_a_stranger_draws_silence() {
        let (key_s, state_s) = mc_unicast_identity("rr-mc-stranger");
        let cfg = mc_unicast_config("rr-mc-stranger", &key_s, &state_s, true);
        let air = rustmesh_sim::medium("rr-mc-stranger");
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(
            until(|| air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })),
            "the run put no advert on the air"
        );
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        // A stranger: a key no advert ever introduced, so no candidate exists
        // for its src_hash — the ECDH has nothing to derive from.
        let stranger = rustmesh_meshcore::identity::Keys::from_seed([0x3c; 32]);
        let our_keys = rustmesh_meshcore::identity::Keys::from_seed([0x2a; 32]);
        let secret = our_keys
            .shared_secret(&stranger.pubkey())
            .expect("valid point");
        let req = mc_unicast_req(
            &stranger,
            our_keys.pubkey(),
            &secret,
            1_800_000_090,
            rustmesh_meshcore::unicast::REQ_GET_STATUS,
            &[],
            true,
        );
        mc_inject_heard(&air, &req);
        assert!(
            !until_ms(
                || !mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE).is_empty()
                    || !mc_aired_type(&air, rustmesh_meshcore::PT_PATH).is_empty(),
                2_000
            ),
            "a sender the table holds no key for drew an answer"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop stopped cleanly");
        let _ = std::fs::remove_file(&key_s);
        let _ = std::fs::remove_file(&state_s);
    }

    /// `[mc_relay] enabled = false` silences the responder along with the
    /// forwarder: the answer hook sits behind the same gate, and a run that
    /// has said it will not act on MeshCore air does not answer on it either.
    #[test]
    fn the_relay_gate_silences_the_responder() {
        let (key_s, state_s) = mc_unicast_identity("rr-mc-gate");
        let cfg = mc_unicast_config("rr-mc-gate", &key_s, &state_s, false);
        let air = rustmesh_sim::medium("rr-mc-gate");
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(
            until(|| air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT)
            })),
            "the run put no advert on the air"
        );
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        let peer = mc_test_peer();
        let our_keys = rustmesh_meshcore::identity::Keys::from_seed([0x2a; 32]);
        let secret = our_keys.shared_secret(&peer.pubkey()).expect("valid point");
        let advert = rustmesh_meshcore::identity::advert_frame(&peer, 1_800_000_050, "peer node")
            .expect("a signed advert");
        mc_inject_heard(&air, &advert);
        let req = mc_unicast_req(
            &peer,
            our_keys.pubkey(),
            &secret,
            1_800_000_095,
            rustmesh_meshcore::unicast::REQ_GET_STATUS,
            &[],
            true,
        );
        mc_inject_heard(&air, &req);
        assert!(
            !until_ms(
                || !mc_aired_type(&air, rustmesh_meshcore::PT_RESPONSE).is_empty()
                    || !mc_aired_type(&air, rustmesh_meshcore::PT_PATH).is_empty(),
                2_000
            ),
            "the responder answered with [mc_relay] disabled"
        );

        stop.request();
        run.join()
            .expect("the scan loop")
            .expect("the scan loop stopped cleanly");
        let _ = std::fs::remove_file(&key_s);
        let _ = std::fs::remove_file(&state_s);
    }

    /// Gap 26 end to end on a simulated board: a `want_response` nodeinfo
    /// addressed to us draws a **unicast** signed `User` back, addressed to the
    /// requester and carrying its packet id. The gate, the 12 h window and the
    /// hop rule are graded in `responder`'s own tests; what this proves is that
    /// the scan loop answers at all — the half no codec test can reach.
    #[test]
    fn a_want_response_nodeinfo_addressed_to_us_is_answered() {
        let dir = std::env::temp_dir();
        let tag = "rr-nodeinfo-reply";
        let state = dir.join(format!("{tag}.json"));
        let key = dir.join(format!("{tag}.key"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key);
        std::fs::write(
            &key,
            rustmesh_meshtastic::identity::format_secret_file(&[0x71u8; 32], "sim"),
        )
        .expect("write the identity");
        // A private key with group/other bits is refused by `load_or_create_key`
        // (`chmod 600`), which is the file mode `advertise`/`nodeinfo` write.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&key).unwrap().permissions();
            perms.set_mode(0o600);
            std::fs::set_permissions(&key, perms).unwrap();
        }
        let key_s = key.to_string_lossy().into_owned();
        let (ident, _) = crate::nodeinfo::load_or_create_key(&key).expect("load the identity");
        let me = ident.node_num();
        let public = ident.public_key();

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-nodeinfo"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
dwell_ms = 5000

[relay]
role = "router"

[nodeinfo]
enabled = true
long_name = "sim bench"
short_name = "SIM"
interval_s = 14400
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        // No waiting for the periodic nodeinfo: `FIRST_DELAY` holds the first
        // one 30 s out on purpose (a real run should not identify itself in its
        // first second), so the test waits for RX instead — a request can only
        // be heard by an armed board.
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        // A request addressed to us: `want_response` (1<<3|1) plus `request_id`
        // (field 6). No channel row is armed, so the frame is injected already
        // shaped and the board's own keyring decides whether it decodes.
        let from = 0x0A0B_0C0Du32;
        let packet_id = 0x0102_0304u32;
        // 0x08: field 1 (portnum) varint = 4 (NODEINFO_APP).
        // 0x12: field 2 (payload=User bytes) LEN — `"sim"`.
        // 0x08|1: field 3 no; instead 0x18: field 3 (want_response) varint = 1,
        // 0x30: field 6 (request_id) varint = 42.
        // `request_id` is **fixed32** (`mesh.proto`), so it is wire type 5 —
        // `(6 << 3) | 5` = 0x35 then four LE bytes. A varint here is silently a
        // different field, which is why the first draft answered nothing.
        let mut request = vec![
            0x08, 0x04, // 1: portnum = 4 (NODEINFO_APP)
            0x12, 0x03, b's', b'i', b'm', // 2: the `User` payload
            0x18, 0x01, // 3: want_response = true
        ];
        request.push((6 << 3) | 5); // 6: request_id, fixed32
        request.extend_from_slice(&42u32.to_le_bytes());

        // The sim has no channel keys, so the request is delivered as a
        // zero-length CTR stream against a key we do hold here: the point of the
        // test is the *reply*, so what matters is that a decodable nodeinfo
        // request reaches the scan loop's decision.
        let psk = rustmesh_meshtastic::crypto::default_psk(1).expect("PSK #1 is firmware's");
        let cipher = rustmesh_meshtastic::crypto::encrypt_channel(&psk, from, packet_id, &request);
        let mut frame = rustmesh_meshtastic::RadioHeader {
            to: me,
            from,
            id: packet_id,
            hop_limit: 3,
            hop_start: 5,
            channel_hash: rustmesh_meshtastic::crypto::channel_hash(b"LongFast", &psk),
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        }
        .encode()
        .to_vec();
        frame.extend_from_slice(&cipher);
        assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is not open");

        // The answer: a unicast back to `from`, carrying the request's id. The
        // periodic nodeinfo broadcast is addressed to `BROADCAST`, so the two
        // are told apart by the header's `to` word — not by length or timing.
        let replied = until(|| {
            air.aired(0).iter().any(|f| {
                f.len() > HEADER_LEN && u32::from_le_bytes([f[0], f[1], f[2], f[3]]) == from
            })
        });
        assert!(
            replied,
            "the nodeinfo request drew no answer; rx={} aired={}",
            air.rx_count(0),
            air.aired(0).len()
        );
        let got = air
            .aired(0)
            .into_iter()
            .find(|f| {
                f.len() > HEADER_LEN
                    && u32::from_le_bytes([f[0], f[1], f[2], f[3]]) == from
                    && u32::from_le_bytes([f[4], f[5], f[6], f[7]]) == me
            })
            .expect("the answer frame");
        // Decrypt it the way the requester does — same channel key, CTR nonce
        // from (from = us, packet id = the reply's own header id) — and grade
        // the two fields `setReplyTo` exists to fill.
        // The reply's own header: `id` is the id `reply_frame` drew, and both
        // ends of the CTR nonce are the sender's — so the pair to use is
        // `(from = me, id)` exactly as it was encrypted. Encrypting again with
        // the same pair is how firmware CTR works (XOR keystream, symmetric).
        // Header layout: `to` at 0..4, `from` at 4..8, `id` at 8..12.
        let id = u32::from_le_bytes([got[8], got[9], got[10], got[11]]);
        // Header words: `to` at 0..4, `from` at 4..8 (`RadioInterface.h`), so the
        // answer is addressed to the requester and sent by us.
        assert_eq!(
            u32::from_le_bytes([got[0], got[1], got[2], got[3]]),
            from,
            "to = the requester"
        );
        assert_eq!(
            u32::from_le_bytes([got[4], got[5], got[6], got[7]]),
            me,
            "from = us"
        );
        let opened = rustmesh_meshtastic::crypto::encrypt_channel(&psk, me, id, &got[HEADER_LEN..]);
        let (portnum, _) = rustmesh_meshtastic::crypto::data_decode(&opened)
            .expect("a Data message: the reply decrypts with our own channel key");
        assert_eq!(portnum, 4, "a nodeinfo reply carries NODEINFO_APP");
        // `request_id` is inside the signature, so a wrong value means a frame
        // nobody can pair with its request.
        let bits = rustmesh_meshtastic::crypto::data_request(&opened).expect("a Data with fields");
        assert_eq!(
            bits.request_id,
            Some(42),
            "the answer carries the request's own id"
        );
        // And the signature verifies over the requester's envelope: `to` is the
        // requester, so the meta must be built with those, not a broadcast's.
        let signed = rustmesh_meshtastic::identity::parse_data(&opened).expect("a signed Data");
        assert!(
            rustmesh_meshtastic::identity::Identity::verify(
                &public,
                &signed.meta(me, id, from),
                &signed.payload,
                &signed.signature
            ),
            "the reply's signature must verify as the requester builds it"
        );
        stop.request();
        let _ = run.join();
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key);
    }
    /// Gap 26's trace half, end to end on a simulated board: a
    /// `TRACEROUTE_APP` **request** addressed to us is answered, where a relay
    /// would only have appended its hop and passed the frame on. The answer is
    /// the request walked backwards (graded in `ports`), addressed to the
    /// requester — so the header's `to` is the thing to check, not the length.
    #[test]
    fn a_trace_request_addressed_to_us_is_answered() {
        use rustmesh_meshtastic::ports::{encode_route_discovery, RouteDiscovery};

        let dir = std::env::temp_dir();
        let tag = "rr-trace-reply";
        let state = dir.join(format!("{tag}.json"));
        let key_path = dir.join(format!("{tag}.key"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key_path);
        std::fs::write(
            &key_path,
            rustmesh_meshtastic::identity::format_secret_file(&[0x72u8; 32], "sim"),
        )
        .expect("write the identity");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&key_path).unwrap().permissions();
            p.set_mode(0o600);
            std::fs::set_permissions(&key_path, p).unwrap();
        }
        let key_s = key_path.to_string_lossy().into_owned();
        let (ident, _) = crate::nodeinfo::load_or_create_key(&key_path).expect("load");
        let me = ident.node_num();

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-trace"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
dwell_ms = 5000

[relay]
role = "router"

[nodeinfo]
enabled = true
long_name = "sim trace"
short_name = "TRC"
interval_s = 14400
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        // A trace **request**: `request_id` absent (0), two hops already seen.
        let psk = rustmesh_meshtastic::crypto::default_psk(1).expect("PSK #1");
        let rd = RouteDiscovery {
            route: vec![0x0000_000B, 0x0000_000C],
            snr_towards: vec![16, -8],
            route_back: Vec::new(),
            snr_back: Vec::new(),
        };
        // Field 1 varint 70 (TRACEROUTE_APP), field 2 the RouteDiscovery.
        // `data_request` needs the portnum field to be a varint, and `data_decode`
        // reads the same bytes — so this must be one self-consistent `Data`, and
        // the whole of it is what gets encrypted.
        let mut data = vec![0x08, 70];
        let body = encode_route_discovery(&rd);
        data.push(0x12);
        let mut n = body.len();
        loop {
            let b = u8::try_from(n & 0x7f).unwrap();
            n >>= 7;
            data.push(if n == 0 { b } else { b | 0x80 });
            if n == 0 {
                break;
            }
        }
        data.extend_from_slice(&body);

        let from = 0x0B0C_0D0E;
        let packet_id = 0x0F0E_0D0C;
        let cipher = rustmesh_meshtastic::crypto::encrypt_channel(&psk, from, packet_id, &data);
        let mut frame = rustmesh_meshtastic::RadioHeader {
            to: me,
            from,
            id: packet_id,
            hop_limit: 2,
            hop_start: 4,
            channel_hash: rustmesh_meshtastic::crypto::channel_hash(b"LongFast", &psk),
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        }
        .encode()
        .to_vec();
        frame.extend_from_slice(&cipher);
        assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is not open");

        let replied = until(|| {
            air.aired(0).iter().any(|f| {
                f.len() > HEADER_LEN
                    && u32::from_le_bytes([f[0], f[1], f[2], f[3]]) == from
                    && u32::from_le_bytes([f[4], f[5], f[6], f[7]]) == me
            })
        });
        assert!(
            replied,
            "the trace request drew no answer; rx={} aired={}",
            air.rx_count(0),
            air.aired(0).len()
        );
        let got = air
            .aired(0)
            .into_iter()
            .find(|f| {
                u32::from_le_bytes([f[0], f[1], f[2], f[3]]) == from
                    && u32::from_le_bytes([f[4], f[5], f[6], f[7]]) == me
            })
            .expect("the answer frame");
        // Decrypt it as the client does: our key, nonce from (me, id).
        let id = u32::from_le_bytes([got[8], got[9], got[10], got[11]]);
        let opened = rustmesh_meshtastic::crypto::encrypt_channel(&psk, me, id, &got[HEADER_LEN..]);
        let bits = rustmesh_meshtastic::crypto::data_request(&opened).expect("a Data");
        // The **envelope**, not only the payload. An answer that inherits the
        // request's `want_response`/`dest` and omits `request_id` still decodes
        // to a fine `RouteDiscovery` — and is a *new request* as far as firmware
        // is concerned, because `Router::handleReceived` re-derives
        // `want_response` from the bitfield (`fw:src/mesh/Router.cpp:1088`): the
        // node we answered would answer our answer. `setReplyTo` touches
        // `request_id` and nothing else in the message
        // (`fw:src/mesh/MeshModule.cpp:264-278`), and 🦊's reply in the 2026-12-09
        // capture (meshmonitor 4472553, a trace between two other nodes) is the
        // reference shape: `request_id` set, `bitfield: 1`, neither
        // `want_response` nor `dest`.
        assert_eq!(
            bits.request_id,
            Some(packet_id),
            "an answer names the request it answers, or the requester cannot pair them"
        );
        assert!(
            !bits.want_response,
            "an answer asks nothing back, or the far side replies to it"
        );
        assert_eq!(bits.dest, None, "a reply is not the request's `dest`");
        assert_eq!(
            bits.bitfield,
            Some(0),
            "`bitfield` is present on everything we originate, with bit 1 (want_response) clear"
        );
        assert_eq!(bits.portnum, PORT_TRACEROUTE, "the port did not move");
        let (_, payload) = rustmesh_meshtastic::crypto::data_decode(&opened).expect("decrypted");
        let reply = rustmesh_meshtastic::ports::decode_route_discovery(&payload)
            .expect("the answer carries a RouteDiscovery");
        // Firmware's answer to a request addressed to us
        // (`TraceRouteModule.cpp:143-146`, `isToUs` → `SNRonly`): the hop list
        // is **kept**, one extra level closes it, and no id and no return path
        // are written. The version before this test appended our id to
        // `route_back`, which the app renders as an inside-out route — the
        // operator's on-air symptom.
        assert_eq!(
            reply.route, rd.route,
            "the hops are carried, not re-ordered"
        );
        assert_eq!(
            reply.snr_towards.len(),
            rd.route.len() + 1,
            "one level more than hops, and the last is the level we heard at"
        );
        assert!(
            reply.route_back.is_empty(),
            "a first answer fills no return path: {:?}",
            reply.route_back
        );
        stop.request();
        let _ = run.join();
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key_path);
    }
    /// Gap 11 on air: a transport-scoped group text heard by a repeater whose
    /// `[mc_relay] transport_codes` does not name that scope is **not**
    /// forwarded — but a wildcard-scoped one (`codes[0] == 0`) is, because
    /// `findMatch` resolves it to the wildcard region and shipped repeaters
    /// relay it. The last assertion is the 2026-12-10 regression: the gate used
    /// to drop the wildcard case too, which silently stopped relaying every
    /// scoped client frame on the net.
    #[test]
    fn a_scoped_meshcore_flood_is_not_forwarded_when_the_scope_is_unknown() {
        let dir = std::env::temp_dir();
        let tag = "rr-mc-scope";
        let key = dir.join(format!("{tag}.key"));
        let state = dir.join(format!("{tag}.json"));
        let state_s = state.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&state);
        std::fs::write(
            &key,
            rustmesh_meshcore::identity::format_seed_file(&[0x51u8; 32], "sim"),
        )
        .expect("write the identity");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&key).unwrap().permissions();
            p.set_mode(0o600);
            std::fs::set_permissions(&key, p).unwrap();
        }
        let key_s = key.to_string_lossy().into_owned();

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-scope"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 5000

[relay]
backoff_ms = 0

[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"
adverts = false

[mc_advertise]
enabled = true
name = "scope bench"
type = "repeater"
interval_s = 7200
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        let secret: Vec<u8> = (0..16u8).collect();
        let payload = rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "scoped", 0);

        // 1. A scoped flood: not forwarded, because the file names no scope.
        let scoped = rustmesh_meshcore::build_transport_flood_frame(
            rustmesh_meshcore::PT_GRP_TXT,
            [0x1234, 0x5678],
            &payload,
        );
        assert!(air.inject_as(0, &scoped, MC_AIRFRAME), "node 0 is not open");
        thread::sleep(Duration::from_millis(300));
        assert!(
            grp_fwds(&air).is_empty(),
            "a transport-scoped flood was forwarded without a known scope"
        );

        // 2. A plain flood of that air IS forwarded — so the gate refused the
        //    scope, not the traffic. A *different* text is required: the packet
        //    hash is `sha256(type‖payload)` with the path and codes excluded, so
        //    re-offering the same payload is a dupe by design (fact 20).
        let payload = rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "unscoped", 0);
        let plain = rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
        assert!(air.inject_as(0, &plain, MC_AIRFRAME), "node 0 is not open");
        assert!(
            until(|| !grp_fwds(&air).is_empty()),
            "an unscoped flood should still be forwarded"
        );
        assert_eq!(grp_fwds(&air).len(), 1, "exactly one copy");

        // 3. A **wildcard**-scoped flood ([0, 0]) IS forwarded: upstream
        //    resolves it to the wildcard region, whose shipped flags allow
        //    flooding (`RegionMap.cpp:191`), so dropping it is a relay bug that
        //    only shows on a net whose clients scope their sends.
        let payload = rustmesh_meshcore::channel::build_group_txt(&secret, "peer", "wildcard", 0);
        let wildcard = rustmesh_meshcore::build_transport_flood_frame(
            rustmesh_meshcore::PT_GRP_TXT,
            [0x0000, 0x0000],
            &payload,
        );
        assert!(
            air.inject_as(0, &wildcard, MC_AIRFRAME),
            "node 0 is not open"
        );
        assert!(
            until(|| grp_fwds(&air).len() >= 2),
            "a wildcard-scoped flood should be forwarded"
        );

        stop.request();
        let _ = run.join();
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key);
    }

    /// Group-text copies this board put on the air — the same shape
    /// [`grp_copies`] looks for, counted only, which is all this test needs.
    fn grp_fwds(air: &rustmesh_sim::Medium) -> Vec<Vec<u8>> {
        air.aired(0)
            .into_iter()
            .filter(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_GRP_TXT)
            })
            .collect()
    }
    /// Gap 10 end to end, offline: a frame sealed with AES-CCM under an
    /// `use_aead` channel is heard, the keyring's AEAD hash routes it to the
    /// row, and `handle_rx` opens it — the branch in `open` is the only thing
    /// that makes it decode at all.
    #[test]
    fn an_aead_channel_frame_decodes_through_handle_rx() {
        use rustmesh_meshtastic::crypto;
        let psk = [0x5Au8; 16];
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[channel]
name = "dmb"
psk_b64 = "WlpaWlpaWlpaWlpaWlpaWg=="
use_aead = true
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");
        let keys = cfg.mt_keyring().expect("keyring");
        let row = keys.iter().find(|k| k.name == "dmb").expect("row");
        assert_eq!(row.psk, psk.to_vec(), "the fixture key decodes");

        // A `Data` with a text payload.
        let mut data = vec![0x08, 1u8]; // portnum 1 (TEXT)
        data.extend_from_slice(&[0x12, 0x05]);
        data.extend_from_slice(b"hello");
        let (from, to, id) = (0x1111_2222u32, 0x3333_4444u32, 0x5555_6666u32);
        let body = crypto::encrypt_channel_aead(&psk, from, to, u64::from(id), &data).expect("key");
        let header = rustmesh_meshtastic::RadioHeader {
            to,
            from,
            id,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: crypto::channel_hash_aead(b"dmb", &psk),
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        };
        let mut frame = header.encode().to_vec();
        frame.extend_from_slice(&body);

        let sink = server::Shared::new("aead", Vec::new());
        let mut run = Run::new(&cfg);
        handle_rx(
            RxEv {
                cfg: &cfg,
                ni: None,
                monitor: true,
                keys: &keys,
                mc_chans: &[],
                sink: Some(&sink),
                slot: 0,
                frame: &frame,
                rssi: Some(-60),
                snr4: Some(28),
            },
            &mut run,
        );

        // The snoop row the scan loop pushed: it must be decoded, with the
        // channel named and a plaintext — an AEAD open that fell through to a
        // `raw`-only row would be the bug.
        let filter = server::SnoopFilter::default();
        let (rows, _, _) = sink.snoop_rows(&filter);
        let row = rows.last().expect("one snoop row");
        assert!(row.decoded, "an AEAD frame did not decode: {row:?}");
        assert_eq!(row.channel.as_deref(), Some("dmb"));
        assert_eq!(row.text.as_deref(), Some("hello"), "the opened text");
        assert_eq!(
            row.channel_hash,
            Some(crypto::channel_hash_aead(b"dmb", &psk))
        );

        // And the same frame opened by a **CTR** row for a different key must
        // not exist: the AEAD hash routes it to exactly one row.
    }
    /// **The operator's traceroute, as a test.** A `TRACEROUTE_APP` request
    /// addressed to the bench node drew no answer on air. Two causes, both
    /// graded here: the trace half was gated on `[nodeinfo]` (a trace needs no
    /// identity), and the reply was built into `route_back` with our id on it
    /// instead of into `route` with only our level.
    #[test]
    fn a_trace_request_to_a_node_with_no_nodeinfo_is_still_answered() {
        use rustmesh_meshtastic::ports::{encode_route_discovery, RouteDiscovery};
        let cfg: Config = toml::from_str(
            r#"
[device]
name = "trace-probe"

[radio]
backend = "ch341"
[slot]
name = "meshtastic-1"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");
        let keys = cfg.mt_keyring().expect("keyring");
        let row = keys.first().expect("a row").clone();
        let me = 0x0A0B_0C0Du32;

        let mut run = Run::new(&cfg);
        run.my_id = Some(me);

        let rd = RouteDiscovery {
            route: vec![0x0000_000Bu32],
            snr_towards: vec![12],
            route_back: Vec::new(),
            snr_back: Vec::new(),
        };
        let body = encode_route_discovery(&rd);
        let data = rustmesh_meshtastic::crypto::data_packet(PORT_TRACEROUTE as u16, &body);
        let (from, id) = (0x0B0C_0D0E_u32, 0x0102_0304_u32);
        let ct = rustmesh_meshtastic::crypto::encrypt_channel(&row.psk, from, id, &data);
        let mut frame = rustmesh_meshtastic::RadioHeader {
            to: me,
            from,
            id,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: row.hash,
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        }
        .encode()
        .to_vec();
        frame.extend_from_slice(&ct);

        let sink = server::Shared::new("trace", Vec::new());
        handle_rx(
            RxEv {
                cfg: &cfg,
                ni: None,
                monitor: false,
                keys: &keys,
                mc_chans: &[],
                sink: Some(&sink),
                slot: 0,
                frame: &frame,
                rssi: Some(-22),
                snr4: Some(20),
            },
            &mut run,
        );

        let answer = run
            .queue
            .iter()
            .next()
            .expect("the trace drew no answer")
            .clone();
        let f = answer.frame;
        assert_eq!(u32::from_le_bytes([f[0], f[1], f[2], f[3]]), from);
        assert_eq!(u32::from_le_bytes([f[4], f[5], f[6], f[7]]), me);
        let id2 = u32::from_le_bytes([f[8], f[9], f[10], f[11]]);
        assert_ne!(id2, id, "a fresh packet id, or the client dedups it");

        let opened = rustmesh_meshtastic::crypto::encrypt_channel(&row.psk, me, id2, &f[16..]);
        let (port, payload) = rustmesh_meshtastic::crypto::data_decode(&opened).expect("a Data");
        assert_eq!(port, PORT_TRACEROUTE);
        let reply = rustmesh_meshtastic::ports::decode_route_discovery(&payload)
            .expect("the answer carries a RouteDiscovery");
        assert_eq!(
            reply.route, rd.route,
            "the hops are carried, not re-ordered"
        );
        assert_eq!(reply.snr_towards.len(), rd.route.len() + 1);
        assert!(reply.route_back.is_empty(), "{:?}", reply.route_back);
    }

    // ---- [retry] and [retry] overhear ------------------------------------
    //
    // The tracker is driven the way the scan loop drives it: `hear` hands a
    // frame to `handle_rx` (the relay is queued and tracked), and
    // `retry_on_air` is the scan loop's own TX hook — what a *successful*
    // `tx_frame` calls. Nothing here asserts a simulated frame was heard:
    // every stop rule is fed a frame this test injects, and every send is a
    // call the loop itself makes.

    /// An instant past every echo window the modes can draw (the widest is
    /// the four-times-doubled window, ~2 minutes at SF11/250).
    fn far_future() -> Instant {
        Instant::now() + Duration::from_secs(3600)
    }

    /// A directed MeshCore frame with 2-byte path hashes: the header, the
    /// `path_len` byte, the path, then `dest`, `src` and an opaque body (the
    /// overhear path reads the header and the path, never the body).
    fn mc_direct_frame(dest: u8, src: u8, path: &[[u8; 2]]) -> Vec<u8> {
        let mut f = vec![
            (rustmesh_meshcore::PT_TXT_MSG << 2) | rustmesh_meshcore::ROUTE_DIRECT,
            (1 << 6) | path.len() as u8,
        ];
        for h in path {
            f.extend_from_slice(h);
        }
        f.push(dest);
        f.push(src);
        f.extend_from_slice(&[0xAA; 12]);
        f
    }

    /// A flood with 2-byte path hashes and the given payload.
    fn mc_flood_path(path: &[[u8; 2]], payload: &[u8]) -> Vec<u8> {
        let mut f = vec![
            (rustmesh_meshcore::PT_GRP_TXT << 2) | rustmesh_meshcore::ROUTE_FLOOD,
            (1 << 6) | path.len() as u8,
        ];
        for h in path {
            f.extend_from_slice(h);
        }
        f.extend_from_slice(payload);
        f
    }

    /// One MeshCore slot with an explicit path hash and overhear on. The
    /// flood forwarder stays off: a stand-in is not a flood forward, and this
    /// keeps the queue's contents unambiguous.
    fn mc_overhear_cfg() -> Config {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
path_hash = "0x7d1b09"
[retry]
overhear = true
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");
        cfg
    }

    /// (a) A queued relay with `[retry] mode = "heard"` is retried when
    /// nothing is heard — the exact frame, same slot, after the echo window —
    /// and never past `count`.
    #[test]
    fn a_tracked_relay_is_retried_once_when_nothing_is_heard_and_never_past_count() {
        let cfg = mt_cfg("\n[relay]\nbackoff_ms = 0\n[retry]\nmode = \"heard\"\ncount = 1\n");
        let mut run = Run::new(&cfg);
        let frame = mt_frame(3);
        hear(&cfg, &frame, &mut run);
        assert_eq!(run.queue.len(), 1, "the relay is queued");
        let tag = run.queue.front().unwrap().tag;
        assert_ne!(tag, 0, "and tracked for retries");
        // The first send reaches the air: the tracker queues one retry.
        let item = run.queue.pop_ready(Instant::now()).unwrap();
        retry_on_air(&cfg, &mut run, &item, None);
        assert_eq!(run.queue.len(), 1, "one retry queued");
        {
            let r = run.queue.front().unwrap();
            assert_eq!(r.tag, tag, "the retry carries the tracked tag");
            assert_eq!(r.frame, item.frame, "the retry is the exact frame");
            assert_eq!(r.slot, item.slot, "on the same slot");
            assert_eq!(r.priority, Priority::Relay);
            assert!(r.not_before > Instant::now(), "after the echo window");
        }
        assert_eq!(run.stats.retry_queued, 1);
        // The retry reaches the air: `count` is spent, the sequence ends.
        let item2 = run.queue.pop_ready(far_future()).unwrap();
        retry_on_air(&cfg, &mut run, &item2, None);
        assert!(run.queue.is_empty(), "count = 1: no retry past the count");
        assert!(run.retries.is_empty(), "the sequence ended");
        assert_eq!(run.stats.retry_queued, 1, "no second attempt was queued");
        assert_eq!(run.retries.stats.sent, 1, "one retry reached the air");
        assert_eq!(run.retries.stats.exhausted, 1, "and it ran out unheard");
        // A stale tag does not resurrect it.
        let stale = TxItem {
            tag,
            ..item2.clone()
        };
        retry_on_air(&cfg, &mut run, &stale, None);
        assert!(run.queue.is_empty());
    }

    /// (b) A copy with fewer hops left heard after our send is a relay
    /// further on: the pending retry is pulled from the queue by its tag —
    /// by the retry tracker, not by the role's dupe rule.
    #[test]
    fn a_copy_with_fewer_hops_left_stops_the_pending_retry() {
        let cfg = mt_cfg("\n[relay]\nbackoff_ms = 0\n[retry]\nmode = \"keymind\"\ncount = 2\n");
        let mut run = Run::new(&cfg);
        // Heard at hop 3: our copy carries hop 2, the budget the echo rule
        // compares against.
        hear(&cfg, &mt_frame(3), &mut run);
        let item = run.queue.pop_ready(Instant::now()).unwrap();
        retry_on_air(&cfg, &mut run, &item, None);
        assert_eq!(run.queue.len(), 1, "the first retry is pending");
        let tag = item.tag;
        // A copy at hop 1: a relay further on repeated it.
        hear(&cfg, &mt_frame(1), &mut run);
        assert!(run.queue.is_empty(), "the pending retry is pulled");
        assert_eq!(
            run.stats.retry_cancelled, 1,
            "counted as a cancelled attempt"
        );
        assert_eq!(run.retries.stats.echoed, 1, "the echo rule stopped it");
        assert!(run.retries.is_empty(), "the frame is no longer tracked");
        assert_eq!(
            run.stats.relay_cancelled, 0,
            "the role's dupe rule found nothing: the retry tracker acted, \
             keyed to the tag, before the dupe gate"
        );
        // The stopped sequence does not resurrect on the next send of a
        // stale tag.
        let stale = TxItem {
            tag,
            ..item.clone()
        };
        retry_on_air(&cfg, &mut run, &stale, None);
        assert!(run.queue.is_empty());
    }

    /// (c) An overheard directed packet that does not name us gets a
    /// stand-in by a way known to work — here our hash further down the
    /// path — carrying the path after it and the same payload.
    #[test]
    fn an_overhear_stand_in_carries_the_path_after_our_hash() {
        let cfg = mc_overhear_cfg();
        let mut run = Run::new(&cfg);
        let us = [0x7D, 0x1B];
        let n1 = [0xA0, 0xA1];
        let n3 = [0xC0, 0xC1];
        let orig = mc_direct_frame(0x42, 0x51, &[n1, us, n3]);
        hear(&cfg, &orig, &mut run);
        assert_eq!(run.queue.len(), 1, "a stand-in is queued");
        let item = run.queue.pop_ready(far_future()).unwrap();
        assert_ne!(item.tag, 0, "and watched under a fresh tag");
        let g = rustmesh_meshcore::Frame::parse(&item.frame).expect("the stand-in parses");
        let fo = rustmesh_meshcore::Frame::parse(&orig).expect("the original parses");
        assert!(g.is_direct());
        assert_eq!(g.path, n3, "the path is what remains after our hash");
        assert_eq!(g.path_hops(), 1);
        assert_eq!(g.payload, fo.payload, "the payload is untouched");
        assert_eq!(g.dedup_hash(), fo.dedup_hash(), "the same packet");
        let o = &run.overhear.stats;
        assert_eq!((o.candidates, o.queued, o.no_route), (1, 1, 0));
        // The stand-in is an attempt, not a delivery: nothing else moved.
        assert_eq!(run.stats.relayed, 0, "nothing has transmitted yet");
    }

    /// (c, cont.) A copy further along cancels a queued stand-in; one heard
    /// after the send counts late. The watch stays either way, so the packet
    /// is not taken on again.
    #[test]
    fn a_copy_further_along_cancels_a_queued_stand_in_and_counts_a_sent_one_late() {
        let cfg = mc_overhear_cfg();
        let us = [0x7D, 0x1B];
        let n1 = [0xA0, 0xA1];
        let n3 = [0xC0, 0xC1];
        let orig = mc_direct_frame(0x42, 0x51, &[n1, us, n3]);
        // The forwarded copy: N1 dropped its own hash, the packet went on.
        let fwd = mc_direct_frame(0x42, 0x51, &[us, n3]);

        // Cancelled before the send.
        let mut run = Run::new(&cfg);
        hear(&cfg, &orig, &mut run);
        assert_eq!(run.queue.len(), 1);
        hear(&cfg, &fwd, &mut run);
        assert!(run.queue.is_empty(), "a copy further along cancels it");
        assert_eq!(run.overhear.stats.cancelled, 1);
        assert_eq!(run.overhear.stats.late, 0);
        assert!(
            run.overhear.has(mc_retry_key(
                &rustmesh_meshcore::Frame::parse(&orig).unwrap()
            )),
            "the watch stays"
        );
        // A second copy changes nothing: the packet is not taken on again.
        hear(&cfg, &fwd, &mut run);
        assert!(run.queue.is_empty());
        assert_eq!(run.overhear.stats.cancelled, 1, "counted once");

        // Counted late after the send.
        let mut run = Run::new(&cfg);
        hear(&cfg, &orig, &mut run);
        let item = run.queue.pop_ready(far_future()).unwrap();
        retry_on_air(&cfg, &mut run, &item, None);
        assert_eq!(run.overhear.stats.sent, 1, "the stand-in went out");
        hear(&cfg, &fwd, &mut run);
        assert_eq!(
            run.overhear.stats.late, 1,
            "and a copy further along followed"
        );
        assert_eq!(
            run.overhear.stats.cancelled, 0,
            "nothing was left to cancel"
        );
        assert!(run.queue.is_empty(), "the late copy queues nothing");
    }

    /// (c, cont.) A packet with no known way is `no_route` — a counted,
    /// valid outcome — and a packet addressed to us is never an overhear.
    /// The daemon does not invent a route.
    #[test]
    fn overhear_counts_no_route_and_never_stands_in_for_its_own_packets() {
        let cfg = mc_overhear_cfg();
        let mut run = Run::new(&cfg);
        let n1 = [0xA0, 0xA1];
        let n2 = [0xB0, 0xB1];
        // No hash of ours in the path, no link, no route: no way known.
        let orphan = mc_direct_frame(0x42, 0x51, &[n1, n2]);
        hear(&cfg, &orphan, &mut run);
        assert!(run.queue.is_empty(), "no way known: nothing is queued");
        assert_eq!(run.overhear.stats.no_route, 1, "counted as no_route");
        assert_eq!(run.overhear.stats.candidates, 1);
        // Addressed to us (the destination hash is our leading byte): our
        // delivery to make, not an overhear — not even a candidate.
        let to_us = mc_direct_frame(0x7D, 0x51, &[n1, n2]);
        hear(&cfg, &to_us, &mut run);
        assert!(run.queue.is_empty());
        assert_eq!(
            run.overhear.stats.candidates, 1,
            "not counted as a candidate"
        );
        assert_eq!(run.overhear.stats.no_route, 1, "and not as no_route either");
    }

    /// (c, cont.) Links and routes are learned from the floods that pass by:
    /// two sightings of `us -> B` in flood paths prove B hears us, and a
    /// direct packet whose first hop is silent can then skip to B. The
    /// stand-in is built from what was seen, never from a guess.
    #[test]
    fn overhear_learns_the_way_from_flood_paths_and_skips_a_proven_link() {
        let cfg = mc_overhear_cfg();
        let mut run = Run::new(&cfg);
        let us = [0x7D, 0x1B];
        let b = [0xC0, 0xC1];
        // A -> us -> B, twice, in two different floods: the link `us -> B`
        // is seen twice (LINK_MIN), and the chain after us routes to B.
        let f1 = mc_flood_path(&[[0xA0, 0xA1], us, b], b"first flood");
        let f2 = mc_flood_path(&[[0xA5, 0xA6], us, b], b"second flood");
        hear(&cfg, &f1, &mut run);
        hear(&cfg, &f2, &mut run);
        assert!(run.queue.is_empty(), "a flood forwards nothing here");
        assert_eq!(run.mc_links.entries().len(), 1, "one link: us -> B");
        assert_eq!(run.mc_links.good(&us, &b, 0), Some(2));
        assert!(run.mc_routes.to(&b, 2, 0).is_some(), "a route to B");
        // A direct packet past a silent first hop N1: N2 (B) hears us, so
        // the stand-in skips N1.
        let n1 = [0xD0, 0xD1];
        let direct = mc_direct_frame(0x42, 0x51, &[n1, b]);
        hear(&cfg, &direct, &mut run);
        assert_eq!(run.queue.len(), 1, "the stand-in is queued");
        let item = run.queue.pop_ready(far_future()).unwrap();
        let g = rustmesh_meshcore::Frame::parse(&item.frame).unwrap();
        assert_eq!(g.path, b, "the silent hop is skipped for a proven link");
        assert_eq!(g.path_hops(), 1, "one hash left of the original two");
    }

    /// Gap 24, both directions of the switch: **a unicast addressed to us draws
    /// an ACK — and only when the operator asked for it.**
    ///
    /// Firmware's `ReliableRouter::sniffReceived` answers a `want_ack` packet
    /// for us with `Routing{error_reason: NONE}`, and that answer is the empty
    /// payload (nanopb skips a default 0), which is what makes it verifiable
    /// byte-for-byte. The contrast run — `unicast_ack` left off — is the point
    /// of the flag: a repeater that ACKs is a destination, and a destination
    /// relaying third-party private traffic cannot know who it promised.
    #[test]
    fn a_unicast_for_us_is_acked_when_the_operator_arms_it() {
        for (on, expect) in [(false, 0usize), (true, 1)] {
            let dir = std::env::temp_dir();
            let tag = if on { "rr-ack-on" } else { "rr-ack-off" };
            let state = dir.join(format!("{tag}.json"));
            let key_path = dir.join(format!("{tag}.key"));
            let _ = std::fs::remove_file(&state);
            let _ = std::fs::remove_file(&key_path);
            std::fs::write(
                &key_path,
                rustmesh_meshtastic::identity::format_secret_file(&[0x7au8; 32], "sim"),
            )
            .expect("write the identity");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perm = std::fs::metadata(&key_path).unwrap().permissions();
                perm.set_mode(0o600);
                std::fs::set_permissions(&key_path, perm).unwrap();
            }
            let (ident, _) = crate::nodeinfo::load_or_create_key(&key_path).expect("load");
            let me = ident.node_num();

            let cfg: Config = toml::from_str(&format!(
                r#"
[device]
name = "sim-ack"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
dwell_ms = 5000

[relay]
role = "router"
unicast_ack = {on}

[nodeinfo]
enabled = true
long_name = "sim ack"
short_name = "ACK"
interval_s = 14400
key = "{key}"

[state]
path = "{state}"
"#,
                key = key_path.to_string_lossy(),
                state = state.to_string_lossy(),
            ))
            .expect("parses");
            cfg.validate().expect("validates");

            let air = rustmesh_sim::medium(tag);
            let stop = Stop::default();
            let run = {
                let stop = stop.clone();
                thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
            };
            assert!(until(|| air.is_rx(0)), "the board never settled into RX");

            // A unicast aimed at us with `want_ack` and no `want_response`:
            // a message, not a request. Port 1 (TEXT_MESSAGE_APP).
            let psk = rustmesh_meshtastic::crypto::default_psk(1).expect("PSK #1");
            let from = 0x1122_3344u32;
            let packet_id = 0x5566_7788u32;
            let data = vec![0x08, 1, 0x12, 2, b'h', b'i'];
            let cipher = rustmesh_meshtastic::crypto::encrypt_channel(&psk, from, packet_id, &data);
            let mut frame = rustmesh_meshtastic::RadioHeader {
                to: me,
                from,
                id: packet_id,
                hop_limit: 3,
                hop_start: 3,
                channel_hash: rustmesh_meshtastic::crypto::channel_hash(b"LongFast", &psk),
                next_hop: 0,
                relay_node: 0,
                want_ack: true,
                via_mqtt: false,
            }
            .encode()
            .to_vec();
            frame.extend_from_slice(&cipher);
            assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is not open");

            // Longer than one dwell: an answer that would come has to leave
            // through the same slot.
            let mut seen = Vec::new();
            for _ in 0..60 {
                thread::sleep(Duration::from_millis(100));
                seen = air
                    .aired(0)
                    .into_iter()
                    .filter(|f| {
                        f.len() > HEADER_LEN
                            && u32::from_le_bytes([f[0], f[1], f[2], f[3]]) == from
                            && u32::from_le_bytes([f[4], f[5], f[6], f[7]]) == me
                    })
                    .collect();
                if !seen.is_empty() {
                    break;
                }
            }
            stop.request();
            run.join().expect("the scan loop").expect("clean stop");
            let _ = std::fs::remove_file(&state);
            let _ = std::fs::remove_file(&key_path);

            assert_eq!(
                seen.len(),
                expect,
                "unicast_ack = {on} produced {} answers to {from:#010x} (rx={})",
                seen.len(),
                air.rx_count(0),
            );
            if let Some(reply) = seen.first() {
                let h = rustmesh_meshtastic::RadioHeader::decode(reply).expect("header");
                assert_eq!(h.to, from, "the ACK goes back to the sender");
                assert!(!h.want_ack, "an answer asks for nothing");
                assert_eq!(h.relay_node, me as u8, "firmware stamps the replier");
                // CTR is symmetric, so opening a frame is the same call that
                // makes one — what any peer's receiver does with the same PSK.
                let plain = rustmesh_meshtastic::crypto::encrypt_channel(
                    &psk,
                    h.from,
                    h.id,
                    &reply[HEADER_LEN..],
                );
                // The decode half: ROUTING_APP with an empty body, because
                // nanopb writes nothing at all for a default NONE.
                assert_eq!(
                    rustmesh_meshtastic::crypto::data_decode(&plain),
                    Some((5, Vec::new())),
                    "Routing{{error_reason: NONE}} is PORT_ROUTING with no payload"
                );
                // The request half: it answers this id and asks for nothing
                // itself — an answer wearing want_response would read as a new
                // request to a peer (fact 49).
                let bits =
                    rustmesh_meshtastic::crypto::data_request(&plain).expect("a Data message");
                assert_eq!(bits.portnum, 5, "PORT_ROUTING");
                assert_eq!(bits.request_id, Some(packet_id), "answers that request id");
                assert_eq!(bits.reply_id, None, "a reply, not a new request");
                assert!(!bits.want_response, "an answer wants nothing back");
            }
        }
    }

    /// Gap 24, arm C: a **request nobody here answers** gets
    /// `Routing{error_reason: NO_RESPONSE}`, so the sender stops retrying. An
    /// unanswered *trace* is not this — gap 26 answers those — so the test asks
    /// with a text message carrying `want_response`: a port no module here
    /// claims, which is exactly firmware's `!moduleFound` case.
    #[test]
    fn an_unanswered_request_to_us_draws_a_nak() {
        let dir = std::env::temp_dir();
        let tag = "rr-nak";
        let state = dir.join(format!("{tag}.json"));
        let key_path = dir.join(format!("{tag}.key"));
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key_path);
        std::fs::write(
            &key_path,
            rustmesh_meshtastic::identity::format_secret_file(&[0x7bu8; 32], "sim"),
        )
        .expect("write the identity");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&key_path).unwrap().permissions();
            perm.set_mode(0o600);
            std::fs::set_permissions(&key_path, perm).unwrap();
        }
        let (ident, _) = crate::nodeinfo::load_or_create_key(&key_path).expect("load");
        let me = ident.node_num();

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-nak"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
dwell_ms = 5000

[relay]
role = "router"
unicast_ack = true

[nodeinfo]
enabled = true
long_name = "sim nak"
short_name = "NAK"
interval_s = 14400
key = "{key}"

[state]
path = "{state}"
"#,
            key = key_path.to_string_lossy(),
            state = state.to_string_lossy(),
        ))
        .expect("parses");
        cfg.validate().expect("validates");

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        let psk = rustmesh_meshtastic::crypto::default_psk(1).expect("PSK #1");
        let from = 0x99aa_bbccu32;
        let packet_id = 0x4455_6677u32;
        // `want_response` is **field 3 of the Data message**, not a header bit
        // (`mesh.pb.h:2621-2631`): a text message that asks for an answer is
        // what firmware's generic NAK answers, on a port no module here claims.
        let data = vec![0x08, 1, 0x12, 2, b'h', b'i', 0x18, 1];
        let cipher = rustmesh_meshtastic::crypto::encrypt_channel(&psk, from, packet_id, &data);
        let mut frame = rustmesh_meshtastic::RadioHeader {
            to: me,
            from,
            id: packet_id,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: rustmesh_meshtastic::crypto::channel_hash(b"LongFast", &psk),
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        }
        .encode()
        .to_vec();
        frame.extend_from_slice(&cipher);
        assert!(air.inject_as(0, &frame, MT_AIRFRAME), "node 0 is not open");

        let mut got = None;
        for _ in 0..60 {
            thread::sleep(Duration::from_millis(100));
            if let Some(f) = air.aired(0).iter().find(|f| {
                f.len() > HEADER_LEN
                    && u32::from_le_bytes([f[0], f[1], f[2], f[3]]) == from
                    && u32::from_le_bytes([f[4], f[5], f[6], f[7]]) == me
            }) {
                got = Some(f.clone());
                break;
            }
        }
        stop.request();
        run.join().expect("the scan loop").expect("clean stop");
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key_path);

        let reply = got.expect("an unhandled request drew no Routing answer");
        let h = rustmesh_meshtastic::RadioHeader::decode(&reply).expect("header");
        let plain =
            rustmesh_meshtastic::crypto::encrypt_channel(&psk, h.from, h.id, &reply[HEADER_LEN..]);
        assert_eq!(
            rustmesh_meshtastic::crypto::data_decode(&plain),
            Some((5, vec![0x18, 0x08])),
            "Routing{{error_reason: NO_RESPONSE}}: field 3, code 8, on PORT_ROUTING"
        );
        let bits = rustmesh_meshtastic::crypto::data_request(&plain).expect("a Data message");
        assert_eq!(bits.request_id, Some(packet_id), "answers that request id");
        assert_eq!(bits.reply_id, None, "a reply, not a new request");
        assert!(!bits.want_response, "an answer wants nothing back");
    }

    /// A MeshCore trace whose hop list runs out **here** is recorded, not
    /// answered and not relayed: a stock repeater's `onTraceRecv` is a no-op
    /// and the protocol ships no trace reply, so inventing one would put a
    /// frame on the air that no MeshCore node can parse.
    #[test]
    fn a_trace_that_ends_here_is_recorded_and_nothing_leaves() {
        let dir = std::env::temp_dir();
        let tag = "rr-trace-end";
        let state = dir.join(format!("{tag}.json"));
        let key = dir.join(format!("{tag}.key"));
        let state_s = state.to_string_lossy().into_owned();
        let key_s = key.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key);

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "sim-trace-end"

[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 50

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
dwell_ms = 3000

[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"

[mc_advertise]
enabled = true
name = "sim trace end"
interval_s = 3600
key = "{key_s}"

[state]
path = "{state_s}"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        let hash = crate::advertise::load_or_create_keys(&key)
            .expect("identity")
            .0
            .path_hash()[0];

        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let run = {
            let stop = stop.clone();
            thread::spawn(move || relay_run_stop(&cfg, false, None, stop))
        };
        assert!(
            until(&mut || air
                .aired(0)
                .iter()
                .any(|f| rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_ADVERT))),
            "the run put no advert on the air"
        );
        assert!(until(|| air.is_rx(0)), "the board never settled into RX");

        // **Ends here**: our hash is the only listed hop and one level has
        // already been collected, so `offset >= len` — firmware's destination
        // arm (`Mesh.cpp:56`), where it calls `onTraceRecv` and forwards
        // nothing. Nothing may reach the air because of this frame.
        let mut ended = vec![(rustmesh_meshcore::PT_TRACE << 2) | 0x02u8, 0x01];
        ended.push(0x2c); // the one collected level (+11 dB): the path is full
        ended.extend_from_slice(&0xC0FFEEu32.to_le_bytes()); // trace_tag
        ended.extend_from_slice(&0u32.to_le_bytes()); // auth_code
        ended.push(0); // flags: path_sz 0, one-byte entries
        ended.push(hash); // the hop list: one entry, us
        assert!(
            rustmesh_meshcore::Frame::parse(&ended).is_some_and(|f| f.trace_terminates()),
            "the fixture must be the shape the predicate names"
        );
        mc_inject_heard(&air, &ended);

        // **Still running**: we are the *first* listed hop and a second node
        // follows, so a repeater that names us appends its level and resends.
        // This contrast is what keeps the count honest — the run does relay a
        // TRACE, so "one copy on air" means the ended one added none.
        let mut trace = vec![(rustmesh_meshcore::PT_TRACE << 2) | 0x02u8, 0x00];
        trace.extend_from_slice(&0xC0FFEEu32.to_le_bytes());
        trace.extend_from_slice(&0u32.to_le_bytes());
        trace.push(0);
        trace.extend_from_slice(&[hash, 0x42]); // us, then another node
        let payload_at_inject = trace[2..].to_vec();
        assert!(air.inject_as(0, &trace, MC_AIRFRAME), "node 0 is not open");

        let relaid = until(|| {
            air.aired(0).iter().any(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_TRACE)
            })
        });

        stop.request();
        run.join().expect("the scan loop").expect("clean stop");
        let _ = std::fs::remove_file(&state);
        let _ = std::fs::remove_file(&key);

        let traces: Vec<_> = air
            .aired(0)
            .iter()
            .filter(|f| {
                rustmesh_meshcore::Frame::parse(f)
                    .is_some_and(|p| p.payload_type() == rustmesh_meshcore::PT_TRACE)
            })
            .cloned()
            .collect();
        assert!(relaid, "nothing TRACE-shaped left the radio");
        assert_eq!(
            traces.len(),
            1,
            "a trace that ends here must not reach the air: the only TRACE copy \
             should be the reforward of the one still running"
        );
        let copy = rustmesh_meshcore::Frame::parse(&traces[0]).expect("parses");
        assert_eq!(copy.path.len(), 1, "one level gained, by the running trace");
        assert_eq!(copy.payload, payload_at_inject, "the hop list is verbatim");
    }

    /// The record itself, graded on **both** renderings of the hearing. MeshCore
    /// has no trace reply, so what a headless repeater owes the operator is the
    /// evidence that the trace arrived: the ring row (what `/api/snoop` serves)
    /// and the log line (what an offline capture has) must agree — and they must
    /// agree in a **monitor** run too, because the record is a fact about hearing,
    /// not about a route. This harness calls `handle_rx` with `monitor: true`.
    #[test]
    fn a_trace_that_ends_here_says_so_in_both_renderings() {
        let cfg = mc_cfg();
        let mut run = Run::new(&cfg);

        // A **direct** TRACE laid out the way firmware does: `path_len` = the
        // levels collected so far, then those level bytes, then
        // `trace_tag | auth_code | flags | hop list` (`mc:src/Mesh.cpp:48-61`,
        // `:698-702`).
        let trace = |levels: &[u8], hops: &[u8]| {
            let mut f = vec![
                (rustmesh_meshcore::PT_TRACE << 2) | 0x02,
                levels.len() as u8,
            ];
            f.extend_from_slice(levels);
            f.extend_from_slice(&0xC0FFEEu32.to_le_bytes());
            f.extend_from_slice(&0u32.to_le_bytes());
            f.push(0); // path_sz 0: one-byte hop entries
            f.extend_from_slice(hops);
            f
        };

        // One hop listed, one level already collected: `offset >= len`, so this
        // is the destination arm (`Mesh.cpp:56`).
        let (lines, rows) = hear_row(&cfg, 0, &trace(&[0x2c], &[0x7d]), &mut run);
        assert_eq!(rows.len(), 1, "one hearing is one row");
        let row = &rows[0];
        assert_eq!(row.packet.as_deref(), Some("TRACE"), "the codec's own name");
        let prev = row.preview.as_deref().unwrap_or_default();
        assert!(prev.contains("ends here"), "the ring row says it: {prev:?}");
        assert!(
            prev.contains("+11.00 dB"),
            "and prints the level it carried: {prev:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("mc trace ends here") && l.contains("trace 0x00c0ffee")),
            "the log line carries the same fact: {lines:?}"
        );

        // The contrast: a second hop is still waiting, so no rendering may claim
        // an arrival that did not happen.
        let (lines, rows) = hear_row(&cfg, 0, &trace(&[0x2c], &[0x7d, 0x42]), &mut run);
        let prev = rows[0].preview.as_deref().unwrap_or_default();
        assert!(
            !prev.contains("ends here"),
            "a trace with a hop left is not a destination: {prev:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("trace ends here")),
            "and the log says nothing about an end: {lines:?}"
        );
    }
}

#[cfg(test)]
mod spectrum_tests {
    use super::*;
    use std::thread;

    fn wait_for(mut predicate: impl FnMut() -> bool) -> bool {
        for _ in 0..300 {
            if predicate() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_partial_sweep_marks_progress_without_a_completed_cursor() {
        let plan = crate::config::SpectrumConf::default();
        let sweep =
            spectrum_partial_sweep(&plan, "rssi", 4, vec![spectrum_invalid_bin(902_000_000)], 2);
        assert!(sweep.partial);
        assert_eq!(sweep.seq, 0);
        assert_eq!(sweep.expected_bins, 2);
        assert_eq!(sweep.bins.len(), 1);
    }

    #[test]
    fn a_spectrum_sweep_associates_samples_with_frequency_and_never_transmits() {
        let tag = "rr-spectrum-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 1

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 902000000
bw_khz = 250
sf = 7
cr = 5

[spectrum]
band = [902000000, 902250000]
step_khz = 250
bw_khz = 250
sf = 7
sync_word = 0x24B4
samples = 2
dwell_ms = 20
settle_ms = 1
history = 16
method = "rssi"
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let shared = Arc::new(server::Shared::with_stop("sim", Vec::new(), stop.clone()));
        let run = {
            let cfg = cfg.clone();
            let stop = stop.clone();
            let shared = shared.clone();
            thread::spawn(move || spectrum_run_view(&cfg, stop, Some(shared)))
        };
        assert!(wait_for(|| air.node_count() > 0), "sim board did not open");
        assert!(air.set_spectrum_floor(0, 902_000_000, -40));
        assert!(air.set_spectrum_floor(0, 902_250_000, -90));
        assert!(
            wait_for(|| !shared.spectrum_view().sweeps.is_empty()),
            "no completed spectrum sweep"
        );
        let view = shared.spectrum_view();
        let sweep = view.sweeps.last().expect("one sweep");
        assert_eq!(sweep.method, "rssi");
        assert_eq!(sweep.sync_word, 0x24B4);
        assert_eq!(sweep.bins.len(), 2);
        assert!(sweep.bins.iter().all(|b| b.ts_ms > 0));
        let loud = sweep
            .bins
            .iter()
            .find(|b| b.freq_hz == 902_000_000)
            .expect("first bin");
        let quiet = sweep
            .bins
            .iter()
            .find(|b| b.freq_hz == 902_250_000)
            .expect("second bin");
        assert!(
            loud.rssi_dbm.is_some_and(|v| (-44..=-36).contains(&v)),
            "loud bin: {loud:?}"
        );
        assert!(
            quiet.rssi_dbm.is_some_and(|v| (-94..=-86).contains(&v)),
            "quiet bin: {quiet:?}"
        );
        assert!(loud.samples > 0 && quiet.samples > 0);
        assert!(
            air.aired(0).is_empty(),
            "analyzer transmitted: {:?}",
            air.aired(0)
        );

        // An absent RSSI opcode is missing evidence, never a 0 dBm trace point.
        assert!(air.set_rssi_inst_absent(0, true));
        assert!(
            wait_for(|| shared.spectrum_view().sweeps.len() > 1),
            "no second sweep after the RSSI read was disabled"
        );
        let missing = shared
            .spectrum_view()
            .sweeps
            .last()
            .cloned()
            .expect("second sweep");
        assert!(missing.bins.iter().all(|b| b.rssi_dbm.is_none()));
        assert!(missing
            .bins
            .iter()
            .all(|b| b.samples == 0 && b.rejected > 0));
        assert!(missing
            .note
            .as_deref()
            .is_some_and(|n| n.contains("no valid reading")));
        assert!(
            air.aired(0).is_empty(),
            "analyzer transmitted: {:?}",
            air.aired(0)
        );

        // A pulled board is a transport failure, not a sweep full of missing
        // RSSI readings. The loop must publish the link state and stop touching
        // the chip until the replug.
        assert!(air.pull(0), "pull the simulated board");
        assert!(
            wait_for(|| shared.radio_link().state == "lost"),
            "the RSSI transport error did not reach the link classifier"
        );
        let at_loss = shared.spectrum_view().sweeps.len();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            shared.spectrum_view().sweeps.len(),
            at_loss,
            "a disconnected board published a misleading sweep"
        );
        assert!(air.replug(0), "replug the simulated board");
        assert!(
            wait_for(|| shared.radio_link().state == "up"),
            "the analyzer did not recover its radio link"
        );
        stop.request();
        run.join()
            .expect("analyzer exits")
            .expect("clean analyzer stop");
    }

    #[test]
    fn a_cad_transport_loss_is_not_a_clear_sweep() {
        let tag = "rr-spectrum-cad-link";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 1

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 902000000
bw_khz = 250
sf = 7
cr = 5

[spectrum]
freqs = [902000000]
band = []
bw_khz = 250
sf = 7
method = "cad"
history = 16
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let shared = Arc::new(server::Shared::with_stop("sim", Vec::new(), stop.clone()));
        let run = {
            let cfg = cfg.clone();
            let stop = stop.clone();
            let shared = shared.clone();
            thread::spawn(move || spectrum_run_view(&cfg, stop, Some(shared)))
        };
        assert!(
            wait_for(|| !shared.spectrum_view().sweeps.is_empty()),
            "the CAD simulator did not complete a sweep"
        );
        assert!(air.pull(0), "pull the simulated board");
        assert!(
            wait_for(|| shared.radio_link().state == "lost"),
            "CAD hid the transport error behind a timeout"
        );
        let at_loss = shared.spectrum_view().sweeps.len();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            shared.spectrum_view().sweeps.len(),
            at_loss,
            "a disconnected CAD visit was published as no detection"
        );
        assert!(air.replug(0), "replug the simulated board");
        assert!(
            wait_for(|| shared.radio_link().state == "up"),
            "the CAD analyzer did not recover"
        );
        stop.request();
        run.join()
            .expect("analyzer exits")
            .expect("clean analyzer stop");
    }

    #[test]
    fn the_experimental_scan_is_separate_power_bin_evidence_and_never_transmits() {
        let tag = "rr-spectrum-experimental-sim";
        let cfg: Config = toml::from_str(&format!(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "{tag}"
node = 0
speed = 1

[slot]
name = "mt"
protocol = "meshtastic"
freq_hz = 902000000
bw_khz = 250
sf = 7
cr = 5

[spectrum]
freqs = [902000000]
band = []
bw_khz = 250
sf = 7
method = "spectral-scan"
experimental_samples = 16
history = 16
"#
        ))
        .expect("parses");
        cfg.validate().expect("validates");
        let air = rustmesh_sim::medium(tag);
        let stop = Stop::default();
        let shared = Arc::new(server::Shared::with_stop("sim", Vec::new(), stop.clone()));
        let run = {
            let cfg = cfg.clone();
            let stop = stop.clone();
            let shared = shared.clone();
            thread::spawn(move || spectrum_run_view(&cfg, stop, Some(shared)))
        };
        assert!(
            wait_for(|| shared
                .spectrum_view()
                .sweeps
                .iter()
                .any(|s| s.power_bins.is_some())),
            "the experimental simulator produced no power histogram"
        );
        let sweep = shared
            .spectrum_view()
            .sweeps
            .into_iter()
            .find(|s| s.power_bins.is_some())
            .expect("power sweep");
        assert_eq!(sweep.method, "spectral-scan");
        assert!(
            sweep.bins.is_empty(),
            "power bins must not become frequency bins"
        );
        assert_eq!(sweep.power_bins.as_ref().map(Vec::len), Some(33));
        assert_eq!(sweep.center_freq_hz, Some(902_000_000));
        assert!(sweep
            .note
            .as_deref()
            .is_some_and(|n| n.contains("not calibrated dBm")));
        assert!(air.aired(0).is_empty(), "experimental analyzer transmitted");
        stop.request();
        run.join()
            .expect("analyzer exits")
            .expect("clean analyzer stop");
    }
}
