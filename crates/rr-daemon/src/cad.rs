//! The scanner's planning half: how many CAD symbols each slot gets so that
//! one whole pass fits inside the shortest preamble.
//!
//! Shape and constants are yayrf's (`cad_symbols_for` / `plan_cad`), with one
//! difference this bench forces: yayrf prices a visit as
//! `(n + 1.75) symbols + 1 ms` on an nRF52, but a CH341 visit also pays USB
//! commands and the TCXO start, so the planner works from measured
//! milliseconds (`rr-spike --cad-cost`) rather than scaling their constant.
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
            "fits".to_string()
        } else {
            format!(
                "does NOT fit ({:.0} ms > {:.0} ms budget; every CAD is 1 symbol and the \
                 scanner will still miss preambles that start after a visit)",
                self.cycle_ms,
                self.budget_ms()
            )
        };
        format!(
            "scan cad: symbols [{}] cycle {:.0} ms vs shortest preamble {:.0} ms — {}",
            syms.join(", "),
            self.cycle_ms,
            self.preamble_ms,
            verdict
        )
    }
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
        assert!(p.report().contains("scan cad"));
    }

    #[test]
    fn visit_cost_matches_the_bench_measurements() {
        let (mt, mc) = bench();
        // rr-spike --cad-cost medians with the 5 ms TCXO delay.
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
}
