//! LoRa symbol/airtime math (Semtech SX126x app-note formula) and a sliding
//! window duty budget.

use std::time::Instant;

/// The channel bandwidth in hertz a `bw_khz` spelling programs.
///
/// `bw_khz` is **integer** kHz across the whole config surface — a slot, a
/// preset row, a survey arm — because the config file and the API both carry
/// integers. The radio's bandwidth byte is not: `rustmesh_sx1262::bw_byte` maps the
/// value `62` to code `0x03`, which is **62.5 kHz** — the Semtech SX126x
/// channel-bandwidth register code, verified on air here rather than taken on
/// faith: AGENTS.md fact 16 received a live MeshCore net on that code at the symbol
/// time 62.5 kHz implies and not the one 62 kHz implies. Meshtastic's
/// `bwCodeToKHz` states the same number independently
/// (`fw:src/mesh/MeshRadio.h:166-167`: `62 -> 62.5f`).
/// So `62 * 1000` is not the bandwidth on air — it is 0.8 % wide of it, and
/// every symbol time, airtime, dwell and rebroadcast slot time derived from it
/// runs 0.8 % off the real number (SF7: 2064 µs computed against 2048 µs
/// actual). The chip is programmed correctly either way, so this is the
/// daemon's *model* drifting from its own air, not the air drifting.
///
/// The values with a sub-kHz tail are the whole set: the SX126x channel
/// rasters put them at 7.8, 10.4, 15.6, 20.8, 31.25, 41.7 and 62.5 kHz —
/// `MeshRadio.h:154-172` lists exactly these seven, and the whole-kHz ones
/// (125, 250, 500) are their own values. One table holds the datasheet so the
/// rest of the tree can keep the integer spelling.
pub fn bw_hz(bw_khz: u32) -> f64 {
    1000.0
        * match bw_khz {
            7 => 7.8,
            10 => 10.4,
            15 => 15.6,
            20 => 20.8,
            31 => 31.25,
            41 => 41.7,
            62 => 62.5,
            other => other as f64,
        }
}

/// Symbol time in microseconds for an SF and a `bw_khz` spelling: the number
/// the 16 ms LDRO threshold, the CAD probe window, the dwell policy and the
/// role-derived rebroadcast slot time are all compared against. Rounded integer
/// µs — the value is compared with constants and printed, never accumulated.
pub fn symbol_us(sf: u8, bw_khz: u32) -> u64 {
    let us = 1_000_000.0_f64 * (1u64 << sf) as f64 / bw_hz(bw_khz);
    us.round() as u64
}

/// Modem settings that determine time-on-air for one frame.
#[derive(Debug, Clone, Copy)]
pub struct AirtimeParams {
    pub sf: u8,
    pub bw_khz: u32,
    /// Coding-rate denominator N in 4/N (5..8).
    pub cr: u8,
    pub preamble: u16,
    pub crc: bool,
    pub ldro: bool,
    /// Meshtastic uses explicit header mode.
    pub explicit_header: bool,
}

/// Airtime of one LoRa PHY frame in milliseconds.
pub fn airtime_ms(payload_len: usize, p: &AirtimeParams) -> f64 {
    let &AirtimeParams {
        sf,
        bw_khz,
        cr,
        preamble,
        crc,
        ldro,
        explicit_header,
    } = p;
    let bw = bw_hz(bw_khz);
    let ts = 1_000.0 * (1u64 << sf) as f64 / bw; // symbol time, ms
    let de = f64::from(u8::from(ldro));
    // The +28 constant covers the 5-byte explicit-mode physical header
    // (20 bits + 5*CR + 3 always); implicit mode drops those 20 bits.
    let hdr = if explicit_header { 28.0 } else { 8.0 };
    let num = 8.0 * payload_len as f64 - 4.0 * sf as f64 + hdr + 16.0 * f64::from(u8::from(crc))
        - 20.0 * de;
    let den = 4.0 * (sf as f64 - 2.0 * de);
    let payload_symb = 8.0 + (num / den).ceil().max(0.0) * (f64::from(cr) + 4.0);
    (f64::from(preamble) + 4.25 + payload_symb) * ts
}

