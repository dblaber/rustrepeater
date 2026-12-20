//! Pure coverage math for the round-robin dwell scan (PLAN §3a).
//!
//! A single radio cannot listen to two frequencies at once; the scan loop
//! time-slices RX dwells across the slots. A frame on slot `i` is heard only
//! if it starts inside that slot's dwell *and* stays inside the window
//! (dwell − airtime), so the per-slot heard fraction is:

//! ```text
//! cycle      = sum(dwell_i) + switch overhead
//! window_i  = max(0, dwell_i − airtime_i(frame))
//! coverage_i = window_i / cycle
//! ```
//!
//! Two facts every bench owner needs, and neither is fixed by a bigger dwell:
//!
//! 1. **A dwell shorter than the frame is blind.** With a 128-byte frame at
//!    SF11/250 (~2.0 s) a 1500 ms dwell heard nothing at all, however lucky.
//! 2. **A frame starting in the last (airtime) ms of a dwell is lost.** The
//!    dwell itself is the bound, not the "missed" slots — you cannot fix that
//!    with a longer dwell either, because the window is dwell − airtime and
//!    grows linearly while the cycle grows linearly with it.
//!
//! The honest fix is dwell ≥ airtime of the largest frame you expect, and a
//! plan that is small enough that the cycle is dominated by the dwells rather
//! than by the switch cost. This module computes those numbers; [`report`]
//! prints them.

use crate::config::Slot;

/// Switch cost per dwell step, best-effort: `standby_rc` + `set_rf_frequency`
/// + `set_lora_params` + `enter_rx` over USB, measured ~10–15 ms on this bench.
pub const SWITCH_OVERHEAD_MS: u64 = 15;

/// One slot's coverage line.
#[derive(Debug, Clone)]
pub struct SlotCoverage {
    /// Slot name.
    pub name: String,
    /// Expected airtime of the modeled frame, in milliseconds.
    pub airtime_ms: u64,
    /// The slot's dwell in milliseconds.
    pub dwell_ms: u64,
    /// How much of the dwell a frame can start in and still complete:
    /// `max(0, dwell − airtime)`.
    pub window_ms: u64,
    /// `window / cycle` — the fraction of the cycle this slot can hear a
    /// frame starting anywhere in the cycle.
    pub coverage_pct: f64,
}

/// The whole plan's coverage in one pass.
pub struct Coverage {
    /// Total measured cycle, dwells + switch overhead.
    pub cycle_ms: u64,
    /// Per-slot lines, in plan order.
    pub slots: Vec<SlotCoverage>,
}

/// Compute the coverage of a plan at the given frame size.
pub fn coverage(slots: &[&Slot], frame_bytes: usize) -> Coverage {
    let cycle = cycle_ms(slots, SWITCH_OVERHEAD_MS);
    let lines = slots
        .iter()
        .map(|s| {
            let airtime = s.frame_airtime_ms(frame_bytes);
            let dwell = s.dwell_ms();
            let window = dwell.saturating_sub(airtime);
            SlotCoverage {
                name: s.name.clone(),
                airtime_ms: airtime,
                dwell_ms: dwell,
                window_ms: window,
                coverage_pct: if cycle > 0 {
                    100.0 * window as f64 / cycle as f64
                } else {
                    0.0
                },
            }
        })
        .collect();
    Coverage {
        cycle_ms: cycle,
        slots: lines,
    }
}

/// One-line-per-slot human-readable report.
pub fn report(cov: &Coverage) -> String {
    let mut lines = vec![format!(
        "coverage: cycle={}ms, frame airtime varies per slot",
        cov.cycle_ms
    )];
    for s in &cov.slots {
        lines.push(format!(
            "  {} | airtime={}ms dwell={}ms window={}ms coverage={:.1}%",
            s.name, s.airtime_ms, s.dwell_ms, s.window_ms, s.coverage_pct
        ));
    }
    lines.join("\n")
}

