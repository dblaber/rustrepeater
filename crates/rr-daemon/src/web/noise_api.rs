//! `GET /api/noise` — the channel-condition read: the floor, the cadence and the
//! usage of each scanned air.
//!
//! The operator asked for three numbers and none of them is packet RSSI: *"the
//! background noise floor that the radio sees, not the rssi/snr of a packet — how
//! much noise our radio makes"*, plus the interval between received packets and
//! how busy the channel is. `/api/status`'s `signal` block already answers "how
//! loud were the frames"; this answers "how loud is the air". Both are on the
//! same 4 dB / −124 dBm grid so a page can put them on one axis, and both stay
//! where they are because they are different questions.
//!
//! Like every read surface here, this handler only reads
//! [`crate::server::Shared`]. The scan
//! loop owns the radio, so there is no endpoint that goes and measures something
//! on demand — the numbers are what the loop noticed while it was doing its job,
//! which is also why two of the three blocks carry a caveat about our own scan
//! cycle.
//!
//! The rule that shapes the shape: **a value the daemon did not measure is
//! absent, never 0.** A floor of 0 dBm is not "no data", it is a number a chart
//! will draw and an operator will believe. So `source` is mandatory, `now_dbm`
//! only exists for the one block that has a "now", and an absent floor says why
//! in its own caveats.

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use super::Api;
use crate::server::COND_WINDOW_S;

#[derive(Debug, Default, Deserialize)]
pub struct NoiseQ {
    /// Window in seconds. Clamped to `1..=[COND_MAX_WINDOW_S]`, and the answer's
    /// own `window_s` says what was used — a request for an hour is answered with
    /// a quarter of one rather than with an error or with a fiction.
    window_s: Option<u32>,
}