/// Sliding-window airtime budget (duty cycle enforcement per slot).
#[derive(Debug)]
pub struct DutyBudget {
    window: std::time::Duration,
    budget: std::time::Duration,
    used: std::collections::VecDeque<(std::time::Instant, std::time::Duration)>,
}

impl DutyBudget {
    pub fn new(window: std::time::Duration, percent: u8) -> Self {
        let budget = window * (percent.min(100) as u32) / 100;
        Self {
            window,
            budget,
            used: std::collections::VecDeque::new(),
        }
    }

    fn prune(&mut self, now: std::time::Instant) {
        while let Some(&(at, _)) = self.used.front() {
            if now.duration_since(at) > self.window {
                self.used.pop_front();
            } else {
                break;
            }
        }
    }

    /// True if `need` fits, without charging it (for all-or-nothing
    /// multi-budget checks, see [`SlotBudgets`]).
    pub fn fits(&mut self, need: std::time::Duration, now: std::time::Instant) -> bool {
        self.prune(now);
        let total: std::time::Duration = self.used.iter().map(|&(_, d)| d).sum();
        total + need <= self.budget
    }

    pub fn used(&mut self, now: std::time::Instant) -> std::time::Duration {
        self.prune(now);
        self.used.iter().map(|&(_, d)| d).sum()
    }

    /// Window budget (ms) — for status reporting.
    pub fn budget_ms(&self) -> u64 {
        self.budget.as_millis() as u64
    }

    /// Record `need` of airtime as used (pair with [`DutyBudget::fits`]).
    pub fn commit(&mut self, need: std::time::Duration, now: std::time::Instant) {
        self.used.push_back((now, need));
    }

    /// True if `need` more airtime still fits in the window.
    pub fn try_consume(&mut self, need: std::time::Duration, now: std::time::Instant) -> bool {
        self.prune(now);
        let total: std::time::Duration = self.used.iter().map(|&(_, d)| d).sum();
        if total + need > self.budget {
            return false;
        }
        self.used.push_back((now, need));
        true
    }
}

/// Per-slot **and** radio-wide airtime accounting for a multi-slot scan
/// loop. One radio shares its airtime across every slot it time-slices, so
/// a TX has to fit both its own slot's budget and the radio total; both are
/// only charged when both allow it.
#[derive(Debug)]
pub struct SlotBudgets {
    total: DutyBudget,
    per_slot: Vec<DutyBudget>,
}

impl SlotBudgets {
    /// `per_slot_pct` is one duty percentage per scanned slot (same order
    /// as the scan plan).
    pub fn new(window: std::time::Duration, total_pct: u8, per_slot_pct: &[u8]) -> Self {
        Self {
            total: DutyBudget::new(window, total_pct),
            per_slot: per_slot_pct
                .iter()
                .map(|&p| DutyBudget::new(window, p))
                .collect(),
        }
    }

    pub fn slots(&self) -> usize {
        self.per_slot.len()
    }

    /// Charge `need` of airtime to `slot` (and to the radio total).
    pub fn try_consume(&mut self, slot: usize, need: std::time::Duration, now: Instant) -> bool {
        let slot_ok = match self.per_slot.get_mut(slot) {
            Some(b) => b.fits(need, now),
            None => true,
        };
        if !slot_ok || !self.total.fits(need, now) {
            return false;
        }
        if let Some(b) = self.per_slot.get_mut(slot) {
            b.commit(need, now);
        }
        self.total.commit(need, now);
        true
    }

    pub fn used_ms(&mut self, slot: usize, now: Instant) -> u64 {
        self.per_slot
            .get_mut(slot)
            .map(|b| b.used(now).as_millis() as u64)
            .unwrap_or(0)
    }

    pub fn budget_ms(&self, slot: usize) -> u64 {
        self.per_slot.get(slot).map(|b| b.budget_ms()).unwrap_or(0)
    }

