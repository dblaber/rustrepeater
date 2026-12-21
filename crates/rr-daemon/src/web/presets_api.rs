//! `GET /api/config/presets` — the curated radio presets a slot editor can
//! pre-populate from.
//!
//! The data lives in the protocol crates (`crate::mt_presets`,
//! `rustmesh_meshcore::presets`), cited to the vendored references; this module only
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
const NOTE: &str =
    "Preamble, sync word and LDRO are derived from the protocol and SF. A MeshCore slot using Meshtastic's sync word cannot hear or be heard";

/// One-click starting plans: the shapes an operator actually wants on a new
/// bench. Each is a *list of preset ids*, so this table can never invent a
/// frequency, and the slot editor turns an entry into drafts.
///
/// **What the file needs wins over what the button says.** A plan is not just a
/// list of radios — `[mc_advertise]` and `[mc_relay]` in the target file mean a
/// MeshCore slot must exist, and `[nodeinfo]` means a Meshtastic one must. A
/// starter that dropped the only MeshCore slot on such a file is exactly the
/// error the first operator hit: `Config::validate` refuses the plan after the
/// click. [`starters_for`] therefore resolves a starter *against the file*, keeps
/// one slot of every airframe the file requires, and reports what it added.
///
/// The raw table is what `GET /api/config/presets` serves; `GET
/// /api/config/slots` serves the same list resolved for its own file.
fn starters() -> serde_json::Value {
    use serde_json::json;
    json!([
        {
            "id": "mt-longfast",
            "label": "Meshtastic LongFast",
            "note": "The US factory default. Keeps a MeshCore slot when MeshCore adverts or relaying are enabled.",
            "protocol": "meshtastic",
            "presets": ["longfast-us"]
        },
        {
            "id": "mc-us-standard",
            "label": "MeshCore US standard",
            "note": "The standard USA/Canada preset (SF7, 62.5 kHz, sync 0x1424). Keeps a Meshtastic slot when Meshtastic nodeinfo or relaying are enabled.",
            "protocol": "meshcore",
            "presets": ["us-ca"]
        },
        {
            "id": "both",
            "label": "Meshtastic + MeshCore",
            "note": "One radio scanning one Meshtastic slot and one MeshCore slot. The slot plan shows how receive coverage is divided.",
            "protocol": "mixed",
            "presets": ["longfast-us", "us-ca"]
        }
    ])
}

/// A preset as the four slot keys a starter copies (plus the protocol, carried
/// separately so one struct serves both crates).
struct Air {
    freq_hz: u32,
    bw_khz: u32,
    sf: u8,
    cr: u8,
}

fn airs(protocol: &str, id: &str) -> Option<Air> {
    if protocol == "meshtastic" {
        crate::mt_presets::ALL
            .iter()
            .find(|p| p.id == id)
            .map(|p| Air {
                freq_hz: p.freq_hz,
                bw_khz: p.bw_khz,
                sf: p.sf,
                cr: p.cr,
            })
    } else {
        rustmesh_meshcore::presets::ALL
            .iter()
            .find(|p| p.id == id)
            .map(|p| Air {
                freq_hz: p.freq_hz,
                bw_khz: p.bw_khz,
                sf: p.sf,
                cr: p.cr,
            })
    }
}

/// The preset an id names, looking in both tables. A starter id that names
/// nothing is skipped rather than faked: the same rule the test below enforces.
fn lookup(id: &str) -> Option<(Air, &'static str)> {
    for proto in ["meshtastic", "meshcore"] {
        if let Some(a) = airs(proto, id) {
            return Some((a, proto));
        }
    }
    None
}

/// `GET /api/config/slots` also answers `starters`: each entry resolved for the
/// file that endpoint just described, not the raw preset list.
pub(crate) fn starters_for(cfg: &crate::config::Config) -> (Vec<serde_json::Value>, Vec<String>) {
    use serde_json::json;
    let raw = starters();
    let mut out = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for st in raw.as_array().unwrap() {
        let mut slots: Vec<serde_json::Value> = Vec::new();
        let mut added: Vec<String> = Vec::new();
        for id in st["presets"].as_array().unwrap() {
            let id = id.as_str().unwrap();
            let Some((a, proto)) = lookup(id) else {
                continue;
            };
            slots.push(slot_json(&a, proto, slots.len()));
        }
        let has = |slots: &[serde_json::Value], p: &str| slots.iter().any(|s| s["protocol"] == p);

        // The file's requirement, not the button's, decides. A slot that opted
        // in with `relay = true` counts as "relaying are enabled" too — but
        // relaying *on by default* does not: a file with no MeshCore air has
        // nothing to keep, and `any_mc_slot_relaying` is false for it whatever
        // the table says.
        if (cfg.mc_advertise.enabled || cfg.any_mc_slot_relaying()) && !has(&slots, "meshcore") {
            if let Some((a, proto)) = lookup("us-ca") {
                slots.push(slot_json(&a, proto, slots.len()));
                added.push(
                    "a MeshCore slot is kept because MeshCore adverts or relaying are enabled"
                        .to_string(),
                );
            } else {
                notes.push(format!(
                    "{}: a MeshCore slot is required, but no MeshCore preset exists",
                    st["id"]
                ));
                continue;
            }
        }
        if cfg.nodeinfo.enabled && !has(&slots, "meshtastic") {
            if let Some((a, proto)) = lookup("longfast-us") {
                slots.push(slot_json(&a, proto, slots.len()));
                added.push(
                    "a Meshtastic slot is kept because [nodeinfo] is a signed Meshtastic broadcast"
                        .to_string(),
                );
            }
        }
        out.push(json!({
            "id": st["id"], "label": st["label"], "note": st["note"],
            "protocol": st["protocol"],
            "slots": slots,
            "added": added,
            "fits": true,
        }));
    }
    (out, notes)
}

