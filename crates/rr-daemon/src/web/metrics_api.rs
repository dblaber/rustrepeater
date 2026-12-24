//! `GET /api/metrics` — engine counters aggregated into one-minute buckets.
//!
//! Everything here is a **delta of a counter the daemon already keeps** for
//! `ctl status`, sampled once per engine event and on the 30 s report. That is
//! the whole design: no new probe, no extra radio work, and no second number
//! for the same thing that could disagree with the first. If `/api/status` says
//! `rx=1200`, the buckets sum to 1200 (minus whatever the 12-hour ring evicted,
//! which `from` names).
//!
//! Two honest limits travel with the numbers:
//!
//! - A minute's frame count is *what the engine observed in that minute*. The
//!   sample is taken when something happens, so movement during several quiet
//!   minutes lands in the minute it was finally seen. A run that hears nothing
//!   for ten minutes and then one frame shows the frame at the end of the gap —
//!   which is when we learned about it, and the only thing a passive reader can
//!   claim.
//! - `decoded` is counted where the decrypt happens
//!   ([`crate::server::Shared::push_snoop`])
//!   because no engine counter tracks it, and `neighbours` is a gauge, not a
//!   delta: it is how many nodes were known at the end of the minute.
//! - Each per-slot row also carries the channel-condition columns
//!   (`noise_dbm`, `median_gap_ms`, `busy_pct`, `channel_util_pct`,
//!   `channel_util_lower_bound`, `tx_util_pct`, and under a CAD run the
//!   `cad_false_hits` / `cad_false_pre` / `cad_late` counter sums) from the
//!   rings `GET /api/noise` reads. Those rings are ~15 minutes of per-second
//!   rows against this endpoint's 12 hours of buckets, so minutes older than
//!   `condition.oldest_epoch` carry `null` — the daemon saying it does not
//!   know, which is a different statement from a floor of 0 dBm or an idle
//!   channel. The three CAD columns are deltas of counters, never gauges, and
//!   `null` on a minute that holds no CAD observation at all.
//!
//! History is not persisted. The counters are since-start, so buckets across a
//! restart would subtract one process's totals from another's and print a
//! plausible-looking negative-free fiction. A fresh run starts a fresh series.

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use super::Api;
use crate::server::METRIC_CAP;

/// How much history a caller may ask for, and what the UI offers. `0` and an
/// omitted `minutes` both mean the default window.
const DEFAULT_MINUTES: u32 = 60;
const MAX_MINUTES: u32 = METRIC_CAP as u32;

#[derive(Debug, Default, Deserialize)]
pub struct MetricsQ {
    minutes: Option<u32>,
}