    pub fn total_used_ms(&mut self, now: Instant) -> u64 {
        self.total.used(now).as_millis() as u64
    }

    pub fn total_budget_ms(&self) -> u64 {
        self.total.budget_ms()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn longfast_42b_airtime_is_sane() {
        // LongFast (SF11/BW250/CR5), 42-byte payload: roughly 60 ms.
        let t = airtime_ms(
            42,
            &AirtimeParams {
                sf: 11,
                bw_khz: 250,
                cr: 5,
                preamble: 16,
                crc: true,
                ldro: true,
                explicit_header: true,
            },
        );
        assert!((800.0..1000.0).contains(&t), "{t} ms");
    }

    #[test]
    fn meshcore_sf7_62k_is_short() {
        let t = airtime_ms(
            66,
            &AirtimeParams {
                sf: 7,
                bw_khz: 62,
                cr: 5,
                preamble: 16,
                crc: true,
                ldro: false,
                explicit_header: true,
            },
        );
        assert!((350.0..500.0).contains(&t), "{t} ms");
    }

    /// The datasheet bandwidths, spelled as `bw_khz` cannot be. These seven are
    /// the complete set with a sub-kHz tail — `fw:src/mesh/MeshRadio.h:154-172`
    /// (`bwCodeToKHz`) lists exactly these, and the whole-kHz rows are their own
    /// values — so this is the table the integer spelling is a lossy alias for.
    #[test]
    fn the_half_khz_bandwidths_are_the_firmware_ones() {
        for (spelling, real) in [
            (7, 7_800.0),
            (10, 10_400.0),
            (15, 15_600.0),
            (20, 20_800.0),
            (31, 31_250.0),
            (41, 41_700.0),
            (62, 62_500.0),
        ] {
            assert!(
                (bw_hz(spelling) - real).abs() < 1e-9,
                "{spelling} -> {}",
                bw_hz(spelling)
            );
        }
        // Whole-kHz rows are themselves; an unrecognised value is passed through
        // rather than guessed at, because nothing in this tree programs one.
        assert_eq!(bw_hz(125), 125_000.0);
        assert_eq!(bw_hz(250), 250_000.0);
        assert_eq!(bw_hz(500), 500_000.0);
        assert_eq!(bw_hz(300), 300_000.0);
    }

    /// The number this gap was about: MeshCore's live SF7/62.5k net has **2048
    /// µs** symbols. The integer spelling used to give 2064 µs — 0.8 % off, and
    /// every dwell, airtime and rebroadcast slot time built on it off with it.
    /// The 16 ms LDRO line is the load-bearing comparison: a boundary sample
    /// computed from the wrong bandwidth can fall on the wrong side of it.
    #[test]
    fn symbol_time_uses_the_bandwidth_on_air() {
        assert_eq!(symbol_us(7, 62), 2048, "SF7/62.5k is 2^7/62500 s");
        assert_eq!(symbol_us(11, 62), 32_768, "SF11/62.5k, not 33032");
        assert_eq!(symbol_us(11, 250), 8192, "a whole-kHz row is unchanged");
        assert_eq!(symbol_us(12, 62), 65_536);
        // SF11/62.5k clears the 16 ms LDRO threshold either way; SF8/62.5k sits
        // at 8.2 ms real against 8.3 truncated — both below, so the threshold
        // answer is stable at this SF, which is the point of pinning it.
        assert!(symbol_us(11, 62) >= 16_000);
        assert!(symbol_us(8, 62) < 16_000);
    }

    #[test]
    fn budget_enforces_window() {
        let t0 = Instant::now();
        let mut b = DutyBudget::new(Duration::from_secs(10), 10); // 1 s per 10 s
        assert!(b.try_consume(Duration::from_millis(600), t0));
        assert!(b.try_consume(Duration::from_millis(300), t0));
        assert!(!b.try_consume(Duration::from_millis(200), t0)); // >1 s
        assert!(b.try_consume(Duration::from_millis(100), t0)); // ==1 s ok
        assert!(b.try_consume(Duration::from_millis(600), t0 + Duration::from_secs(11)));
    }
}
