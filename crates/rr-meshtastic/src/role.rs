//! Meshtastic device roles — the firmware's rebroadcast timing model.
//!
//! Ports `RadioInterface` (`computeSlotTimeMsec`, `getTxDelayMsecWeighted`,
//! `getTxDelayMsecWeightedWorst`, `getCWsize`, `shouldRebroadcastEarlyLikeRouter`)
//! and the dupe handling in `FloodingRouter::perhapsCancelDupe` from
//! `references/firmware` (Meshtastic 2.x): four roles — CLIENT, CLIENT_MUTE,
//! ROUTER, ROUTER_LATE — with the same slot-time math, CW sizing and early/late
//! window. `CLIENT_MUTE` is the one that does not rebroadcast at all
//! (`FloodingRouter::isRebroadcaster`, `:167-170`), so it has no delay of its
//! own; the engine records the hearing and stops before the queue.
//!
//! Deviations from firmware (documented, behavioural):
//! - `getCWsize` clamps its result to `[CW_MIN, CW_MAX]`. Firmware applies no
//!   clamp, and the computed value is only used as an exponent-ish scale, so the
//!   clamp never fires for any SNR the real receiver can report.
//! - The firmware's `random(a, b)` uses `b - a` as the modulus; our `roll`
//!   helper does the same (see [`tx_delay_ms`]), so the distribution is the same
//!   uniform-over-[0, n) shape that `Mesh::getRetransmitDelay` uses on the MeshCore side.

use std::fmt;

/// Minimum CW size (minimum number of slots) the firmware ever uses.
pub const CW_MIN: u8 = 3;
/// Maximum CW size.
pub const CW_MAX: u8 = 8;
/// SNR at which `getCWsize` maps the full range `[CW_MIN, CW_MAX]`.
pub const SNR_MIN_DB: f32 = -20.0;
/// SNR at the other end of that range.
pub const SNR_MAX_DB: f32 = 10.0;

/// The device role a rebroadcastable frame is treated under. See [`tx_delay_ms`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Default. Delays in the late window; cancels a pending relay when a
    /// duplicate copy arrives (another node already rebroadcast it).
    Client,
    /// Firmware's `CLIENT_MUTE`: it hears and decodes, but **never puts a heard
    /// frame back on air**. `FloodingRouter::isRebroadcaster()` returns false for
    /// this role (`fw:src/mesh/FloodingRouter.cpp:167-170`), and the upgrade path
    /// that swaps a queued relay for a better copy is gated on the same test
    /// (`:74`). There is therefore no rebroadcast window to compute; the engine
    /// records the hearing (so copies stay dupes) and queues nothing.
    ClientMute,
    /// Rebroadcasts early: `random(0, 2 * CWsize)` slots after hearing.
    /// Never cancels a pending relay on a dupe.
    Router,
    /// Rebroadcasts in the late window (same initial delay as [`Role::Client`]),
    /// never cancels on a dupe, and pushes a pending relay out to the end of
    /// the late window when a duplicate arrives.
    RouterLate,
}

impl Role {
    /// Case-insensitive role name from `[relay] role = "..."`. Accepted:
    /// `client`, `client_mute`, `router`, `router_late`, `router-late`,
    /// `routerlate` (separators are ignored, so `Client-Mute` works too).
    pub fn parse(s: &str) -> Option<Role> {
        let n = s.trim().to_ascii_lowercase().replace(['-', '_'], "");
        match n.as_str() {
            "client" => Some(Role::Client),
            "clientmute" | "mute" => Some(Role::ClientMute),
            "router" => Some(Role::Router),
            "routerlate" => Some(Role::RouterLate),
            _ => None,
        }
    }

