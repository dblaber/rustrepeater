//! `GET /api/scan` — the RX-only survey run's table.
//!
//! One row per (frequency, SF, bandwidth, airframe) combination the survey
//! loop has visited, with how many times it sampled each and what it heard
//! there. Like every read surface here, this handler only reads [`Shared`]:
//! the survey loop owns the radio, so a page that wants a combination
//! re-checked waits for the loop's next cycle — there is no endpoint that
//! goes and samples on demand.
//!
//! The honesty rule the view carries in `note`: detection is probabilistic
//! (one visit per cycle), so a row with zero hits means this run sampled the
//! combination and heard nothing — never proof that the frequency is empty.

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::sync::Arc;

use super::Api;

/// `GET /api/scan` — the survey view, as the loop reports it. Idle before the
/// loop starts the survey; the rows accumulate from empty.
pub async fn scan(State(api): State<Arc<Api>>) -> Response {
    let view = api.shared.survey_view();
    Json(json!({ "ok": true, "data": view })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt;

    async fn read(api: &Arc<Api>) -> serde_json::Value {
        let res = axum::Router::new()
            .route("/api/scan", get(scan))
            .with_state(api.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/scan")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn scan_answers_the_survey_view() {
        let api = crate::web::tests::api("");
        // Before the loop starts the survey: idle, empty, caveat attached.
        let v = read(&api).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["phase"], "idle");
        assert!(v["data"]["rows"].as_array().unwrap().is_empty());
        assert!(
            v["data"]["note"]
                .as_str()
                .unwrap_or_default()
                .contains("zero hits"),
            "{}",
            v["data"]["note"]
        );

        api.shared.survey_start(4, 920_000_000);
        api.shared.note_survey_visit(
            906_875_000,
            11,
            250,
            "meshtastic",
            true,
            Some(-71),
            Some(crate::server::SurveyHitOutcome::Decoded),
        );
        let v = read(&api).await;
        assert_eq!(v["data"]["phase"], "scanning");
        assert_eq!(v["data"]["targets"], 4);
        assert_eq!(v["data"]["quiet_hz"], 920_000_000);
        let rows = v["data"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["freq_hz"], 906_875_000);
        assert_eq!(rows[0]["sf"], 11);
        assert_eq!(rows[0]["bw_khz"], 250);
        assert_eq!(rows[0]["kind"], "meshtastic");
        assert_eq!(rows[0]["visits"], 1);
        assert_eq!(rows[0]["hits"], 1);
        assert_eq!(rows[0]["decoded"], 1);
        assert_eq!(rows[0]["last_rssi_dbm"], -71);
    }
}
