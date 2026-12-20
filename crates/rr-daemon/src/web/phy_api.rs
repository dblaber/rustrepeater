//! `GET /api/phy/failures` — the LoRa CRC/header failure viewer's read model.
//!
//! This is a reader of the scan loop's bounded PHY ring, never of the radio.
//! Damaged bytes stay out of the decoded snoop feed and the MQTT uplink; this
//! endpoint is the explicit, authenticated place where they are shown.

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use super::Api;
use crate::phy::{PhyFailureView, PHY_CAP};

#[derive(Debug, Default, Deserialize)]
pub struct PhyQ {
    n: Option<u64>,
    kind: Option<String>,
}

/// Recent CRC/header failures, newest first. `n` is bounded by the ring; an
/// unknown kind is a caller error rather than a silent empty history.
pub async fn failures(State(api): State<Arc<Api>>, Query(q): Query<PhyQ>) -> Response {
    let kind = q.kind.as_deref().map(str::trim).filter(|k| !k.is_empty());
    if let Some(kind) = kind {
        if !matches!(kind, "crc" | "header") {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "code": "bad_kind",
                    "error": "kind must be crc or header"
                })),
            )
                .into_response();
        }
    }
    let n = q.n.unwrap_or(100).clamp(1, PHY_CAP as u64) as usize;
    let (rows, cursor, retained, heard) = api.shared.phy_rows(n, kind);
    let neighbours = api.shared.neighbours();
    let events: Vec<_> = rows
        .iter()
        .rev()
        .map(|row| PhyFailureView::of(row, &neighbours))
        .collect();
    Json(json!({
        "ok": true,
        "data": {
            "events": events,
            "cursor": cursor,
            "count": events.len(),
            "retained": retained,
            "capacity": PHY_CAP,
            "heard": heard,
            "note": "LoRa PHY failures, not decoded packets; captured bytes and header fields are unverified"
        }
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    fn failure(kind: &str, raw: Vec<u8>) -> crate::phy::PhyFailure {
        crate::phy::PhyFailure::new(
            "meshtastic",
            "longfast",
            kind,
            if kind == "crc" { 0x42 } else { 0x22 },
            raw.len(),
            0,
            raw,
            Some(-70),
            Some(40),
            None,
        )
    }

    async fn read(api: Arc<Api>, uri: &str) -> (StatusCode, serde_json::Value) {
        let res = crate::web::router(api)
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn the_viewer_gets_bytes_and_best_effort_header_fields() {
        let api = crate::web::tests::bare("");
        let mut frame = rustmesh_meshtastic::RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from: 0xDEAD_BEEF,
            id: 0x1234_5678,
            hop_limit: 5,
            hop_start: 7,
            channel_hash: 0x78,
            want_ack: false,
            via_mqtt: false,
            next_hop: 0,
            relay_node: 0,
        }
        .encode()
        .to_vec();
        frame.extend_from_slice(&[0xAA, 0xBB]);
        api.shared.push_phy_failure(failure("crc", frame));
        api.shared
            .push_phy_failure(failure("header", vec![1, 2, 3]));

        let (status, body) = read(api.clone(), "/api/phy/failures?n=1").await;
        assert_eq!(status, StatusCode::OK);
        let data = &body["data"];
        assert_eq!(data["count"], 1);
        assert_eq!(data["events"][0]["kind"], "header");
        assert!(data["events"][0]["raw_hex"].is_string());
        assert!(data["events"][0]["header_hex"].is_null());
        assert!(data["events"][0]["caveats"].as_array().unwrap().len() >= 2);

        let (_, body) = read(api, "/api/phy/failures?kind=crc").await;
        assert_eq!(body["data"]["events"][0]["from"], "DEADBEEF");
        assert_eq!(body["data"]["events"][0]["to"], "FFFFFFFF");
        assert_eq!(
            body["data"]["events"][0]["header_hex"]
                .as_str()
                .unwrap()
                .len(),
            32
        );
    }

    #[tokio::test]
    async fn an_empty_ring_and_a_bad_filter_are_both_answered() {
        let api = crate::web::tests::bare("");
        let (status, body) = read(api.clone(), "/api/phy/failures").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["events"].as_array().unwrap().len(), 0);
        assert_eq!(body["data"]["heard"], 0);

        let (status, body) = read(api, "/api/phy/failures?kind=other").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "bad_kind");
    }
}
