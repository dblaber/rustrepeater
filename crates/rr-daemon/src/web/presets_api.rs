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
//! `region`, `note`) cannot be mistaken for slot keys. `regions` is the same two
//! tables grouped by region — the menu the official clients lead with, and what
//! a picker filters by. The protocol crates derive it from the rows, so a region
//! with no presets cannot be offered.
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

/// One-click starting plans: the shapes an operator actually wants on a new
/// bench, each a set of slots rather than a single air. This is the "easy to
/// click" half of the editor — a button that fills the drafts from a cited
/// preset, not a named plan to manage. It is served from here (not built in the
/// UI) so a client cannot invent a combination the daemon has no row for, and
/// every entry names the preset ids it is made of.
///
/// Rules kept deliberately:
/// * **only physical keys**: each slot is the same five `applies` keys a preset
///   carries, so the derived preamble/sync/LDRO come from the protocol as usual;
/// * **no defaults invented**: a slot that has no cited preset (an arbitrary
///   frequency) is not offered — a wrong number reads as silence (fact 30);
/// * **the MeshCore-only and the Meshtastic-only shapes are separate** rather
///   than a merged "everything" button, because a plan is a schedule.
fn starters() -> serde_json::Value {
    use serde_json::json;
    json!([
        {
            "id": "mt-longfast",
            "label": "Meshtastic LongFast",
            "note": "One Meshtastic slot on the US factory default. Pair it with your channel key; nothing else needs a value.",
            "protocol": "meshtastic",
            "presets": ["longfast-us"]
        },
        {
            "id": "mc-us-standard",
            "label": "MeshCore US standard",
            "note": "One MeshCore slot on the region standard preset (SF7/62.5k, sync 0x1424). The net this bench has worked with.",
            "protocol": "meshcore",
            "presets": ["us-ca"]
        },
        {
            "id": "both-airs",
            "label": "Both airs (Meshtastic + MeshCore)",
            "note": "The deployment shape this project runs: one radio scanning one Meshtastic slot and one MeshCore slot. Coverage is split between them; open the derived table to see by how much.",
            "protocol": "mixed",
            "presets": ["longfast-us", "us-ca"]
        }
    ])
}

