//! Spectrum analyzer data types and pure planning helpers.
//!
//! The radio is owned by the engine. This module contains only the serialisable
//! sample contract and deterministic plan arithmetic shared by the engine, the
//! HTTP API, the websocket stream, and tests.

use serde::{Deserialize, Serialize};

/// Maximum number of completed sweeps retained for reconnecting clients. A
/// client that falls behind is told to resync instead of receiving an
/// unbounded backlog.
pub const SPECTRUM_CAP: usize = 256;
/// Experimental scans emit one row per center in a cycle. Keep enough rows for
/// a useful selected-center time waterfall instead of evicting a center between
/// cycles; RSSI/CAD retain the smaller limit above.
pub const EXPERIMENTAL_SPECTRUM_CAP: usize = 4096;

/// One frequency point in a swept RSSI or CAD sweep.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpectrumBin {
    pub freq_hz: u32,
    /// Daemon time when this bin finished, so a sequential sweep's timing is
    /// visible instead of being hidden behind one sweep-level timestamp.
    #[serde(default)]
    pub ts_ms: u64,
    /// Median of the valid instantaneous RSSI readings, in dBm. `None` means
    /// no valid reading, never a fabricated 0 dBm.
    pub rssi_dbm: Option<i16>,
    pub min_dbm: Option<i16>,
    pub max_dbm: Option<i16>,
    pub samples: u32,
    pub rejected: u32,
    /// CAD detection is a separate evidence type. It is `None` for an RSSI
    /// sweep and `Some(bool)` for a CAD sweep.
    pub detected: Option<bool>,
}

/// One sweep or an explicitly marked in-progress snapshot. A sweep is
/// sequential: it is not a simultaneous FFT frame. `sweep_id` identifies the
/// pass and `seq` is the completed-stream cursor (zero for a partial snapshot).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpectrumSweep {
    #[serde(default)]
    pub seq: u64,
    pub sweep_id: u64,
    /// Unix epoch milliseconds, using the daemon's clock.
    pub ts_ms: u64,
    /// `rssi`, `cad`, or `spectral-scan`.
    pub method: String,
    pub freq_start_hz: u32,
    pub freq_end_hz: u32,
    pub step_hz: u32,
    pub bw_khz: u32,
    pub sf: u8,
    pub sync_word: u16,
    pub bins: Vec<SpectrumBin>,
    /// The experimental patched scan returns 33 power-histogram bins, not
    /// frequency bins. Keep them separate from `bins` so the UI cannot draw
    /// them as though they were a frequency spectrum.
    pub power_bins: Option<Vec<u16>>,
    pub center_freq_hz: Option<u32>,
    pub note: Option<String>,
    /// A snapshot of a sweep still being measured. Partial snapshots are not
    /// entered in the completed-sweep ring or its cursor sequence.
    #[serde(default)]
    pub partial: bool,
    /// Number of frequency points the current sweep is expected to visit.
    #[serde(default)]
    pub expected_bins: usize,
}

/// The run's current plan and the bounded history behind it.
#[derive(Debug, Clone, Serialize)]
pub struct SpectrumView {
    /// Identifies this daemon process, including across a same-PID mode exec.
    /// Sweep cursors restart with the process, so clients must not merge rows
    /// from two different instances.
    pub instance: u64,
    pub active: bool,
    pub mode: String,
    pub plan: crate::config::SpectrumConf,
    /// The current in-progress sweep, if any. It is separate from `sweeps`,
    /// which remains the bounded completed-sweep history.
    pub current: Option<SpectrumSweep>,
    pub sweeps: Vec<SpectrumSweep>,
    pub cursor: u64,
    pub retained: usize,
    pub capacity: usize,
    pub truncated: bool,
    pub note: String,
}

/// Frequencies in a plan, in ascending order and without duplicates. The band
/// includes both edges; explicit `freqs` are added as well.
pub fn frequencies(conf: &crate::config::SpectrumConf) -> Vec<u32> {
    let mut out = std::collections::BTreeSet::new();
    out.extend(conf.freqs.iter().copied());
    if let Some(band) = conf.band.as_deref().filter(|b| b.len() == 2) {
        let step = u64::from(conf.step_khz) * 1000;
        let mut f = u64::from(band[0]);
        let end = u64::from(band[1]);
        while f <= end {
            if let Ok(hz) = u32::try_from(f) {
                out.insert(hz);
            }
            let Some(next) = f.checked_add(step.max(1)) else {
                break;
            };
            f = next;
        }
    }
    out.into_iter().collect()
}

/// Measurement methods in their execution order. `both` means an RSSI sweep
/// followed by a CAD sweep; the experimental path is deliberately exclusive.
pub fn methods(conf: &crate::config::SpectrumConf) -> Vec<&'static str> {
    match conf.method.as_str() {
        "cad" => vec!["cad"],
        "spectral-scan" => vec!["spectral-scan"],
        "both" => vec!["rssi", "cad"],
        _ => vec!["rssi"],
    }
}

