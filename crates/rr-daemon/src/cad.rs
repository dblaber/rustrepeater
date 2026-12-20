//! The scanner's planning half: how many CAD symbols each slot gets so that
//! one whole pass fits inside the shortest preamble.
//!
//! Shape and constants are yayrf's (`cad_symbols_for` / `plan_cad`), with one
//! difference this bench forces: yayrf prices a visit as
//! `(n + 1.75) symbols + 1 ms` on an nRF52, but a CH341 visit also pays USB
//! commands and the TCXO start, so the planner works from measured
//! milliseconds (`rspike --cad-cost`) rather than scaling their constant.
//! With the verified 5 ms TCXO delay the measured visit is
//! `VISIT_FIXED_MS + (n + tail) * symbol_ms`, which is what makes a two-slot
//! plan fit (MT SF11 2 sym + MC SF7/62 2 sym ≈ 54 ms inside 65.5 ms).

use crate::config::{symbol_us, Slot};

/// Fixed part of one visit, milliseconds: retune from the other slot, standby
/// prelude, `SetCadParams`, IRQ/DIO setup and USB turnaround, plus the 5 ms
/// TCXO start every CAD pays (it returns the chip to STBY_RC).
pub const VISIT_FIXED_MS: f32 = 11.0;

/// Detection tail beyond the configured symbols, in symbol times. Fitted from
/// the bench table: ~1.1 symbol of extra CAD time at every preset measured,
/// which is why a scan visit is not exactly `n * symbol`.
pub const CAD_TAIL_SYMBOLS: f32 = 1.1;

/// Margin kept under the shortest preamble, in milliseconds. A cycle needs to
/// finish *before* the shortest preamble does, or a frame that starts just
/// after a visit is scanned away before it can be caught.
pub const CYCLE_MARGIN_MS: f32 = 3.0;

/// RadioLib's per-SF default: 4 symbols from SF9 up (2 gives too many false
/// alarms there), 2 below. This is yayrf's rule; the planner below is
/// allowed to halve it to fit the cycle.
pub fn symbols_for(sf: u8) -> u8 {
    if sf >= 9 {
        4
    } else {
        2
    }
}

/// Longest preamble a wake-up probe waits out, in symbols — yayrf's
/// `WAKE_PREAMBLE_MAX` (their scanner allows 800; the helper keeps a margin).
pub const WAKE_PREAMBLE_MAX: u16 = 790;

/// Preamble symbols a frame needs to be caught by a receiver that probes its
/// slot every `every_ms` — yayrf's `wake_preamble`: one probe interval, plus
/// a probe's postponement and CAD (about 10 ms), plus symbols for the receiver
/// to lock after the CAD. Never shorter than the slot's own preamble, and
/// capped at [`WAKE_PREAMBLE_MAX`].
///
/// This is a *sender-side* number: a node transmitting on a wake slot must use
/// a preamble at least this long, or a frame starting between two probes is
/// missed. The daemon is the receiver here, and the number sizes the wake
/// probe's header deadline — the wait a detection affords before a frame that
/// never produced a header is given up on.
pub fn wake_preamble(symbol_us: u64, preamble: u16, every_ms: u16) -> u16 {
    let sym = symbol_us.max(1);
    let n = (u64::from(every_ms) * 1000 + 10_000).div_ceil(sym) + 12;
    (n.min(WAKE_PREAMBLE_MAX as u64) as u16).max(preamble)
}

/// Cost of one visit to `slot` with `symbols` CAD symbols, in milliseconds.
pub fn visit_ms(slot: &Slot, symbols: u8) -> f32 {
    let sym = symbol_us(slot.sf, slot.bw_khz) as f32 / 1000.0;
    VISIT_FIXED_MS + (symbols as f32 + CAD_TAIL_SYMBOLS) * sym
}

/// Time the chip is deaf to the slot's own airframe while it is on another
/// slot: one preamble plus the explicit header that follows it.
fn preamble_ms(slot: &Slot) -> f32 {
    symbol_us(slot.sf, slot.bw_khz) as f32 / 1000.0 * slot.preamble() as f32
}

/// The planner's answer: symbols per slot, whether the cycle fits, and the
/// numbers the startup banner prints.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub symbols: Vec<u8>,
    pub fits: bool,
    /// Sum of the visits, milliseconds.
    pub cycle_ms: f32,
    /// Shortest preamble among the slots, milliseconds.
    pub preamble_ms: f32,
}