/// `GET /api/metrics?minutes=60` — the series, the plan it is shaped by, and
/// the current per-slot signal view.
///
/// The response carries `totals` (the since-start counters) alongside the
/// buckets on purpose: a chart of one hour next to a total over three days is
/// how an operator tells "quiet afternoon" from "the ring is shorter than the
/// question", and `window` names the span the buckets actually cover.
pub async fn metrics(State(api): State<Arc<Api>>, Query(q): Query<MetricsQ>) -> Response {
    let minutes = match q.minutes {
        Some(0) | None => DEFAULT_MINUTES,
        Some(m) => m.min(MAX_MINUTES),
    } as usize;
    let buckets = api.shared.metrics_series(minutes);
    let slots = api.shared.slots();
    let stats = api.shared.stats();
    let (duty_used_ms, duty_budget_ms) = api.shared.duty_total();

    let from = buckets.first().map(|b| b.minute * 60).unwrap_or(0);
    let to = buckets.last().map(|b| b.minute * 60 + 59).unwrap_or(0);
    let sum =
        |get: fn(&crate::server::MetricBucket) -> u64| -> u64 { buckets.iter().map(get).sum() };

    let body = json!({
        "window": {
            "minutes": buckets.len(),
            "from": from,
            "to": to,
            // The series is zero-filled to the requested window; `retained` is
            // what the ring actually holds, so a caller can tell a quiet hour
            // from a window longer than the ring.
            "retained_minutes": api.shared.metrics_retained(),
            "capacity_minutes": METRIC_CAP,
        },
        "series": buckets,
        "summary": {
            "frames": sum(|b| b.frames),
            "mt": sum(|b| b.mt),
            "mc": sum(|b| b.mc),
            "decoded": sum(|b| b.decoded),
            "tx": sum(|b| b.tx),
            "relayed": sum(|b| b.relayed),
            "dup": sum(|b| b.dup),
            "drop": sum(|b| b.drop),
            "crc": sum(|b| b.crc),
            "hdr": sum(|b| b.hdr),
            "errors": sum(|b| b.errors),
            "duty_ms": sum(|b| b.duty_ms),
            "peak_frames_per_minute": buckets.iter().map(|b| b.frames).max().unwrap_or(0),
            "active_minutes": buckets.iter().filter(|b| b.frames > 0 || b.tx > 0).count(),
        },
        // Per-slot view: the same rows /api/status serves, including each
        // slot's passive RSSI/SNR histogram from arriving frames.
        "slots": slots,
        // Why the per-slot `noise_dbm` / `median_gap_ms` / `busy_pct` columns are
        // `null` in the older minutes. The rings behind them are ~15 minutes of
        // per-second rows against this endpoint's 12 hours of buckets, so the
        // limit is stated once here instead of being implied by a chart that
        // stops drawing.
        "condition": {
            "oldest_epoch": api.shared.condition_oldest_epoch(),
            "caveats": [
                "noise_dbm, median_gap_ms, busy_pct, channel_util_pct and tx_util_pct come from the shorter /api/noise history (~15 min): null is no measurement that minute, not a floor or idle air",
                "busy_pct is a LOWER BOUND with dwell because a frame that starts while this slot was not receiving is not counted. With cad, it is the probe hit rate",
                "channel_util_pct is heard-frame airtime plus this radio's TX airtime over the minute; channel_util_lower_bound is null when unmeasured, true for measured CAD minutes, and a floor for larger dwell gaps",
                "noise_dbm is a median of GetRssiInst reads taken in RX with no frame pending. If those reads fail or are rejected, no noise-floor column is shown",
                "cad_false_hits, cad_false_pre and cad_late are per-minute sums, not gauges, and are null when the minute has no CAD observations; cad_late counts CAD commands that did not confirm, so they are excluded from both percentage denominators"
            ],
        },
        "totals": stats,
        "duty": { "used_ms": duty_used_ms, "budget_ms": duty_budget_ms },
        // Plan order, so a stacked chart's series cannot shuffle between
        // refreshes when a slot is renamed or reordered.
        "slot_order": slots.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
    });
    Json(json!({ "ok": true, "data": body })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::StatsView;
    use crate::state::unix_now;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use std::time::{Duration, Instant};
    use tower::ServiceExt;

    /// Shared with the other endpoint tests: a run with views to read and no
    /// radio (see `web::tests::api`).
    fn shared() -> Arc<Api> {
        crate::web::tests::api("")
    }

    /// The engine's numbers, as the scan loop would hand them over.
    ///
    /// `crc_err` moves with `rx` on purpose: the identity the buckets claim
    /// (`frames == mt + mc + crc`) only means something if the fixture obeys it
    /// the way the engine does — the per-slot counters count *every* hearing the
    /// PHY reported, while `rx` counts only the frames that parsed. The counter
    /// includes both CRC and header failures.
    fn stats(rx: u64, mc_raw: u64, crc_err: u64) -> StatsView {
        StatsView {
            rx,
            mc_raw,
            crc_err,
            neighbours: 3,
            ..Default::default()
        }
    }

    async fn read(api: &Arc<Api>, uri: &str) -> serde_json::Value {
        let res = axum::Router::new()
            .route("/api/metrics", get(metrics))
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

    #[tokio::test]
    async fn an_idle_run_answers_with_a_zero_filled_window() {
        let api = shared();
        let v = read(&api, "/api/metrics").await;
        assert_eq!(v["data"]["window"]["minutes"], 60, "the default window");
        assert_eq!(v["data"]["series"].as_array().unwrap().len(), 60);
        assert_eq!(v["data"]["summary"]["frames"], 0);
        // Every bucket carries the plan's slots in plan order, even an empty
        // plan, so the chart's shape never depends on what was heard.
        assert!(v["data"]["slot_order"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn header_failures_are_a_subset_of_the_phy_failure_trend() {
        let api = shared();
        api.shared.set_slots(vec![slot("longfast-us", 0, 0)]);
        api.shared.set_stats(StatsView::default());
        api.shared.set_slots(vec![slot("longfast-us", 5, 0)]);
        api.shared.set_stats(StatsView {
            rx: 2,
            crc_err: 3,
            hdr_err: 1,
            ..StatsView::default()
        });

        let v = read(&api, "/api/metrics?minutes=5").await;
        let d = &v["data"];
        assert_eq!(d["summary"]["frames"], 5);
        assert_eq!(d["summary"]["mt"], 2);
        assert_eq!(d["summary"]["crc"], 3);
        assert_eq!(d["summary"]["hdr"], 1);
        assert_eq!(
            d["summary"]["crc"].as_u64().unwrap() - d["summary"]["hdr"].as_u64().unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn the_window_is_clamped_to_the_ring() {
        let api = shared();
        let v = read(&api, "/api/metrics?minutes=99999").await;
        assert_eq!(
            v["data"]["window"]["minutes"].as_u64().unwrap() as usize,
            METRIC_CAP,
            "a request past the ring is answered with the ring, not an error"
        );
        let v = read(&api, "/api/metrics?minutes=0").await;
        assert_eq!(v["data"]["window"]["minutes"], 60, "0 means the default");
    }

    #[tokio::test]
    async fn bucket_totals_are_the_deltas_of_the_same_counters_status_serves() {
        let api = shared();
        // Eighteen hearings in one slot: 14 parsed (7 Meshtastic, 7 MeshCore)
        // and 4 failed their CRC. The slot's own counter carries all 18, which
        // is why the per-slot rows and not the global `rx` are the frame total.
        api.shared.set_slots(vec![slot("longfast-us", 12, 0)]);
        api.shared.set_stats(stats(10, 5, 2));
        api.shared.set_slots(vec![slot("longfast-us", 30, 5)]);
        api.shared.set_stats(stats(24, 12, 6));

        let v = read(&api, "/api/metrics?minutes=5").await;
        let d = &v["data"];
        assert_eq!(d["summary"]["frames"], 18, "30 − 12 on the slot");
        assert_eq!(d["summary"]["mc"], 7, "12 − 5 MeshCore frames");
        assert_eq!(
            d["summary"]["mt"], 7,
            "(24 − 12) − (10 − 5) Meshtastic frames"
        );
        assert_eq!(d["summary"]["crc"], 4, "6 − 2 frames the PHY failed");
        // The stacked chart's whole claim: the three series sum to the frame
        // count, so a MeshCore frame appears once and a CRC failure is not
        // silently attributed to an airframe.
        assert_eq!(
            d["summary"]["mt"].as_u64().unwrap()
                + d["summary"]["mc"].as_u64().unwrap()
                + d["summary"]["crc"].as_u64().unwrap(),
            d["summary"]["frames"].as_u64().unwrap(),
            "frames == mt + mc + crc, or the stacked chart lies"
        );
        assert_eq!(d["summary"]["tx"], 5, "the slot's own TX counter");
        assert_eq!(d["totals"]["rx"], 24, "and the same total, once");
        let last = d["series"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["slots"][0]["name"], "longfast-us");
        assert_eq!(last["slots"][0]["rx"], 18, "30 − 12 on this slot");
        assert_eq!(last["slots"][0]["tx"], 5);
        assert_eq!(d["slot_order"].as_array().unwrap(), &vec!["longfast-us"]);
    }

    #[tokio::test]
    async fn the_condition_columns_carry_channel_and_tx_utilization() {
        // Meshtastic's chutil has a per-minute trend here for the same reason
        // every other counter does: the chart and the total are the same
        // measurement, not a second model. One TX of 100 ms is 0.17 % of the
        // minute; the same number is the channel-utilization numerator because
        // nothing else was heard, and a single measured second is a floor.
        let api = shared();
        api.shared.set_slots(vec![slot("longfast-us", 0, 0)]);
        // Move the condition ring's oldest row into the previous minute, so
        // the current minute is not skipped by `oldest_epoch`.
        api.shared.note_frame(
            0,
            crate::server::Stamp {
                epoch: unix_now() - 70,
                at: Instant::now() - Duration::from_secs(70),
            },
            None,
            0,
        );
        api.shared.note_tx(0, 100);

        let v = read(&api, "/api/metrics?minutes=5").await;
        let s = &v["data"]["series"].as_array().unwrap().last().unwrap()["slots"][0];
        assert_eq!(s["channel_util_pct"], 0.17);
        assert_eq!(s["tx_util_pct"], 0.17);
        assert_eq!(s["channel_util_lower_bound"], true);
        assert!(
            v["data"]["condition"]["caveats"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c.as_str().unwrap_or_default().contains("channel_util_pct")),
            "the metrics caveat has to name the new column: {}",
            v["data"]["condition"]["caveats"]
        );
    }

    #[tokio::test]
    async fn a_probe_only_cad_minute_does_not_invent_utilization() {
        let api = shared();
        api.shared.set_slots(vec![slot("longfast-us", 0, 0)]);
        // Put the ring's oldest row in the previous minute so the current
        // bucket is not skipped by the condition-ring reachability check.
        api.shared.note_frame(
            0,
            crate::server::Stamp {
                epoch: unix_now() - 70,
                at: Instant::now() - Duration::from_secs(70),
            },
            None,
            0,
        );
        api.shared.set_scan_mode(crate::server::SCAN_MODE_CAD);
        api.shared.note_cad(0, false);

        let v = read(&api, "/api/metrics?minutes=5").await;
        let s = &v["data"]["series"].as_array().unwrap().last().unwrap()["slots"][0];
        assert_eq!(s["busy_pct"], 0.0, "the probe fraction is measured");
        assert!(
            s["channel_util_pct"].is_null(),
            "probes are not airtime: {s}"
        );
        assert!(s["tx_util_pct"].is_null());
        assert!(s["channel_util_lower_bound"].is_null());
    }

    #[tokio::test]
    async fn the_condition_columns_sum_cad_counters_and_stay_null_when_nothing_was_graded() {
        // The aggregation rule the series pins: `cad_false_hits`,
        // `cad_false_pre` and `cad_late` are **sums of the minute's per-second
        // counter rows** — the minute's delta of a lifetime counter, never a
        // gauge like `neighbours` and never a distribution like `noise_dbm` —
        // and they are `null` exactly when the minute holds no CAD observation.
        // A dwell run never notes one, so null there means "the daemon does not
        // know", not "zero false alarms".
        let api = shared();
        api.shared.set_slots(vec![slot("longfast-us", 0, 0)]);

        let v = read(&api, "/api/metrics?minutes=5").await;
        let s = &v["data"]["series"].as_array().unwrap().last().unwrap()["slots"][0];
        assert_eq!(s["cad_false_hits"], serde_json::Value::Null);
        assert_eq!(s["cad_false_pre"], serde_json::Value::Null);
        assert_eq!(s["cad_late"], serde_json::Value::Null);

        // A CAD run: three detections graded into false alarms (two of them
        // preamble-latched) and one late CAD sum into the minute's row. The
        // ring only vouches for minutes it reaches back into, so a frame at
        // 70 s old parks the oldest row in the previous minute — the same
        // `Stamp` the noise tests use to move a ring's clock.
        api.shared.set_scan_mode(crate::server::SCAN_MODE_CAD);
        api.shared.note_frame(
            0,
            crate::server::Stamp {
                epoch: unix_now() - 70,
                at: Instant::now() - Duration::from_secs(70),
            },
            None,
            0,
        );
        for _ in 0..3 {
            api.shared.note_cad(0, true);
        }
        api.shared.note_cad_false(0, true);
        api.shared.note_cad_false(0, true);
        api.shared.note_cad_false(0, false);
        api.shared.note_cad_late(0);
        let v = read(&api, "/api/metrics?minutes=5").await;
        let s = &v["data"]["series"].as_array().unwrap().last().unwrap()["slots"][0];
        assert_eq!(
            s["cad_false_hits"], 3,
            "the minute sums the per-second rows"
        );
        assert_eq!(s["cad_false_pre"], 2);
        assert_eq!(s["cad_late"], 1);

        // Deltas of counters, so a second batch in the same minute adds to the
        // same row instead of replacing it.
        api.shared.note_cad_false(0, false);
        api.shared.note_cad_late(0);
        let v = read(&api, "/api/metrics?minutes=5").await;
        let s = &v["data"]["series"].as_array().unwrap().last().unwrap()["slots"][0];
        assert_eq!(s["cad_false_hits"], 4);
        assert_eq!(s["cad_false_pre"], 2);
        assert_eq!(s["cad_late"], 2);
    }

    fn slot(name: &str, rx: u64, tx: u64) -> crate::server::SlotRow {
        crate::server::SlotRow {
            name: name.into(),
            protocol: "meshtastic".into(),
            freq_hz: 906_875_000,
            sf: 11,
            bw_khz: 250,
            cr: 5,
            ldro: "off".into(),
            sync_word: 0x24b4,
            preamble: 16,
            dwell_ms: 2250,
            rx,
            tx,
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
}