    /// The `[relay] role = ` spelling.
    pub fn name(&self) -> &'static str {
        match self {
            Role::Client => "client",
            Role::ClientMute => "client_mute",
            Role::Router => "router",
            Role::RouterLate => "router_late",
        }
    }

    /// Whether a role may queue a rebroadcast at all. The one gate the engine
    /// needs: `CLIENT_MUTE` records the hearing and stops there
    /// (`FloodingRouter.cpp:167-170`).
    pub fn rebroadcasts(&self) -> bool {
        !matches!(self, Role::ClientMute)
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// `GetPacketStatus` SNR is stored as quarter-dB; this is the single place that
/// converts it to dB.
pub fn snr_db(snr4: i8) -> f32 {
    f32::from(snr4) / 4.0
}

/// Slot time in ms: `max(2.25, 4.5) * symbolTime + 7.6` (SX126x), where
/// `symbolTime = 2^sf / bw_khz`. `4.5` is `4 CAD symbols + 0.5` (SX126xInterface's
/// CAD count is 4). `7.6` is `0.2 + 0.4 + 7.0` (propagation, Tx/Rx turnaround,
/// MAC processing).
pub fn slot_time_ms(sf: u8, bw_khz: u32) -> f32 {
    let sum_propagation_turnaround_mac = 0.2 + 0.4 + 7.0;
    // Firmware's `bw` is the bandwidth in MHz (`RadioInterface.cpp:1486`,
    // `pow_of_2(sf) / bw`), and it comes from `bwCodeToKHz`, so a 62 kHz
    // *spelling* is 0.0625 MHz there — not 0.062. `rr_core::airtime::bw_hz` is
    // the one table that knows this; dividing by the integer spelling instead
    // makes the whole rebroadcast grid 0.8 % coarse on a 62.5 kHz air.
    let symbol_ms = (1u32 << sf) as f32 / (rr_core::airtime::bw_hz(bw_khz) / 1000.0) as f32;
    // Sub-GHz SX126x: `max(2.25, cadSymbols + 0.5)` = 4.5.
    (4.5_f32) * symbol_ms + sum_propagation_turnaround_mac
}

/// The contention-window size for an SNR, `getCWsize` semantics:
/// `map(trunc(snr), -20, 10, CW_MIN, CW_MAX)` with Arduino's integer `map`
/// (truncation toward zero, integer division), then clamped to the legal range.
pub fn cw_size_for_snr(snr_db: f32) -> u8 {
    let cw = (snr_db.trunc() as i32 - SNR_MIN_DB.trunc() as i32) * (CW_MAX - CW_MIN) as i32
        / (SNR_MAX_DB.trunc() as i32 - SNR_MIN_DB.trunc() as i32)
        + CW_MIN as i32;
    let cw = cw.clamp(CW_MIN as i32, CW_MAX as i32);
    cw as u8
}

/// The delay before a flood relay goes on air, in milliseconds.
///
/// `snr_db` is `None` when the frame arrived without a measured SNR (offline
/// replay, a failed `GetPacketStatus` read): firmware then uses the unweighted
/// path (`random(0, 2^CWsize) * slotTime`) with the channel-utilization-based CW
/// — we do not track utilization, so `CWsize = CW_MIN` (utilization 0) and the
/// delay is `random(0, 2^CW_MIN) * slotTime` for every role.
///
/// `roll` is the caller's uniform [0, bound) picker.
///
/// - [`Role::Router`]: `random(0, 2 * CWsize) * slotTime` (early window).
/// - [`Role::Client`] / [`Role::RouterLate`]: `2 * CW_MAX * slotTime +
///   random(0, 2 ^ CWsize) * slotTime` (late window).
/// - [`Role::ClientMute`]: no rebroadcast, so no window. It shares the late
///   arithmetic only so the function stays total for a caller that asks anyway;
///   the engine never reaches a delay for this role.
pub fn tx_delay_ms(
    role: Role,
    snr_db: Option<f32>,
    slot_ms: f32,
    roll: &mut dyn FnMut(u32) -> u32,
) -> u64 {
    let Some(snr) = snr_db else {
        // Firmware has no utilization figure here either (it reads it from the
        // airtime estimator); with utilization 0 the CW is CW_MIN.
        let cw = CW_MIN;
        let n = 1u32 << cw;
        let slot = roll(n) as f32 * slot_ms;
        return slot as u64;
    };
    let cw = cw_size_for_snr(snr);
    match role {
        Role::Router => {
            let n = 2 * u32::from(cw);
            (roll(n) as f32 * slot_ms) as u64
        }
        Role::Client | Role::ClientMute | Role::RouterLate => {
            let base = 2.0 * f32::from(CW_MAX);
            let n = 1u32 << cw;
            (base * slot_ms + roll(n) as f32 * slot_ms) as u64
        }
    }
}

/// The late-window upper bound, `getTxDelayMsecWeightedWorst`:
/// `(2 * CW_MAX + 2 ^ CWsize) * slotTime`. Used to retarget a pending relay.
pub fn worst_delay_ms(snr_db: f32, slot_ms: f32) -> u64 {
    let cw = cw_size_for_snr(snr_db);
    let base = 2.0 * f32::from(CW_MAX) + (1u32 << cw) as f32;
    (base * slot_ms) as u64
}

/// `clampToLateRebroadcastWindow`: the delay (ms) a pending relay is pushed
/// out to when a duplicate copy arrives under [`Role::RouterLate`].
///
/// The relay leaves `now` by this much instead of its original early instant;
/// the caller adds it to the dupe's hearing time. `snr_db` is the SNR the
/// original frame arrived with — the same field firmware reads back out of the
/// queued packet.
pub fn clamp_delay_ms(snr_db: Option<f32>, slot_ms: f32) -> u64 {
    match snr_db {
        Some(snr) => worst_delay_ms(snr, slot_ms),
        None => {
            // The queued packet's SNR is unknown; clamp to the same window the
            // unweighted path caps at (utilization 0 → CW_MIN → 2^3 slots).
            let base = 2.0 * f32::from(CW_MAX) + (1u32 << CW_MIN) as f32;
            (base * slot_ms) as u64
        }
    }
}
/// The delay (ms) a **queued** packet gets when the radio could not send it at
/// its deadline: firmware recomputes the wait rather than firing the moment the
/// radio frees up.
///
/// `fw:src/mesh/RadioLibInterface.cpp:710-735` (`setTransmitDelay`), called
/// after every transmit (`:586`), after every RX (`:619`), and whenever the
/// delay timer expires while the radio is busy (`:651` — "currently Rx/Tx-ing:
/// reset random delay"). It reads the **front** of the TX queue and writes:
///
/// ```text
/// tx_after = skipZero(min(max(tx_after + add, now + add), now + 2 * worst))
/// ```
///
/// with `add` a fresh draw of the same distribution the packet was first given
/// (weighted by its own SNR when it has one, otherwise the unweighted
/// `getTxDelayMsec`), and `worst` [`worst_delay_ms`]. Two consequences worth
/// reading off that line:
///
/// - `tx_after` and `now` are unsigned milliseconds, so a deadline that has
///   **already passed** makes `tx_after + add < now + add`, the `max` picks
///   `now + add`, and the packet leaves a full fresh draw after `now`. That is
///   the bunching fix: two relays waiting behind one transmit do not both
///   depart inside the next poll interval, because each of them re-draws.
/// - A packet that is *not* yet due (this is called on it anyway, e.g. from the
///   RX path) keeps what was left of its own wait and adds `add` to it; it is
///   never moved earlier.
///
/// `remaining_ms` is `tx_after - now` clamped at zero — firmware's unsigned
/// subtraction, i.e. `not_before.saturating_duration_since(now)`: `0` for a
/// packet already overdue, the wait still owed for one that is not. `roll` is
/// the caller's uniform [0, bound) picker and `snr_db` the SNR *the queued
/// packet* arrived with; `None` reproduces firmware's local-packet branch
/// (`rx_snr == 0 && rx_rssi == 0` → `startTransmitTimer(true)`), which re-draws
/// too, with the ceiling taken at SNR 0 as firmware's `p->rx_snr` holds there.
///
/// The result is never zero: firmware wraps the assignment in `Time::skipZero`
/// precisely so a recomputation cannot drop the CSMA backoff and fire at once.
pub fn redraw_delay_ms(
    role: Role,
    snr_db: Option<f32>,
    slot_ms: f32,
    remaining_ms: u64,
    roll: &mut dyn FnMut(u32) -> u32,
) -> u64 {
    let add = tx_delay_ms(role, snr_db, slot_ms, roll);
    let cap = 2 * worst_delay_ms(snr_db.unwrap_or(0.0), slot_ms);
    // min(remaining + add, 2 * worst), then skipZero. `remaining_ms` is already
    // the clamped difference, so `max(tx_after + add, now + add)` reduces to it.
    let d = remaining_ms.saturating_add(add).min(cap);
    if d == 0 {
        1
    } else {
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_time_sf11_250k() {
        // 4.5 * 2048/250 + 7.6
        let ms = slot_time_ms(11, 250);
        assert!((ms - 44.464).abs() < 0.01, "{ms}");
    }

    #[test]
    fn slot_time_sf7() {
        // 4.5 * 128/62.5 + 7.6 — the bandwidth, not the `bw_khz` spelling. The
        // truncated 62 gave 16.90 ms; on air a 62 kHz row spreads at 62.5 kHz
        // (`fw:src/mesh/MeshRadio.h:166-167`), so the rebroadcast grid's slot is
        // 16.82 ms and firmware picks its random delay inside that.
        let ms = slot_time_ms(7, 62);
        assert!((ms - (4.5 * 128.0 / 62.5 + 7.6)).abs() < 0.01, "{ms}");
    }

    #[test]
    fn cw_size_edges_and_monotone() {
        assert_eq!(cw_size_for_snr(-20.0), 3);
        assert_eq!(cw_size_for_snr(10.0), 8);
        assert_eq!(cw_size_for_snr(0.0), 6);
        assert_eq!(cw_size_for_snr(-10.0), 4);
        assert_eq!(cw_size_for_snr(5.0), 7);
        // Monotone non-decreasing.
        let mut prev = 3;
        for i in -20..=10 {
            let cw = cw_size_for_snr(i as f32);
            assert!((CW_MIN..=CW_MAX).contains(&cw) && cw >= prev, "{cw}");
            prev = cw;
        }
        // Out of range clamps, never out of [3, 8].
        assert_eq!(cw_size_for_snr(-50.0), CW_MIN);
        assert_eq!(cw_size_for_snr(50.0), CW_MAX);
    }

    #[test]
    fn client_window_floor_and_ceiling() {
        // SF11/250, warm SNR (+10) — 2*8*slot + 2^8*slot = 272*slot
        let slot = slot_time_ms(11, 250);
        let floor = tx_delay_ms(Role::Client, Some(0.0), slot, &mut |_n| 0);
        assert_eq!(floor, (16.0 * slot) as u64);
        // Ceiling: CWsize 8, roll = max bound (n-1 = 255) → 16*slot + 255*slot.
        let ceil = tx_delay_ms(Role::Client, Some(10.0), slot, &mut |n| n - 1);
        assert_eq!(ceil, (271.0 * slot) as u64);
    }

    #[test]
    fn router_window_is_early() {
        let slot = slot_time_ms(11, 250);
        // Router early window: roll(2*CWsize) with roll = max (2*8-1 = 15).
        let hi = tx_delay_ms(Role::Router, Some(10.0), slot, &mut |n| n - 1);
        assert_eq!(hi, (15.0 * slot) as u64);
        // At CWsize 3 (low SNR): roll = max (2*3-1 = 5).
        let lo = tx_delay_ms(Role::Router, Some(-20.0), slot, &mut |n| n - 1);
        assert_eq!(lo, (5.0 * slot) as u64); // 2*CW_MIN - 1 = 5
    }

    #[test]
    fn worst_delay_matches_late_window_ceiling() {
        let slot = slot_time_ms(11, 250);
        for snr in [-20.0, -10.0, 0.0, 5.0, 10.0] {
            let w = worst_delay_ms(snr, slot);
            let cw = cw_size_for_snr(snr) as u32;
            assert_eq!(w, ((16 + (1u32 << cw)) as f32 * slot) as u64, "snr {snr}");
        }
    }

    #[test]
    fn unweighted_path_uses_cw_min() {
        // No SNR: utilization 0 → CW_MIN → roll(8) * slot.
        let slot = 44.464_f32;
        let d = tx_delay_ms(Role::Client, None, slot, &mut |n| n - 1);
        assert_eq!(d, (7.0 * slot) as u64);
        // Router takes the same unweighted window when SNR is unknown.
        let d = tx_delay_ms(Role::Router, None, slot, &mut |n| n - 1);
        assert_eq!(d, (7.0 * slot) as u64);
    }

    #[test]
    fn parse_is_case_insensitive_and_rejects_garbage() {
        assert_eq!(Role::parse("client"), Some(Role::Client));
        assert_eq!(Role::parse(" CLIENT "), Some(Role::Client));
        assert_eq!(Role::parse("Router"), Some(Role::Router));
        assert_eq!(Role::parse("router_late"), Some(Role::RouterLate));
        assert_eq!(Role::parse("Router-Late"), Some(Role::RouterLate));
        assert_eq!(Role::parse("client_mute"), Some(Role::ClientMute));
        assert_eq!(Role::parse("Client-Mute"), Some(Role::ClientMute));
        assert_eq!(Role::parse("mute"), Some(Role::ClientMute));
        assert_eq!(Role::ClientMute.name(), "client_mute");
        assert!(!Role::ClientMute.rebroadcasts());
        assert!(Role::Client.rebroadcasts() && Role::Router.rebroadcasts());
        assert_eq!(Role::parse("CLIENT_BASE"), None);
        assert_eq!(Role::parse("bogus"), None);
        assert_eq!(Role::parse(""), None);
    }

    #[test]
    fn clamp_delay_without_snr_uses_cw_min() {
        let slot = 44.464_f32;
        let d = clamp_delay_ms(None, slot);
        assert_eq!(d, ((16 + 8) as f32 * slot) as u64);
    }

    /// A relay whose deadline passed while the radio was busy gets a **full**
    /// fresh draw, not the leftover of the old one. That is the bunching fix:
    /// with the deadline already behind us, firmware's
    /// `max(tx_after + add, now + add)` resolves to `now + add`, so
    /// `remaining_ms == 0` has to land inside the same window the packet was
    /// first drawn from.
    #[test]
    fn an_overdue_relay_gets_a_fresh_draw_of_its_own_window() {
        let slot = slot_time_ms(11, 250);
        let snr = 8.0;
        let cw = cw_size_for_snr(snr);
        let floor = 2.0 * f32::from(CW_MAX) * slot;
        for pick in [0u32, 1, 5, (1 << cw) - 1] {
            let d = redraw_delay_ms(Role::Client, Some(snr), slot, 0, &mut |_| pick);
            let want = (floor + pick as f32 * slot) as u64;
            assert_eq!(d, want, "pick {pick} must land on the late window");
        }
        // The first copy's draw and the re-draw come from one distribution: a
        // copy re-rolled after a transmit is not systematically later than one
        // that was never delayed.
        let first = tx_delay_ms(Role::Client, Some(snr), slot, &mut |_| 3);
        let again = redraw_delay_ms(Role::Client, Some(snr), slot, 0, &mut |_| 3);
        assert_eq!(first, again, "same pick, same delay — overdue adds nothing");
    }

    /// A packet that is **not** yet due is never moved earlier: what was left of
    /// its own wait stays, with a fresh draw of the same window on top.
    #[test]
    fn a_relay_still_waiting_keeps_what_it_owes() {
        let slot = slot_time_ms(11, 250);
        let snr = 8.0;
        let owed = 1_000;
        // A `client` delay is `2*CW_MAX*slot + pick*slot`, so even pick 0 draws
        // the late-window floor; the router arm is the one where pick 0 is zero.
        let zero = tx_delay_ms(Role::Client, Some(snr), slot, &mut |_| 0);
        assert!(zero > 0, "the late floor is part of every client draw");
        assert_eq!(
            redraw_delay_ms(Role::Client, Some(snr), slot, owed, &mut |_| 0),
            owed + zero,
            "the owed wait survives a zero draw"
        );
        assert_eq!(
            redraw_delay_ms(Role::Client, Some(snr), slot, owed, &mut |_| 2),
            owed + tx_delay_ms(Role::Client, Some(snr), slot, &mut |_| 2),
            "the owed wait plus a fresh draw"
        );
        assert_eq!(
            redraw_delay_ms(Role::Router, Some(snr), slot, owed, &mut |_| 0),
            owed,
            "an early-window pick of 0 adds nothing to a packet still waiting"
        );
    }

    /// The ceiling is firmware's `now + 2 * getTxDelayMsecWeightedWorst`, and
    /// the result is never zero (`Time::skipZero`): a re-computation landing on
    /// 0 would drop the CSMA backoff and fire immediately, which is the one
    /// thing firmware's own comment says it is guarding against.
    #[test]
    fn the_redraw_is_capped_and_never_zero() {
        let slot = slot_time_ms(11, 250);
        let snr = 8.0;
        assert_eq!(
            redraw_delay_ms(Role::Client, Some(snr), slot, 10_000_000, &mut |_| 3),
            2 * worst_delay_ms(snr, slot),
            "an enormous owed wait is clamped to 2*worst"
        );
        // A router at pick 0 draws 0 ms; the packet must still wait.
        assert_eq!(
            redraw_delay_ms(Role::Router, Some(0.0), slot, 0, &mut |_| 0),
            1,
            "skipZero: a zero draw becomes 1 ms, never 0"
        );
        // The unweighted (no measured SNR) path too — firmware's local-packet arm.
        assert_eq!(redraw_delay_ms(Role::Router, None, slot, 0, &mut |_| 0), 1);
        assert!(redraw_delay_ms(Role::RouterLate, None, slot, 0, &mut |_| 7) > 1);
    }

    /// The window the re-draw picks from is the one the **queued packet's own**
    /// SNR selects, because firmware reads `p->rx_snr` out of the queued packet
    /// rather than the last frame heard.
    #[test]
    fn the_redraw_window_comes_from_the_queued_packets_snr() {
        let slot = slot_time_ms(11, 250);
        let worst = |snr: f32| redraw_delay_ms(Role::Client, Some(snr), slot, 0, &mut |n| n - 1);
        let (good, poor) = (worst(10.0), worst(-20.0));
        assert_eq!(cw_size_for_snr(10.0), CW_MAX);
        assert_eq!(cw_size_for_snr(-20.0), CW_MIN);
        assert!(
            good > poor,
            "the worst pick of a wider CW lands later: {good} vs {poor}"
        );
    }
}
