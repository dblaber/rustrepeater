//! `GET /api/config/presets` — the curated radio presets a slot editor can
//! pre-populate from.
//!
//! The data lives in the protocol crates (`rr_meshtastic::presets`,
//! `rr_meshcore::presets`), cited to the vendored references; this module only
//! merges the two tables into the API envelope and states the one rule the
//! tables are built around: **a preset carries only the physical radio
//! parameters.** `preamble`, `sync_word` and `ldro` are deliberately absent,
//! because the daemon derives them from the protocol and the SF — freezing them
//! was fact 30's bug (a MeshCore slot on Meshtastic's sync word is deaf in both
//! directions and looks exactly like a quiet net), and an editor that filled
//! them in from a preset would write that bug into the config file. `applies`
//! names the keys an editor should copy, so the display fields (`id`, `label`,
//! `region`, `note`) cannot be mistaken for slot keys.
//!
//! Static data, so no `State`: the endpoint answers the same on any run, and it
//! is token-gated like every other `/api/*` route by the middleware in
//! [`super::router`].

use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

/// The slot keys a preset actually sets. Everything else on an entry is display
/// metadata; everything a preset does *not* carry is derived at startup.
pub const APPLIES: [&str; 5] = ["protocol", "freq_hz", "bw_khz", "sf", "cr"];

/// Why the derived keys are missing, in the answer itself: a UI that knows the
/// reason will not "helpfully" re-add them.
const NOTE: &str = "preamble, sync word and LDRO are deliberately absent: the daemon derives them from the protocol and the SF (a MeshCore slot on Meshtastic's sync word is deaf).";

/// `GET /api/config/presets` — both tables, one envelope.
pub async fn presets() -> Response {
    Json(json!({
        "ok": true,
        "data": {
            "meshtastic": rr_meshtastic::presets::presets(),
            "meshcore": rr_meshcore::presets::presets(),
            "applies": APPLIES,
            "note": NOTE,
            "caveats": {
                "meshtastic": rr_meshtastic::presets::UNLISTED,
                "meshcore": rr_meshcore::presets::UNLISTED,
            },
        }
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::router;
    use crate::web::tests::api;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::Value;
    use tower::ServiceExt;

    async fn get(uri: &str) -> (StatusCode, Value) {
        let res = router(api(""))
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        use http_body_util::BodyExt;
        let bytes = res.collect().await.expect("body collects").to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// The contract the slot editor is built against: both arrays present and
    /// non-empty, `applies` naming exactly the physical keys, and *no entry*
    /// carrying a derived key — the fact-30 rule, graded on the wire format
    /// rather than on the Rust structs.
    #[tokio::test]
    async fn presets_answer_both_tables_and_carry_no_derived_keys() {
        let (status, v) = get("/api/config/presets").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["ok"], true);
        let data = &v["data"];
        for proto in ["meshtastic", "meshcore"] {
            let entries = data[proto].as_array().expect("an array");
            assert!(!entries.is_empty(), "{proto} is empty");
            for e in entries {
                assert_eq!(e["protocol"], proto, "{e}");
                for k in APPLIES {
                    assert!(e.get(k).is_some(), "{proto} entry lacks {k}: {e}");
                }
                for banned in ["preamble", "sync_word", "ldro", "dwell_ms"] {
                    assert!(
                        e.get(banned).is_none(),
                        "{proto} entry carries derived key {banned}: {e}"
                    );
                }
                assert!(!e["id"].as_str().unwrap().is_empty());
                assert!(!e["note"].as_str().unwrap().is_empty());
            }
        }
        assert_eq!(
            data["applies"].as_array().unwrap(),
            &vec![
                json!("protocol"),
                json!("freq_hz"),
                json!("bw_khz"),
                json!("sf"),
                json!("cr")
            ]
        );
        // Both tables lead with air this bench has received: a picker's default
        // entry has to be one that works here, not one merely cited from a source.
        for proto in ["meshtastic", "meshcore"] {
            let entries = data[proto].as_array().unwrap();
            assert_eq!(
                entries[0]["verified"], true,
                "{proto}'s first entry is not bench-confirmed"
            );
        }
        assert!(data["note"]
            .as_str()
            .unwrap()
            .contains("deliberately absent"));
        // Each table says what it does not cover, and states the consequence in
        // the same breath: a guessed frequency is indistinguishable from a net
        // that is simply quiet (fact 30), so a caveat that only listed gaps would
        // not tell an operator why the list is short.
        let caveats = data["caveats"].as_object().expect("caveats");
        for proto in ["meshtastic", "meshcore"] {
            let caveat = caveats[proto].as_str().expect("a caveat per table");
            assert!(caveat.contains("silence"), "{proto}: {caveat}");
        }
    }

    /// The MeshCore 62-vs-62.5 rule on the wire: the field carries the integer
    /// the config file takes, and the note is what states the real bandwidth.
    #[tokio::test]
    async fn a_62_khz_entry_says_62_5_in_its_note() {
        let (_, v) = get("/api/config/presets").await;
        let entries = v["data"]["meshcore"].as_array().unwrap();
        let narrow: Vec<&Value> = entries.iter().filter(|e| e["bw_khz"] == 62).collect();
        assert!(
            !narrow.is_empty(),
            "the MeshCore table lost its 62.5 kHz presets"
        );
        for e in narrow {
            assert!(
                e["note"].as_str().unwrap().contains("62.5"),
                "{e} hides the real bandwidth"
            );
        }
    }

    /// The whole document, in one place: the ids and order a picker shows, and
    /// the envelope keys around them. Run with `-- --nocapture` to read the
    /// JSON a slot editor actually receives — it is the same bytes the endpoint
    /// answers, because it is the same two `json!` calls.
    #[tokio::test]
    async fn the_document_is_both_tables_in_order() {
        let (_, v) = get("/api/config/presets").await;
        let data = &v["data"];
        let ids = |proto: &str| -> Vec<&str> {
            data[proto]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_str().unwrap())
                .collect()
        };
        assert_eq!(
            ids("meshtastic"),
            [
                "longfast-us",
                "longturbo-us",
                "longfast-eu868",
                "longfast-eu433",
                "longmoderate-us",
                "shortfast-us",
                "shortfast-eu868",
            ]
        );
        // The MeshCore table leads with the two nets this bench has received,
        // then keeps the source table's own order, so an operator comparing our
        // picker against meshmonitor's sees the same sequence.
        assert_eq!(
            ids("meshcore"),
            [
                "us-ca",
                "us-ca-legacy-sf11",
                "us-ca-915-sf7",
                "us-ca-sf7-bw125",
                "us-philly-500",
                "au",
                "au-narrow",
                "au-mid",
                "au-sa-wa",
                "au-qld",
                "eu-uk-narrow",
                "eu-uk-deprecated",
                "cz-narrow",
                "eu433-long-range",
                "eu433-narrow",
                "nz",
                "nz-narrow",
                "pt433",
                "pt868",
                "vn-narrow",
                "vn-deprecated",
            ]
        );
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
    }

    /// Token-gated like every other `/api/*` route (the middleware is shared,
    /// but this endpoint has no `State`, so pin that it really is behind it).
    #[tokio::test]
    async fn a_token_gates_presets_too() {
        let a = api("\n[web]\nlisten = \"127.0.0.1:0\"\ntoken = \"s3cret-token\"\n");
        let res = router(a)
            .oneshot(
                Request::builder()
                    .uri("/api/config/presets")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }
}
