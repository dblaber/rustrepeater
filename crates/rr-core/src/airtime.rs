//! LoRa symbol/airtime math (Semtech SX126x app-note formula) and a sliding
//! window duty budget.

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
    let bw_hz = bw_khz as f64 * 1000.0;
    let ts = 1_000.0 * (1u64 << sf) as f64 / bw_hz; // symbol time, ms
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

    pub fn used(&mut self, now: std::time::Instant) -> std::time::Duration {
        self.prune(now);
        self.used.iter().map(|&(_, d)| d).sum()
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