impl Plan {
    /// What the cycle may spend and still fit under the shortest preamble.
    pub fn budget_ms(&self) -> f32 {
        (self.preamble_ms - CYCLE_MARGIN_MS).max(0.0)
    }

    /// One line for the startup banner, plus the reason when it does not fit.
    pub fn report(&self) -> String {
        let syms: Vec<String> = self.symbols.iter().map(|n| format!("{n}")).collect();
        let verdict = if self.fits {
            "fits within preamble".to_string()
        } else {
            format!(
                "does not fit ({:.0} ms > {:.0} ms budget; one-symbol CAD visits can still miss preambles that start after a visit)",
                self.cycle_ms,
                self.budget_ms()
            )
        };
        format!(
            "CAD scan: symbols [{}] · cycle {:.0} ms · shortest preamble {:.0} ms — {}",
            syms.join(", "),
            self.cycle_ms,
            self.preamble_ms,
            verdict
        )
    }
}

/// The startup banner line for wake mode: both roles, the probe's shape and
/// the cadence in force. Wake mode replaces the round-robin cycle with one
/// continuously received slot, so this prints instead of [`Plan::report`].
pub fn wake_report(
    main: &Slot,
    wake: &Slot,
    probe_ms: u16,
    active_ms: u16,
    timeout_s: u16,
) -> String {
    format!(
        "scan wake: continuous {}@{} SF{}/{}k, probe {}@{} SF{}/{}k ({} cad sym) \
         every {} ms (active {} ms, timeout {} s)",
        main.name,
        main.freq_hz,
        main.sf,
        main.bw_khz,
        wake.name,
        wake.freq_hz,
        wake.sf,
        wake.bw_khz,
        symbols_for(wake.sf),
        probe_ms,
        active_ms,
        timeout_s
    )
}