/// The full cycle time of a plan at the given switch overhead.
pub fn cycle_ms(slots: &[&Slot], overhead_ms: u64) -> u64 {
    let n = slots.len();
    let dwells: u64 = slots.iter().map(|s| s.dwell_ms()).sum();
    dwells + (n as u64) * overhead_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(protocol: &str, sf: u8, bw_khz: u32, dwell: Option<u64>) -> Slot {
        Slot {
            name: format!("test-{protocol}-{sf}"),
            protocol: protocol.into(),
            freq_hz: 910_525_000,
            bw_khz,
            sf,
            cr: 5,
            preamble: None,
            sync_word: None,
            ldro: None,
            dwell_ms: dwell,
            radio: None,
            duty_pct: None,
            role: None,
            relay: None,
            identities: None,
            identity: None,
        }
    }

    #[test]
    fn an_mt_slot_dwells_around_two_seconds() {
        let s = slot("meshtastic", 11, 250, None);
        // 128 B at SF11/250 = ~2.0 s; the default adds headroom and a floor.
        assert!(s.dwell_ms() >= 2200, "dwell {} ms", s.dwell_ms());
        assert!(s.dwell_ms() < 4000, "dwell {} ms", s.dwell_ms());
    }

    #[test]
    fn an_mc_sf7_slot_dwells_well_under_the_mt_default() {
        let s = slot("meshcore", 7, 62, None);
        // SF7/62.5k, 128 B: ~0.8 s; + headroom.
        assert!(s.dwell_ms() >= 1000, "dwell {} ms", s.dwell_ms());
        assert!(s.dwell_ms() < 1600, "dwell {} ms", s.dwell_ms());
    }

    #[test]
    fn a_too_short_dwell_makes_the_window_zero() {
        let s = slot("meshtastic", 11, 250, Some(1500));
        // 128 B at SF11/250 is ~2.0 s — a 1500 ms dwell is blind for that frame.
        assert_eq!(s.dwell_ms(), 1500);
        let cov = coverage(&[&s], 128);
        assert_eq!(cov.slots[0].window_ms, 0, "the window must be 0");
        assert_eq!(cov.slots[0].coverage_pct, 0.0);
    }

    #[test]
    fn the_coverage_window_is_dwell_minus_airtime() {
        let s = slot("meshcore", 7, 62, Some(1500));
        let air = s.frame_airtime_ms(128);
        let cov = coverage(&[&s], 128);
        assert_eq!(cov.slots[0].airtime_ms, air);
        assert_eq!(cov.slots[0].window_ms, 1500u64.saturating_sub(air));
    }

    #[test]
    fn the_cycle_is_the_dwells_plus_switch_overhead() {
        let a = slot("meshtastic", 11, 250, Some(2000));
        let b = slot("meshcore", 7, 62, Some(1000));
        let cov = coverage(&[&a, &b], 128);
        assert_eq!(cov.cycle_ms, 3000 + 2 * SWITCH_OVERHEAD_MS);
    }

    #[test]
    fn the_report_states_the_cycle() {
        let a = slot("meshtastic", 11, 250, None);
        let cov = coverage(&[&a], 128);
        assert!(report(&cov).contains("cycle="));
        assert!(report(&cov).contains("window="));
    }

    #[test]
    fn the_report_labels_airtime_and_dwell_the_right_way_round() {
        // A transposed argument list once printed dwell as airtime; pin both
        // numbers to their labels rather than just their presence.
        let s = slot("meshtastic", 11, 250, Some(5000));
        let cov = coverage(&[&s], 128);
        let air = s.frame_airtime_ms(128);
        let line = report(&cov);
        assert!(
            line.contains(&format!("airtime={air}ms dwell=5000ms")),
            "report was {line:?}"
        );
        assert!(line.contains(&format!("window={}ms", 5000 - air)));
    }
}