/// `GET /api/config/presets` — both tables, one envelope.
pub async fn presets() -> Response {
    Json(json!({
        "ok": true,
        "data": {
            "meshtastic": rr_meshtastic::presets::presets(),
            "meshcore": rr_meshcore::presets::presets(),
            "regions": {
                "meshtastic": rr_meshtastic::presets::regions(),
                "meshcore": rr_meshcore::presets::regions(),
            },
            "starters": starters(),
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

    /// The region menu is the same table grouped, graded on the wire: every entry
    /// names a region the menu offers, every menu entry counts exactly the
    /// entries that carry it, and both menus lead with the region of the table's
    /// first entry — so a picker's first region and first preset are the same
    /// measured air. A menu that offered a region no entry carries would show an
    /// empty list under a name that promises rows.
    #[tokio::test]
    async fn the_region_menu_accounts_for_every_entry() {
        let (_, v) = get("/api/config/presets").await;
        let data = &v["data"];
        for proto in ["meshtastic", "meshcore"] {
            let entries = data[proto].as_array().unwrap();
            let menu = data["regions"][proto]
                .as_array()
                .expect("a region menu per table");
            assert!(!menu.is_empty(), "{proto} has no region menu");
            for e in entries {
                let code = e["region"].as_str().unwrap();
                assert!(
                    menu.iter().any(|r| r["code"] == code),
                    "{proto} entry {} names region {code}, which the menu does not offer",
                    e["id"]
                );
            }
            assert_eq!(
                menu.iter()
                    .map(|r| r["count"].as_u64().unwrap())
                    .sum::<u64>(),
                entries.len() as u64,
                "{proto}: the menu's counts do not account for every entry"
            );
            for r in menu {
                assert_eq!(
                    r["count"].as_u64().unwrap(),
                    entries.iter().filter(|e| e["region"] == r["code"]).count() as u64,
                    "{proto} region {r} drifted from its entries"
                );
                assert!(!r["label"].as_str().unwrap().is_empty(), "{r}");
                assert_ne!(
                    r["label"], r["code"],
                    "{proto} region {r} is still showing its code"
                );
            }
            assert_eq!(menu[0]["code"], entries[0]["region"], "{proto}");
        }
        // The Meshtastic menu is the one with a legal envelope to state, because
        // firmware publishes one; the label has to carry the band the fields do.
        let us = &data["regions"]["meshtastic"][0];
        assert_eq!(us["code"], "US");
        assert_eq!(us["band_start_mhz"], 902.0);
        assert_eq!(us["band_end_mhz"], 928.0);
        assert_eq!(us["duty_percent"], 100.0);
        assert_eq!(us["power_dbm"], 30);
        assert_eq!(us["default_preset"], "LongFast");
        assert_eq!(us["default_id"], "longfast-us");
        assert_eq!(us["verified"], true);
        assert!(
            us["label"].as_str().unwrap().contains("902\u{2013}928 MHz"),
            "{us} label contradicts its band fields"
        );
        // And MeshCore answers none of that, because it has no source for it: an
        // invented duty cycle would be a legal claim with no citation.
        let mc = &data["regions"]["meshcore"][0];
        for absent in [
            "band_start_mhz",
            "band_end_mhz",
            "duty_percent",
            "power_dbm",
            "default_id",
        ] {
            assert!(mc.get(absent).is_none(), "meshcore region carries {absent}");
        }
        assert_eq!(mc["code"], "US/CA");
        assert_eq!(mc["label"], "USA/Canada");
        assert_eq!(mc["verified"], true);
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
                "shortturbo-us",
                "mediumturbo-us",
                "shortfast-us",
                "shortslow-us",
                "mediumfast-us",
                "mediumslow-us",
                "longmoderate-us",
                "longslow-us",
                "longfast-eu868",
                "shortfast-eu868",
                "shortslow-eu868",
                "mediumfast-eu868",
                "mediumslow-eu868",
                "longmoderate-eu868",
                "longslow-eu868",
                "longfast-eu433",
                "shortfast-eu433",
                "shortslow-eu433",
                "mediumfast-eu433",
                "mediumslow-eu433",
                "shortturbo-eu433",
                "mediumturbo-eu433",
                "longturbo-eu433",
                "longmoderate-eu433",
                "longslow-eu433",
                "liteslow-eu866",
                "litefast-eu866",
                "narrowslow-eun868",
                "narrowfast-eun868",
            ]
        );
        // The Meshtastic table is region-by-region, widest bandwidth first, and
        // leads with the one air this bench has received.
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

    /// **Every starter names presets that exist.** A button whose preset id is
    /// not in either table would fill nothing and say nothing — the operator
    /// would conclude the editor is broken instead of spotting a typo here.
    #[tokio::test]
    async fn every_starter_names_presets_the_tables_hold() {
        let (_, v) = get("/api/config/presets").await;
        let known: std::collections::HashSet<String> = ["meshtastic", "meshcore"]
            .iter()
            .flat_map(|p| {
                v["data"][p]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|e| e["id"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            })
            .collect();
        let starters = v["data"]["starters"].as_array().expect("starters");
        assert!(!starters.is_empty());
        for s in starters {
            assert!(!s["id"].as_str().unwrap().is_empty());
            assert!(!s["label"].as_str().unwrap().is_empty());
            assert!(!s["note"].as_str().unwrap().is_empty());
            let ids = s["presets"].as_array().expect("preset ids");
            assert!(!ids.is_empty(), "{s}");
            for id in ids {
                let id = id.as_str().unwrap();
                assert!(
                    known.contains(id),
                    "starter {} names unknown preset {id}",
                    s["id"]
                );
            }
        }
    }
}