/// `GET /api/noise[?window_s=300]` — one row per slot, in plan order.
///
/// Each row is three blocks, each with its own `source`/`basis` and its own
/// `caveats`, because the three are measured differently: the floor is a register
/// read, the cadence is a distribution of what arrived, and the usage is a ratio
/// whose denominator is our own listening time.
pub async fn noise(State(api): State<Arc<Api>>, Query(q): Query<NoiseQ>) -> Response {
    let window = q.window_s.unwrap_or(COND_WINDOW_S).max(1);
    let view = api.shared.condition_view(window);
    Json(json!({ "ok": true, "data": view })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{
        ChannelCondition, SlotRow, Stamp, COND_MAX_WINDOW_S, GAP_BUCKETS, HIST_BUCKETS,
        SCAN_MODE_CAD, SCAN_MODE_DWELL,
    };
    use crate::state::unix_now;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use std::time::{Duration, Instant};
    use tower::ServiceExt;

    fn slot(name: &str, protocol: &str, freq_hz: u32, bw_khz: u32) -> SlotRow {
        SlotRow {
            name: name.into(),
            protocol: protocol.into(),
            freq_hz,
            sf: 11,
            bw_khz,
            cr: 5,
            ldro: "off".into(),
            sync_word: 0x24b4,
            preamble: 16,
            dwell_ms: 2250,
            rx: 0,
            tx: 0,
            tx_ms: 0,
            active: false,
            duty_used_ms: 0,
            duty_budget_ms: 0,
            role: Some("client".into()),
            role_source: Some("relay".into()),
            signal: Default::default(),
            peak_adj: None,
        }
    }

    async fn read(api: &Arc<Api>, uri: &str) -> serde_json::Value {
        let res = axum::Router::new()
            .route("/api/noise", get(noise))
            .with_state(api.clone())
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// A two-slot plan, so a row can be told apart from an empty answer.
    fn api() -> Arc<Api> {
        let api = crate::web::tests::api("");
        api.shared.set_slots(vec![
            slot("longfast-us", "meshtastic", 906_875_000, 250),
            slot("meshcore-us", "meshcore", 910_525_000, 62),
        ]);
        api
    }

    /// A stamp `ago` seconds back, with both clocks moved together: the epoch is
    /// what the window filters on and the instant is what a gap is measured
    /// against, and a test that moved only one would be testing nothing.
    fn ago(secs: u64) -> Stamp {
        Stamp {
            epoch: unix_now() - secs,
            at: Instant::now() - Duration::from_secs(secs),
        }
    }

    /// A `caveats` array as one string, so an assertion can name the whole text it
    /// is refusing to accept rather than an index into a list the daemon assembles.
    fn text(v: &serde_json::Value) -> String {
        v.as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[tokio::test]
    async fn a_run_that_has_measured_nothing_says_so_instead_of_a_floor_of_zero() {
        // The honesty test for the whole surface. A daemon whose `GetRssiInst` is
        // absent, or which has not been in RX for a second yet, must not hand a
        // chart a 0 dBm floor: it hands back `unavailable` and the reason.
        let api = api();
        let v = read(&api, "/api/noise").await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["window_s"], COND_WINDOW_S, "the default window");
        assert_eq!(v["data"]["scan_mode"], SCAN_MODE_DWELL);
        let slots = v["data"]["slots"].as_array().unwrap();
        assert_eq!(slots.len(), 2, "one row per slot, in plan order");
        assert_eq!(slots[0]["slot"], "longfast-us");
        assert_eq!(slots[0]["protocol"], "meshtastic");

        let n = &slots[0]["noise"];
        assert_eq!(n["source"], "unavailable");
        assert_eq!(n["samples"], 0);
        assert!(
            n.get("now_dbm").is_none() && n.get("floor_dbm").is_none(),
            "an unmeasured level is absent, not zero: {n}"
        );
        assert_eq!(
            n["hist"].as_array().unwrap().len(),
            HIST_BUCKETS,
            "the axis is always there, so a chart does not invent one"
        );
        assert!(n["hist"].as_array().unwrap().iter().all(|b| b["n"] == 0));
        let caveats = n["caveats"].as_array().unwrap();
        assert!(
            caveats
                .iter()
                .any(|c| c.as_str().unwrap().contains("GetRssiInst")),
            "the row has to say which read is missing: {caveats:?}"
        );
        // Thermal is arithmetic and always available — which is exactly why it is
        // labelled, and why it is not offered *as* a floor.
        assert!(n["thermal_floor_dbm"].as_f64().unwrap() < -100.0);
        assert!(n.get("margin_db").is_none(), "no floor, so no margin");
        assert_eq!(slots[0]["cadence"]["frames"], 0);
        assert!(slots[0]["cadence"].get("median_gap_ms").is_none());
        assert!(slots[0]["usage"].get("busy_pct").is_none());
        assert!(
            slots[0]["usage"].get("cad_probes").is_none(),
            "not a CAD plan"
        );
    }

    #[tokio::test]
    async fn an_implausible_read_is_counted_and_never_becomes_a_sample() {
        // 0 dBm is what an unimplemented opcode answers after the `[11 00 00]`
        // spacer, and what a chip outside RX answers. This clone has caught us
        // assuming an opcode before (fact 7), so the failure mode has a test.
        let api = api();
        for _ in 0..5 {
            api.shared.note_noise(0, Some(0));
            api.shared.note_noise(0, None);
        }
        let v = read(&api, "/api/noise").await;
        let n = &v["data"]["slots"][0]["noise"];
        assert_eq!(n["source"], "unavailable");
        assert_eq!(n["samples"], 0);
        assert!(n.get("floor_dbm").is_none());
        let caveats = text(&n["caveats"]);
        assert!(
            caveats.contains("10/10") && caveats.contains("opcode 0x15"),
            "the row must report the rejected reads, not just be empty: {caveats}"
        );
    }

    #[tokio::test]
    async fn a_window_the_chip_was_not_in_rx_is_not_reported_as_a_bad_read() {
        // The engine asks `GetStatus` before it asks for a level, so a slot that
        // had simply left RX (the chip-side `rx_timeout_s` timer) cannot be
        // mistaken for an unimplemented opcode. The two are different sentences
        // and the API must not merge them: one is the loop declining to ask, the
        // other is the chip answering the wrong thing.
        let api = api();
        for _ in 0..3 {
            api.shared.note_noise_skipped(0);
        }
        let v = read(&api, "/api/noise").await;
        let n = &v["data"]["slots"][0]["noise"];
        assert_eq!(n["source"], "unavailable");
        assert_eq!(n["samples"], 0);
        let caveats = text(&n["caveats"]);
        assert!(
            caveats.contains("out of RX") && caveats.contains("3 floor windows"),
            "the skipped windows are reported: {caveats}"
        );
        assert!(
            !caveats.contains("rejected as implausible"),
            "no read happened, so nothing may be reported as a rejected read: {caveats}"
        );

        // And once a real read exists, the two counts sit beside each other.
        api.shared.note_noise(0, Some(-95));
        let v = read(&api, "/api/noise").await;
        let n = &v["data"]["slots"][0]["noise"];
        assert_eq!(n["source"], "rssi_inst");
        let caveats = text(&n["caveats"]);
        assert!(
            caveats.contains("out of RX"),
            "the skipped windows still travel with the row: {caveats}"
        );
    }

    #[tokio::test]
    async fn a_plausible_read_is_the_floor_and_the_margin_is_subtraction() {
        let api = api();
        for dbm in [-95i16, -98, -92, -95] {
            api.shared.note_noise(0, Some(dbm));
        }
        let v = read(&api, "/api/noise").await;
        let n = &v["data"]["slots"][0]["noise"];
        assert_eq!(n["source"], "rssi_inst");
        assert_eq!(n["samples"], 4);
        assert_eq!(n["floor_dbm"], -95, "the median of the window's reads");
        assert_eq!(n["min_dbm"], -98);
        assert_eq!(n["max_dbm"], -92);
        assert_eq!(n["now_dbm"], -95, "the most recent read has a now");
        let thermal = n["thermal_floor_dbm"].as_f64().unwrap();
        // -174 dBm/Hz + 10·log10(250 000 Hz) = -120.02 for the test slot's
        // 250 kHz. Printed to a tenth so a reader can check it with a calculator.
        assert!(
            (thermal - -120.0).abs() < 0.1,
            "thermal for 250 kHz: {thermal}"
        );
        assert_eq!(n["margin_db"], -95.0 - thermal.round());
        let caveats = text(&n["caveats"]);
        assert!(
            caveats.contains("-174 dBm/Hz"),
            "the formula is named: {caveats}"
        );
        assert!(
            caveats.contains("noise figure"),
            "and so is what it excludes: {caveats}"
        );
        assert_eq!(
            n["hist"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["n"].as_u64().unwrap())
                .sum::<u64>(),
            4,
            "every sample lands in exactly one bucket"
        );
    }

    #[tokio::test]
    async fn a_heard_frame_moves_the_cadence_and_names_the_scan_cycle() {
        let api = api();
        // Three frames: gaps of 8 s and 12 s. The stamps carry both clocks, so
        // the gap is measured monotonically and windowed by the epoch.
        api.shared.note_frame(0, ago(20), Some(-70), 1_040);
        api.shared.note_frame(0, ago(12), Some(-65), 1_040);
        api.shared.note_frame(0, ago(0), None, 1_040);
        api.shared.note_watch(0, 60_000);
        api.shared.note_tx(0, 1_000);

        let v = read(&api, "/api/noise?window_s=60").await;
        let c = &v["data"]["slots"][0]["cadence"];
        assert_eq!(c["frames"], 3);
        assert_eq!(c["last_gap_ms"], 12_000);
        assert_eq!(c["median_gap_ms"], 8_000);
        assert_eq!(c["mean_gap_ms"], 10_000);
        assert_eq!(c["max_gap_ms"], 12_000);
        let hist = c["gap_hist"].as_array().unwrap();
        assert_eq!(hist.len(), GAP_BUCKETS.len());
        assert_eq!(
            hist.iter().map(|b| b["n"].as_u64().unwrap()).sum::<u64>(),
            2,
            "two gaps, and the labels are the ones the page prints"
        );
        assert!(hist.iter().any(|b| b["bucket"] == "5-10 s" && b["n"] == 1));
        assert!(hist.iter().any(|b| b["bucket"] == "10-30 s" && b["n"] == 1));
        let caveats = text(&c["caveats"]);
        assert!(
            caveats.contains("only while this slot is receiving"),
            "the contract's own caveat: {caveats}"
        );
        assert!(
            caveats.contains("switches between slots") && caveats.contains("upper bound"),
            "a dwell plan has to admit the distribution is partly our cycle: {caveats}"
        );

        // Usage: 3 × 1040 ms of air over 60 s of watching.
        let u = &v["data"]["slots"][0]["usage"];
        assert_eq!(u["basis"], "heard_frames");
        assert_eq!(u["occupied_ms"], 3_120);
        assert_eq!(u["listened_ms"], 60_000);
        assert_eq!(u["busy_pct"], 5.2);
        assert_eq!(u["tx_ms"], 1_000);
        assert_eq!(
            u["channel_util_pct"], 6.87,
            "received + transmitted airtime over the window"
        );
        assert_eq!(u["tx_util_pct"], 1.67, "our TX over the window");
        assert_eq!(u["lower_bound"], false, "the whole window was watched");
        assert!(u.get("cad_probes").is_none());
        let uc = text(&u["caveats"]);
        assert!(uc.contains("LOWER BOUND"), "stated, not implied: {uc}");
        assert!(
            uc.contains("Meshtastic"),
            "names the arithmetic it follows: {uc}"
        );
    }

    #[tokio::test]
    async fn a_cad_plan_reports_the_probe_fraction_and_the_airtime_sum_apart() {
        // Two different facts about the same air, each with its own field: the
        // probes' hit rate and the Meshtastic-style airtime occupancy. Collapsing
        // them into one number made `channel_util_pct` mean one thing under a
        // dwell plan and another under CAD.
        let api = api();
        api.shared.set_scan_mode(SCAN_MODE_CAD);
        for _ in 0..90 {
            api.shared.note_cad(1, false);
        }
        for _ in 0..10 {
            api.shared.note_cad(1, true);
        }
        api.shared.note_watch(1, 4_000);
        api.shared.note_frame(1, ago(2), Some(-80), 760);

        let v = read(&api, "/api/noise").await;
        assert_eq!(v["data"]["scan_mode"], SCAN_MODE_CAD);
        let u = &v["data"]["slots"][1]["usage"];
        assert_eq!(u["basis"], "cad");
        assert_eq!(u["cad_probes"], 100);
        assert_eq!(u["cad_busy"], 10);
        assert_eq!(
            u["busy_pct"], 10.0,
            "the fraction of probes that found a preamble"
        );
        assert_eq!(
            u["channel_util_pct"], 0.25,
            "760 ms of heard airtime over the 300 s window — the Meshtastic arithmetic, \
             not the 10 % probe fraction above"
        );
        assert!(
            u["lower_bound"].as_bool().unwrap(),
            "a CAD plan samples the air, so its occupancy is a floor"
        );
        assert_eq!(u["occupied_ms"], 760, "still reported, as its own number");
        let caveats = text(&u["caveats"]);
        assert!(caveats.contains("not a completed packet"), "{caveats}");
        let c = &v["data"]["slots"][1]["cadence"];
        let cc = text(&c["caveats"]);
        assert!(
            cc.contains("CAD probes"),
            "the cadence caveat follows the mode: {cc}"
        );
    }

    #[tokio::test]
    async fn the_cad_row_reports_false_alarms_with_their_denominator() {
        // False hits, preamble-latched false hits and late CADs are three
        // different facts and the row keeps them apart: a late CAD is not a
        // frame, a false hit is not "noise floor", and neither joins the
        // other's tally. The denominator travels in the caveat.
        let api = api();
        api.shared.set_scan_mode(SCAN_MODE_CAD);
        for _ in 0..9 {
            api.shared.note_cad(1, false);
        }
        api.shared.note_cad(1, true);
        api.shared.note_cad_false(1, true);
        api.shared.note_cad_false(1, true);
        api.shared.note_cad_false(1, false);
        api.shared.note_cad_late(1);
        api.shared.note_cad_late(1);

        let v = read(&api, "/api/noise").await;
        let u = &v["data"]["slots"][1]["usage"];
        assert_eq!(u["cad_probes"], 10);
        assert_eq!(u["cad_busy"], 1);
        assert_eq!(u["cad_false_hits"], 3);
        assert_eq!(
            u["cad_false_pre"], 2,
            "two of the three had the preamble bit"
        );
        assert_eq!(u["cad_late"], 2);
        assert_eq!(
            u["false_pct"], 30.0,
            "3 of 10 probes found nothing by the deadline"
        );
        assert_eq!(u["busy_pct"], 10.0, "the two fractions are not complements");
        let caveats = text(&u["caveats"]);
        assert!(
            caveats.contains("3 of 10 probes"),
            "the caveat names the denominator: {caveats}"
        );
        assert!(
            caveats.contains("cad_late") && caveats.contains("The denominator is completed probes"),
            "late visits are stated as excluded from both fractions: {caveats}"
        );
    }

    #[tokio::test]
    async fn a_cad_run_with_probes_but_no_false_alarms_reports_a_measured_zero() {
        // The difference the absence rule exists for: probes happened and the
        // ring graded them, so 0 is a *measured* fact and is printed as one —
        // with the denominator beside it, not as a bare absence.
        let api = api();
        api.shared.set_scan_mode(SCAN_MODE_CAD);
        for _ in 0..40 {
            api.shared.note_cad(0, false);
        }
        let v = read(&api, "/api/noise").await;
        let u = &v["data"]["slots"][0]["usage"];
        assert_eq!(u["cad_probes"], 40);
        assert_eq!(u["cad_false_hits"], 0);
        assert_eq!(u["cad_false_pre"], 0);
        assert_eq!(u["cad_late"], 0);
        assert_eq!(u["false_pct"], 0.0);
        assert!(
            u.get("channel_util_pct").is_none(),
            "probes alone do not measure airtime: {u}"
        );
        assert!(u.get("tx_util_pct").is_none());
        assert!(u["lower_bound"].is_null());
        let caveats = text(&u["caveats"]);
        assert!(
            caveats.contains("0 of 40 probes"),
            "the denominator travels with the zero: {caveats}"
        );
    }

    #[tokio::test]
    async fn the_false_alarm_fields_exist_only_where_cad_probes_graded_something() {
        // A dwell run never issues a probe, so the fields are absent — absence
        // is not 0. And a CAD run whose window holds no probe says the same:
        // a null there is "the daemon did not look", never "it looked and
        // found nothing".
        let dwell = api();
        let v = read(&dwell, "/api/noise").await;
        let u = &v["data"]["slots"][0]["usage"];
        assert_eq!(u["basis"], "heard_frames");
        for f in [
            "cad_probes",
            "cad_false_hits",
            "cad_false_pre",
            "cad_late",
            "false_pct",
        ] {
            assert!(u.get(f).is_none(), "{f} must be absent on a dwell run: {u}");
        }

        let cad = api();
        cad.shared.set_scan_mode(SCAN_MODE_CAD);
        let v = read(&cad, "/api/noise").await;
        let u = &v["data"]["slots"][0]["usage"];
        for f in [
            "cad_probes",
            "cad_false_hits",
            "cad_false_pre",
            "cad_late",
            "false_pct",
        ] {
            assert!(u.get(f).is_none(), "{f} must be absent with no probes: {u}");
        }
    }

    #[tokio::test]
    async fn a_frame_with_no_signal_level_adds_no_rssi_to_anything() {
        // §1.3-16: `GetPacketStatus` does fail on this bridge, and a failed read
        // recorded as 0 dBm would put a 0 dBm bar on a noise-floor histogram.
        let api = api();
        api.shared.note_frame(0, ago(1), None, 500);
        let v = read(&api, "/api/noise").await;
        let n = &v["data"]["slots"][0]["noise"];
        assert_eq!(n["source"], "unavailable", "a frame is not a floor read");
        assert!(n.get("max_dbm").is_none(), "and it is not a level either");
        assert_eq!(v["data"]["slots"][0]["cadence"]["frames"], 1);
    }

    #[tokio::test]
    async fn the_window_is_clamped_and_says_what_it_used() {
        let api = api();
        let v = read(&api, "/api/noise?window_s=99999").await;
        assert_eq!(
            v["data"]["window_s"], COND_MAX_WINDOW_S,
            "a request past the rings is answered at the rings, not with a fiction"
        );
        let v = read(&api, "/api/noise?window_s=0").await;
        assert_eq!(
            v["data"]["window_s"], 1,
            "0 is clamped up, never a zero window"
        );
    }

    #[tokio::test]
    async fn a_second_of_watching_accumulates_instead_of_replacing_itself() {
        // The per-second row is the usage denominator; if `sec()` keyed wrong, two
        // notes in one second would answer 10 ms instead of 30.
        let mut c = ChannelCondition::default();
        c.note_watch(10);
        c.note_watch(20);
        let v = c.view_plan(unix_now(), 60, false, 250, true);
        assert_eq!(v.usage.listened_ms, 30);
        assert_eq!(
            v.usage.busy_pct,
            Some(0.0),
            "watched, heard nothing: 0 % busy"
        );
    }

    #[test]
    fn a_plausible_floor_outside_the_window_is_not_blamed_on_the_chip() {
        // The absence this row must not misattribute: the read worked, it is just
        // older than the window being asked about. Saying "every reading was
        // implausible, this clone may not implement 0x15" about a chip that
        // answered correctly would send an operator to `rspike` for nothing.
        let mut c = ChannelCondition::default();
        c.note_noise(Some(-95));
        let in_window = c.view_plan(unix_now(), 60, false, 250, true);
        assert_eq!(in_window.noise.source, "rssi_inst");
        assert!(!in_window.noise.caveats.iter().any(|c| c.contains("0x15")));

        let past = c.view_plan(unix_now() + 10_000, 1, false, 250, true);
        assert_eq!(past.noise.source, "unavailable");
        assert_eq!(past.noise.samples, 0);
        let caveats = past.noise.caveats.join(" | ");
        assert!(
            caveats.contains("no plausible one falls inside the window"),
            "{caveats}"
        );
        assert!(
            !caveats.contains("0x15"),
            "a chip that answered is not accused here: {caveats}"
        );
    }
}