/// Validate the analyzer-specific settings. The same function is used by
/// `Config::validate` and the start route, so a bad file cannot be hidden by a
/// different API path.
pub fn validate(conf: &crate::config::SpectrumConf) -> Result<(), String> {
    for &f in &conf.freqs {
        if !(150_000_000..=960_000_000).contains(&f) {
            return Err(format!(
                "[spectrum] freqs entry {f} Hz is outside 150–960 MHz"
            ));
        }
    }
    if let Some(band) = &conf.band {
        // `[]` is the explicit no-band spelling: it lets a frequencies-only
        // plan override the default band without another boolean in TOML.
        if !band.is_empty() && band.len() != 2 {
            return Err("[spectrum] band needs [] or exactly [start_hz, end_hz]".into());
        }
        if band.len() == 2 {
            if band[0] >= band[1] {
                return Err("[spectrum] band must ascend from low to high".into());
            }
            for &f in band {
                if !(150_000_000..=960_000_000).contains(&f) {
                    return Err(format!(
                        "[spectrum] band edge {f} Hz is outside 150–960 MHz"
                    ));
                }
            }
        }
    }
    if !(1..=500).contains(&conf.step_khz) {
        return Err("[spectrum] step_khz must be 1–500".into());
    }
    if !matches!(conf.bw_khz, 62 | 125 | 250 | 500) {
        return Err("[spectrum] bw_khz must be 62, 125, 250 or 500".into());
    }
    if !(5..=12).contains(&conf.sf) {
        return Err("[spectrum] sf must be 5–12".into());
    }
    if !(1..=64).contains(&conf.samples) {
        return Err("[spectrum] samples must be 1–64 per frequency".into());
    }
    if !(1..=10_000).contains(&conf.dwell_ms) {
        return Err("[spectrum] dwell_ms must be 1–10000".into());
    }
    if conf.settle_ms > 10_000 {
        return Err("[spectrum] settle_ms cannot exceed 10000".into());
    }
    if !(16..=SPECTRUM_CAP).contains(&conf.history) {
        return Err(format!(
            "[spectrum] history must be 16–{} sweeps",
            SPECTRUM_CAP
        ));
    }
    if !(16..=EXPERIMENTAL_SPECTRUM_CAP).contains(&conf.experimental_history) {
        return Err(format!(
            "[spectrum] experimental_history must be 16–{} center rows",
            EXPERIMENTAL_SPECTRUM_CAP
        ));
    }
    if !matches!(
        conf.method.as_str(),
        "rssi" | "cad" | "both" | "spectral-scan"
    ) {
        return Err("[spectrum] method must be rssi, cad, both or spectral-scan".into());
    }
    if conf.experimental_samples == 0 {
        return Err("[spectrum] experimental_samples must be greater than zero".into());
    }
    if frequencies(conf).is_empty() {
        return Err("[spectrum] needs at least one frequency in freqs and/or band".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conf() -> crate::config::SpectrumConf {
        crate::config::SpectrumConf::default()
    }

    #[test]
    fn band_includes_edges_and_explicit_frequencies_are_deduplicated() {
        let mut c = conf();
        c.band = Some(vec![902_000_000, 902_500_000]);
        c.step_khz = 250;
        c.freqs = vec![902_250_000, 903_000_000];
        assert_eq!(
            frequencies(&c),
            vec![902_000_000, 902_250_000, 902_500_000, 903_000_000]
        );
    }

    #[test]
    fn experimental_mode_is_exclusive_and_both_keeps_evidence_separate() {
        let mut c = conf();
        c.method = "both".into();
        assert_eq!(methods(&c), vec!["rssi", "cad"]);
        c.method = "spectral-scan".into();
        assert_eq!(methods(&c), vec!["spectral-scan"]);
    }

    #[test]
    fn validation_rejects_an_empty_plan_and_bad_method() {
        let mut c = conf();
        c.band = None;
        c.freqs.clear();
        assert!(validate(&c).is_err());
        c = conf();
        c.method = "fft".into();
        assert!(validate(&c).is_err());

        c = conf();
        c.band = Some(Vec::new());
        c.freqs = vec![902_000_000];
        assert!(
            validate(&c).is_ok(),
            "an explicit empty band is frequencies-only"
        );
        assert_eq!(frequencies(&c), vec![902_000_000]);

        c.history = SPECTRUM_CAP + 1;
        assert!(
            validate(&c).is_err(),
            "the configured history cannot exceed the ring's actual capacity"
        );
        c = conf();
        c.experimental_history = EXPERIMENTAL_SPECTRUM_CAP + 1;
        assert!(
            validate(&c).is_err(),
            "experimental history cannot exceed its center-row ring"
        );
    }
}