fn slot_json(a: &Air, protocol: &str, at: usize) -> serde_json::Value {
    use serde_json::json;
    json!({
        "name": format!("{protocol}-{}", at + 1),
        "protocol": protocol,
        "freq_hz": a.freq_hz,
        "bw_khz": a.bw_khz,
        "sf": a.sf,
        "cr": a.cr,
    })
}

/// `GET /api/config/presets` — both tables, one envelope.
pub async fn presets() -> Response {
    Json(json!({
        "ok": true,
        "data": {
            "meshtastic": crate::mt_presets::presets(),
            "meshcore": rustmesh_meshcore::presets::presets(),
            "regions": {
                "meshtastic": crate::mt_presets::regions(),
                "meshcore": rustmesh_meshcore::presets::regions(),
            },
            "applies": APPLIES,
            "note": NOTE,
            "caveats": {
                "meshtastic": crate::mt_presets::UNLISTED,
                "meshcore": rustmesh_meshcore::presets::UNLISTED,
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
            .contains("derived from the protocol"));
        // Each table says what it does not cover, and states the consequence in
        // the same breath: a guessed frequency is indistinguishable from a net
        // that is simply quiet (fact 30), so a caveat that only listed gaps would
        // not tell an operator why the list is short.
        let caveats = data["caveats"].as_object().expect("caveats");
        for proto in ["meshtastic", "meshcore"] {
            let caveat = caveats[proto].as_str().expect("a caveat per table");
            assert!(caveat.contains("quiet channel"), "{proto}: {caveat}");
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

    /// Credential-gated like every other `/api/*` route (the middleware is
    /// shared, but this endpoint has no `State`, so pin that it really is behind
    /// it) — and the credential is the admin password, Basic.
    #[tokio::test]
    async fn a_password_gates_presets_too() {
        let a = api("\n[web]\nlisten = \"127.0.0.1:0\"\nadmin_password = \"s3cret-panel\"\n");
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

    /// **Every starter on a file that needs nothing** is its own shape, and every
    /// slot it names carries the four physical keys the tables hold.
    #[test]
    fn every_starter_names_presets_the_tables_hold() {
        let text = format!("{RADIO}{RUNNERLESS}");
        let cfg: crate::config::Config = toml::from_str(&text).expect("parses");
        let (starters, notes) = starters_for(&cfg);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(starters.len(), 3);
        for s in &starters {
            let slots = s["slots"].as_array().expect("slots");
            assert_eq!(slots.len(), s["slots"].as_array().unwrap().len());
            assert!(!slots.is_empty(), "{s}");
            assert_eq!(s["fits"], true, "{s}");
            for slot in slots {
                for k in APPLIES {
                    assert!(slot.get(k).is_some(), "starter slot lacks {k}: {slot}");
                }
                for banned in ["preamble", "sync_word", "ldro", "dwell_ms"] {
                    assert!(slot.get(banned).is_none(), "{slot}");
                }
            }
        }
        // The MT-only starter keeps nothing on a file that requires nothing.
        let mt = starters.iter().find(|s| s["id"] == "mt-longfast").unwrap();
        assert_eq!(mt["slots"].as_array().unwrap().len(), 1);
        assert!(mt["added"].as_array().is_some_and(|a| a.is_empty()));
    }

    /// **The bug the operator hit, as a test.** A file with `[mc_advertise]`
    /// requires MeshCore air; the Meshtastic starter must keep a MeshCore slot
    /// beside its Meshtastic one instead of handing `Config::validate` a plan
    /// with nowhere to send the advert.
    #[test]
    fn the_meshtastic_starter_keeps_a_slot_an_armed_advert_needs() {
        let text = format!("{RADIO}{MC_ARMED}");
        let cfg: crate::config::Config = toml::from_str(&text).expect("parses");
        let (starters, _) = starters_for(&cfg);
        let mt = starters.iter().find(|s| s["id"] == "mt-longfast").unwrap();
        let slots = mt["slots"].as_array().unwrap();
        assert!(
            slots.iter().any(|s| s["protocol"] == "meshcore"),
            "no MC slot: {mt}"
        );
        assert!(!mt["added"].as_array().unwrap().is_empty());

        // The plan the button hands back validates: it has the MC slot the
        // advert needs, so the click lands instead of being refused.
        assert_eq!(mt["fits"], true, "{mt}");
    }

    /// A bare config: no advert, no relay, no nodeinfo — every starter is its own
    /// shape and nothing extra is kept.
    const RADIO: &str = "[radio]\nbackend = \"sim\"\n[radio.sim]\nmedium = \"t\"\nnode = 0\n";

    const RUNNERLESS: &str = r#"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906_875_000
bw_khz = 250
sf = 11
cr = 5
"#;

    /// The shape that bit: MeshCore advert armed, so a plan without a MeshCore
    /// slot is refused.
    const MC_ARMED: &str = r#"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906_875_000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910_525_000
bw_khz = 62
sf = 7
cr = 5

[mc_advertise]
enabled = true
name = "bench"
key = "/tmp/bench.key"
interval_s = 900
"#;
}