/// yayrf's `plan_cad`: start from the per-SF default and halve the costliest
/// slot's CAD until the cycle fits the shortest preamble or every CAD is one
/// symbol. One slot always "fits" — a single slot is received continuously
/// and no scan cycle exists.
pub fn plan(slots: &[&Slot]) -> Plan {
    let mut symbols: Vec<u8> = slots.iter().map(|s| symbols_for(s.sf)).collect();
    let preamble = slots
        .iter()
        .map(|s| preamble_ms(s))
        .fold(f32::INFINITY, f32::min);
    let preamble = if preamble.is_finite() { preamble } else { 0.0 };

    let cycle = |sym: &[u8]| -> f32 { slots.iter().zip(sym).map(|(s, n)| visit_ms(s, *n)).sum() };

    if slots.len() < 2 {
        let cycle_ms = cycle(&symbols);
        return Plan {
            symbols,
            fits: true,
            cycle_ms,
            preamble_ms: preamble,
        };
    }

    let mut fits = false;
    loop {
        let total = cycle(&symbols);
        if total <= (preamble - CYCLE_MARGIN_MS).max(0.0) {
            fits = true;
            break;
        }
        // Halve the costliest slot that can still be halved.
        let mut worst: Option<(usize, f32)> = None;
        for (i, (s, n)) in slots.iter().zip(&symbols).enumerate() {
            if *n <= 1 {
                continue;
            }
            let cost = visit_ms(s, *n);
            if worst.is_none_or(|(_, w)| cost > w) {
                worst = Some((i, cost));
            }
        }
        match worst {
            Some((i, _)) => symbols[i] /= 2,
            None => break,
        }
    }

    let cycle_ms = cycle(&symbols);
    Plan {
        symbols,
        fits,
        cycle_ms,
        preamble_ms: preamble,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(name: &str, protocol: &str, freq_hz: u32, sf: u8, bw_khz: u32, preamble: u16) -> Slot {
        Slot {
            name: name.into(),
            protocol: protocol.into(),
            freq_hz,
            sf,
            bw_khz,
            cr: 5,
            preamble: Some(preamble),
            sync_word: None,
            ldro: None,
            dwell_ms: None,
            radio: None,
            duty_pct: None,
            role: None,
            relay: None,
            identities: None,
            identity: None,
        }
    }

    /// The bench's two slots: Meshtastic 906.875/SF11/250 and MeshCore
    /// 910.525/SF7/62.5 — the pair the standing config scans.
    fn bench() -> (Slot, Slot) {
        (
            slot("mt", "meshtastic", 906_875_000, 11, 250, 16),
            slot("mc", "meshcore", 910_525_000, 7, 62, 32),
        )
    }

    #[test]
    fn a_two_slot_bench_cycle_halves_the_sf11_slot_and_fits() {
        let (mt, mc) = bench();
        let p = plan(&[&mt, &mc]);
        // yayrf's 4 symbols on SF11 plus 2 on SF7/62 do not fit the SF7
        // preamble; the planner halves the SF11 slot to 2.
        assert_eq!(p.symbols, vec![2, 2]);
        assert!(p.fits, "{}", p.report());
        assert!(p.cycle_ms <= p.budget_ms() + 0.001);
        assert!(p.cycle_ms > 45.0 && p.cycle_ms < 60.0, "{}", p.cycle_ms);
    }

    #[test]
    fn four_sf11_symbols_alone_would_not_fit() {
        // Proves the planner is doing work: without halving, SF11 4 symbols
        // costs more than the whole SF7 preamble.
        let (mt, _) = bench();
        let p4 = visit_ms(&mt, 4);
        let p2 = visit_ms(&mt, 2);
        assert!(p4 > 32.7, "SF11/250 x4 = {p4} ms");
        assert!(p4 > p2 * 1.4);
    }

    #[test]
    fn one_slot_is_always_continuous_rx() {
        let (mt, _) = bench();
        let p = plan(&[&mt]);
        assert!(p.fits);
        assert_eq!(p.symbols, vec![symbols_for(mt.sf)]);
        assert!(p.report().contains("CAD scan"));
    }

    #[test]
    fn visit_cost_matches_the_bench_measurements() {
        let (mt, mc) = bench();
        // rspike --cad-cost medians with the 5 ms TCXO delay.
        assert!(
            (visit_ms(&mt, 1) - 28.0).abs() < 2.5,
            "{}",
            visit_ms(&mt, 1)
        );
        assert!((visit_ms(&mt, 2) - 36.2).abs() < 2.5);
        assert!(
            (visit_ms(&mc, 1) - 16.3).abs() < 2.5,
            "{}",
            visit_ms(&mc, 1)
        );
    }

    /// yayrf's own vector, ported: SF10/500 kHz has 2.048 ms symbols, so a
    /// 100 ms interval needs 66 symbols and a 1000 ms one 506.
    #[test]
    fn wake_preamble_covers_the_probe_interval() {
        let sym = symbol_us(10, 500);
        assert_eq!(sym, 2048);
        assert_eq!(wake_preamble(sym, 16, 100), 66);
        assert!(u64::from(wake_preamble(sym, 16, 100)) * sym > 110_000);
        assert_eq!(wake_preamble(sym, 16, 1000), 506);
        // Capped where the probe stops waiting; never under the slot's own.
        assert_eq!(wake_preamble(sym, 16, 5000), WAKE_PREAMBLE_MAX);
        assert_eq!(wake_preamble(symbol_us(12, 125), 16, 50), 16);
    }

    /// The bench's MeshCore wake slot: SF7/62.5k has 2.048 ms symbols and a
    /// 32-symbol preamble, so the idle (1000 ms) and active (200 ms) cadences
    /// size the wait differently, and the active one stays above the slot's
    /// own preamble.
    #[test]
    fn wake_preamble_on_the_bench_meshcore_slot() {
        let sym = symbol_us(7, 62);
        assert_eq!(sym, 2048);
        let idle = wake_preamble(sym, 32, 1000);
        let active = wake_preamble(sym, 32, 200);
        assert_eq!(idle, 506);
        assert_eq!(active, 115);
        assert!(
            active > 32,
            "the active window still covers a stock preamble"
        );
        assert!(idle > active);
        // A slot whose own preamble is longer than the computed wait keeps it.
        assert_eq!(wake_preamble(sym, 600, 50), 600);
    }

    /// The banner names both roles and the cadence — the one line an operator
    /// reads to learn which slot is which.
    #[test]
    fn wake_report_names_both_roles() {
        let (mt, mc) = bench();
        let line = wake_report(&mt, &mc, 1000, 200, 60);
        assert!(line.starts_with("scan wake: continuous mt"), "{line}");
        assert!(line.contains("probe mc@910525000 SF7/62k"), "{line}");
        assert!(
            line.contains("every 1000 ms (active 200 ms, timeout 60 s)"),
            "{line}"
        );
    }
}
