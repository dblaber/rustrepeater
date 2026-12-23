//! Tests for the slots endpoints: the rewrite is graded on the text it produces
//! (a diff is a promise about bytes), and the validation is graded on the answer
//! `Config::validate` gives — not on this module's own idea of a good plan.

use super::*;

/// A file with a comment above the region and another section below it: the two
/// things a re-serialising editor would silently destroy.
const BASE: &str = r#"
# rustrepeater — bench config
[device]
name = "slots-api-test"

[radio]
name = "bench-1"
backend = "sim"
[radio.sim]
medium = "slots-api-test"
node = 0
speed = 50

# The scan plan.
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5   # LongFast
dwell_ms = 2250

# Anything between slot blocks is part of the region, so it goes when the
# region is rebuilt — the diff shows it leaving.
[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
sync_word = 0x1424
ldro = "auto"

[relay]
role = "client"
"#;

/// A file whose tables alternate with slot blocks: the region is not contiguous
/// and cannot be replaced without taking `[duty]` with it.
const INTERLEAVED: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "slots-api-test"

[slot]
name = "a"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[duty]
window_s = 3600

[[slots]]
name = "b"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 12
cr = 8
"#;

/// A file with a line in the region that is not a key and not a header.
const GARBLED: &str = r#"
[radio]
backend = "sim"

[slot]
name = "a"
protocol = "meshtastic"
freq_hz = 906875000
this is not toml
bw_khz = 250
sf = 11
cr = 5
"#;

fn slot(name: &str, protocol: &str, freq_hz: u32, sf: u8) -> Value {
    json!({
        "name": name,
        "protocol": protocol,
        "freq_hz": freq_hz,
        "bw_khz": if protocol == "meshcore" { 62 } else { 250 },
        "sf": sf,
        "cr": 5,
    })
}

fn body(slots: Value, base: Option<&str>) -> String {
    let mut b = json!({ "slots": slots });
    if let Some(t) = base {
        b["base_toml"] = json!(t);
    }
    b.to_string()
}

/// `body` with the caller's own answer for `restart` attached. Leaving the field
/// out (what [`body`] does) *is* the production default: a plan that moved the
/// file also parks the daemon's own reload, so the new plan is on the air without
/// a second click. A test that wants the old staged shape — write the file, arm
/// nothing — names `false` here.
fn body_restart(slots: Value, restart: bool) -> String {
    let mut b: Value = serde_json::from_str(&body(slots, None)).expect("the helper's own body");
    b["restart"] = json!(restart);
    b.to_string()
}

/// The drafts the running file describes, read back the way `GET` serves them.
fn base_drafts() -> Vec<SlotDraft> {
    let cfg: Config = toml::from_str(BASE).expect("BASE parses");
    cfg.scan_plan()
        .iter()
        .map(|s| SlotDraft::from(*s))
        .collect()
}

fn parse(text: &str) -> Config {
    let cfg: Config = toml::from_str(text).expect("the rewritten file parses as TOML");
    cfg.validate().expect("the rewritten file validates");
    cfg
}

fn keys_of(table: &toml_edit::Table) -> Vec<String> {
    table.iter().map(|(k, _)| k.to_string()).collect()
}

#[test]
fn a_round_trip_of_the_running_plan_changes_only_the_comment_it_cannot_keep() {
    let drafts = base_drafts();
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    let (changed, diff) = unified_diff(BASE, &new);
    assert!(changed, "a comment line between blocks has nowhere to go");

    // What leaves: a comment line that sits *between* slot blocks, because the
    // region is rebuilt from blocks and it belongs to none of them. What stays:
    // every key, in the file's own spelling, inline comment included — a diff
    // about formatting is a diff that hides the change you came here to make.
    assert!(
        diff.contains("-# Anything between slot blocks"),
        "the comment between the two blocks leaves:\n{diff}"
    );
    assert!(
        diff.contains(" cr = 5   # LongFast")
            && !diff.contains("-cr = 5")
            && !diff.contains("+cr = 5"),
        "an inline comment on a key that did not move stays with it:\n{diff}"
    );
    for key in [
        "freq_hz",
        "bw_khz",
        "dwell_ms",
        "protocol",
        "sync_word",
        "ldro",
    ] {
        assert!(
            !diff.contains(&format!("-{key}")) && !diff.contains(&format!("+{key}")),
            "a round trip must not touch {key}:\n{diff}"
        );
    }
    assert!(
        !diff.contains("-name") && !diff.contains("+name"),
        "a round trip must not touch names:\n{diff}"
    );
    // Everything outside the region is byte-identical, header comment included.
    let head = &BASE[..BASE.find("[slot]").unwrap()];
    assert!(
        new.starts_with(head),
        "the bytes before the plan changed:\n{new}"
    );
    assert!(new.ends_with(&BASE[BASE.find("[relay]").unwrap()..]));
    // And the plan it describes is the plan we started with.
    let cfg = parse(&new);
    let names: Vec<&str> = cfg.scan_plan().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["longfast", "meshcore-us"]);
}

#[test]
fn a_rewritten_file_keeps_every_key_the_editor_never_touched() {
    let drafts = base_drafts();
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    let doc: toml_edit::DocumentMut = new.parse().expect("valid TOML");
    for table in ["device", "radio", "relay"] {
        assert!(doc.get(table).is_some(), "{table} vanished:\n{new}");
    }
    assert_eq!(
        doc["relay"]["role"].as_str(),
        Some("client"),
        "a rewrite may not touch [relay]"
    );
    // The sync word stays the *number* the file had, not a string or a hex form.
    let slots = doc["slots"].as_array_of_tables().expect("[[slots]]");
    assert_eq!(slots.len(), 1);
    assert_eq!(
        slots.get(0).unwrap()["sync_word"].as_integer(),
        Some(0x1424),
        "a sync word written as a number stays one"
    );
}

#[test]
fn an_added_a_removed_and_an_edited_slot_all_show_up_in_the_diff() {
    let mut drafts = base_drafts();
    drafts[0].sf = 12; // edited
    drafts.remove(1); // removed
    let added = SlotDraft {
        name: "probe".into(),
        protocol: "meshtastic".into(),
        freq_hz: 915_000_000,
        bw_khz: 500,
        sf: 9,
        cr: 6,
        preamble: Some(16),
        sync_word: None,
        ldro: None,
        dwell_ms: None,
        radio: None,
        duty_pct: Some(2),
        role: None,
        relay: None,
        identities: None,
        identity: None,
    };
    drafts.push(added);

    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    let (changed, diff) = unified_diff(BASE, &new);
    assert!(changed);
    assert!(
        diff.contains("-sf = 11"),
        "the edit is not in the diff:\n{diff}"
    );
    assert!(
        diff.contains("+sf = 12"),
        "the edit is not in the diff:\n{diff}"
    );
    assert!(
        diff.contains("-name = \"meshcore-us\""),
        "the removal is not in the diff:\n{diff}"
    );
    assert!(
        diff.contains("+name = \"probe\""),
        "the addition is not in the diff:\n{diff}"
    );

    let cfg = parse(&new);
    let plan = cfg.scan_plan();
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].name, "longfast");
    assert_eq!(plan[0].sf, 12, "the first draft is the primary slot");
    assert_eq!(plan[1].name, "probe");
    assert_eq!(plan[1].duty_pct, Some(2));
    // Unset keys are absent, so the derived defaults still follow the protocol.
    assert_eq!(plan[1].sync_word, None);
    assert_eq!(
        plan[1].sync_word(),
        0x24B4,
        "a Meshtastic slot's own sync word"
    );
    assert_eq!(plan[1].preamble, Some(16));
}

#[test]
fn slot_blocks_are_rebuilt_in_order_with_the_canonical_keys_only() {
    let drafts = base_drafts();
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    let doc: toml_edit::DocumentMut = new.parse().unwrap();
    let primary = doc["slot"].as_table().expect("[slot]");
    assert_eq!(
        keys_of(primary),
        ["name", "protocol", "freq_hz", "bw_khz", "sf", "cr", "dwell_ms"],
        "the canonical key order, unset keys last-to-none"
    );
    let extra = doc["slots"].as_array_of_tables().unwrap();
    assert_eq!(
        keys_of(extra.get(0).unwrap()),
        [
            "name",
            "protocol",
            "freq_hz",
            "bw_khz",
            "sf",
            "cr",
            "sync_word",
            "ldro"
        ]
    );
    // One `[slot]` header and one `[[slots]]` header, however many blocks there
    // were: the array is rebuilt, so a stale `[[slots]]` cannot survive a removal.
    let headers: Vec<&str> = new
        .lines()
        .filter(|l| l.trim() == "[slot]" || l.trim() == "[[slots]]")
        .collect();
    assert_eq!(headers, ["[slot]", "[[slots]]"]);
}

#[test]
fn a_file_that_is_not_a_slot_region_is_refused_not_flattened() {
    let drafts = base_drafts();
    let err = rewrite_slots(INTERLEAVED, &drafts).expect_err("interleaved");
    assert!(
        err.contains("[duty]"),
        "the refusal names the table in the way: {err}"
    );

    let err = rewrite_slots(GARBLED, &drafts).expect_err("garbage");
    assert!(err.contains("line 9"), "the refusal names the line: {err}");

    // A file with no slot block at all is a refusal too, not an append: `slot` is
    // a required key, so such a file cannot be running and guessing where to put
    // one is a guess about someone's file.
    let err = rewrite_slots("[radio]\nbackend = \"sim\"\n", &drafts).expect_err("no region");
    assert!(err.contains("[slot]"), "{err}");
}

#[test]
fn a_draft_that_cannot_be_a_slot_is_refused_before_the_file_is_touched() {
    let cases = [
        (json!([]), "at least one slot"),
        (
            json!([slot("", "meshtastic", 906_875_000, 11)]),
            "needs a name",
        ),
        (
            json!([
                slot("a", "meshtastic", 906_875_000, 11),
                slot("a", "meshcore", 910_525_000, 7)
            ]),
            "used twice",
        ),
        (
            json!([slot("a", "lora", 906_875_000, 11)]),
            "protocol must be one of",
        ),
        (
            json!([{ "name": "a", "protocol": "meshtastic", "freq_hz": 906_875_000,
                     "bw_khz": 250, "sf": 11, "cr": 5, "ldro": "maybe" }]),
            "ldro must be one of",
        ),
        (
            json!([slot("a", "meshcore", 0, 7)]),
            "freq_hz must not be 0",
        ),
        (
            json!([{ "name": "a", "protocol": "meshtastic", "freq_hz": 906_875_000,
                     "bw_khz": 250, "sf": 13, "cr": 5 }]),
            "sf must be between",
        ),
        (
            json!([{ "name": "a", "protocol": "meshtastic", "freq_hz": 906_875_000,
                     "bw_khz": 250, "sf": 11, "cr": 4 }]),
            "cr must be between",
        ),
    ];
    for (slots, want) in cases {
        let err = first_draft_error(
            &serde_json::from_value::<Vec<SlotDraft>>(slots.clone())
                .unwrap_or_else(|e| panic!("{want}: drafts must parse: {e}")),
        )
        .unwrap_or_else(|| panic!("{want}: these drafts were accepted: {slots}"));
        assert!(err.contains(want), "{want}: got {err:?}");
    }
}

#[test]
fn a_draft_with_an_unknown_key_is_refused_by_the_parser() {
    // `deny_unknown_fields` is what stops a typo (`duty_percent`) becoming a slot
    // that quietly has no duty budget.
    let err = serde_json::from_str::<SlotsBody>(
        r#"{"slots":[{"name":"a","protocol":"meshtastic","freq_hz":906875000,
             "bw_khz":250,"sf":11,"cr":5,"duty_percent":5}]}"#,
    )
    .expect_err("unknown key");
    assert!(err.to_string().contains("duty_percent"), "{err}");
}

#[test]
fn a_plan_is_validated_by_the_same_check_the_config_endpoints_use() {
    // Fact 30: a MeshCore slot on Meshtastic's sync word is deaf in both
    // directions and looks exactly like a quiet net. That rule lives in
    // `Config::validate`; this endpoint's job is to surface it, so the drafts are
    // refused here and never written.
    let bad = json!([
        slot("longfast", "meshtastic", 906_875_000, 11),
        {
            "name": "meshcore-us", "protocol": "meshcore", "freq_hz": 910_525_000,
            "bw_khz": 62, "sf": 7, "cr": 5, "sync_word": 0x24B4
        }
    ]);
    let drafts: Vec<SlotDraft> = serde_json::from_value(bad).unwrap();
    assert!(first_draft_error(&drafts).is_none(), "shape is fine");
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    let err = check(&new).expect_err("the wrong sync word is refused");
    assert!(
        err.contains("sync_word") && err.contains("cannot receive its own protocol's frames"),
        "{err}"
    );

    // The same is true of the values this module refuses to invent: a slot whose
    // dwell is shorter than the frame it expects is legal TOML and blind on air,
    // so `check` warns about it rather than the endpoint hiding it.
    let blind = json!([{ "name": "a", "protocol": "meshtastic", "freq_hz": 906_875_000,
                         "bw_khz": 250, "sf": 11, "cr": 5, "dwell_ms": 400 }]);
    let drafts: Vec<SlotDraft> = serde_json::from_value(blind).unwrap();
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    let (_, warnings) = check(&new).expect("a short dwell is legal, just blind");
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("frames cannot complete")),
        "no warning about the blind dwell: {warnings:?}"
    );
}

/// What a no-op POST must never claim: a line it did not need to change. This is
/// the property the raw-value preservation in `render_slots` exists for — without
/// it, a plan written `freq_hz = 906_875_000` comes back as `906875000` and the
/// operator reads a change that was never made.
#[test]
fn a_no_op_never_claims_to_have_moved_a_key_the_request_did_not_change() {
    let drafts = base_drafts();
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    let (_changed, diff) = unified_diff(&new.clone(), &new);
    assert!(diff.is_empty(), "a file against itself has no diff: {diff}");
    // And the thing a no-op POST must never claim.
    let (_, same) = unified_diff(BASE, &rewrite_slots(BASE, &drafts).unwrap());
    assert!(
        !same.contains("+freq_hz") && !same.contains("-freq_hz"),
        "a no-op must not move a frequency:\n{same}"
    );
}

#[test]
fn the_view_names_the_radio_a_slot_belongs_to_and_says_what_it_derived() {
    let mut drafts = base_drafts();
    drafts[0].radio = Some("bench-1".into());
    drafts[0].sync_word = Some(0x24B4);
    drafts[0].preamble = Some(16);
    drafts[0].ldro = Some("off".into());
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    let cfg = parse(&new);
    let plan = cfg.scan_plan();
    let view = slot_view(&plan, Some(&cfg));
    assert_eq!(view[0]["radio"], "bench-1");
    assert_eq!(view[0]["primary"], true);
    assert_eq!(
        view[0]["duty_pct"], 30,
        "`[duty] budget_pct` is the fallback when the slot sets none"
    );
    assert_eq!(
        view[0]["draft"]["radio"], "bench-1",
        "the draft is editable"
    );
    assert_eq!(view[0]["draft"]["sync_word"], 0x24B4);
    assert_eq!(view[0]["effective"]["preamble"], "16", "set, so a string");
    assert_eq!(view[0]["effective"]["derived_preamble"], 16);
    assert_eq!(view[0]["effective"]["sync_word"], "0x24B4");
    assert_eq!(view[0]["effective"]["derived_sync_word"], "0x24B4");
    assert_eq!(view[0]["effective"]["ldro"], "off");

    // The second slot sets none of them: the raw fields are null, the derived
    // ones carry the protocol's own answer.
    assert_eq!(view[1]["draft"]["sync_word"], 0x1424, "the file has it");
    assert_eq!(view[1]["effective"]["preamble"], Value::Null);
    assert_eq!(view[1]["effective"]["derived_preamble"], 32, "MeshCore SF7");
    assert_eq!(view[1]["effective"]["ldro"], "auto");
    assert_eq!(view[1]["effective"]["derived_ldro"], "auto");
    assert_eq!(view[1]["radio"], "bench-1", "[radio] name");

    // Without a config, the two file-level facts are null instead of invented.
    let bare_slots: Vec<Slot> = drafts.iter().map(Slot::from).collect();
    let bare_refs: Vec<&Slot> = bare_slots.iter().collect();
    let bare = slot_view(&bare_refs, None);
    assert_eq!(
        bare[0]["radio"], "bench-1",
        "a drafted label needs no file to be reported"
    );
    assert_eq!(
        bare[1]["radio"],
        Value::Null,
        "and a slot with none is not handed the primary's name by guess"
    );
    assert_eq!(bare[1]["duty_pct"], Value::Null);
    assert!(
        bare[0]["effective"]["coverage_pct"].is_number(),
        "coverage of the drafted plan is still computable"
    );
}

// ---------------------------------------------------------------------------
// The role key: what the picker can set, what the file gets, what the view says.
// ---------------------------------------------------------------------------

#[test]
fn a_slot_that_names_its_role_keeps_it_and_the_view_says_where_it_came_from() {
    // Untouched BASE: the Meshtastic air plays `[relay] role` and says so.
    let cfg = parse(BASE);
    let plan = cfg.scan_plan();
    let view = slot_view(&plan, Some(&cfg));
    assert_eq!(view[0]["role"], "client", "[relay] role = \"client\"");
    assert_eq!(view[0]["role_source"], "relay");
    assert_eq!(view[0]["draft"]["role"], Value::Null, "the slot names none");
    assert_eq!(
        view[1]["role"],
        Value::Null,
        "a MeshCore slot's role is null: MeshCore has no device roles, so \
         printing the Meshtastic default there would be a claim of ours"
    );
    assert_eq!(view[1]["role_source"], Value::Null);

    let mut drafts = base_drafts();
    drafts[0].role = Some("router".into());
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    assert!(
        new.contains("role = \"router\""),
        "the key is written into the slot block:\n{new}"
    );

    let cfg = parse(&new);
    let plan = cfg.scan_plan();
    assert_eq!(plan[0].role, Some("router".into()));
    assert_eq!(
        plan[0].role(cfg.mt_role()),
        rustmesh_meshtastic::role::Role::Router,
        "this air plays router even though [relay] role is client"
    );

    let view = slot_view(&plan, Some(&cfg));
    assert_eq!(view[0]["role"], "router");
    assert_eq!(view[0]["role_source"], "slot", "and the view says which");
    assert_eq!(view[0]["draft"]["role"], "router");

    // A `role` on a MeshCore slot is preserved (the engine warns about it at
    // startup), so the editor cannot silently erase a key it does not use.
    let mut mc = base_drafts();
    mc[1].role = Some("router_late".into());
    let new = rewrite_slots(BASE, &mc).expect("rewrite");
    let cfg = parse(&new);
    let plan = cfg.scan_plan();
    assert_eq!(plan[1].role, Some("router_late".into()));
    let view = slot_view(&plan, Some(&cfg));
    assert_eq!(view[1]["role"], Value::Null);
    assert_eq!(view[1]["draft"]["role"], "router_late");
}

#[test]
fn an_unknown_role_is_refused_by_name_and_the_canonical_spelling_is_written() {
    let mut drafts = base_drafts();
    drafts[0].role = Some("repeater".into());
    let err = first_draft_error(&drafts).expect("refused");
    assert!(
        err.contains("role") && err.contains("router_late"),
        "the refusal names the key and the choices: {err}"
    );

    // A valid role in any spelling `[relay] role` accepts is written as the name
    // the config layer and the banner print, so the file has one spelling.
    let mut drafts = base_drafts();
    drafts[0].role = Some("Router-Late".into());
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    assert!(
        new.contains("role = \"router_late\""),
        "normalised on the way in:\n{new}"
    );
    let cfg = parse(&new);
    assert_eq!(
        cfg.scan_plan()[0].role(cfg.mt_role()),
        rustmesh_meshtastic::role::Role::RouterLate
    );
}

#[test]
fn a_role_key_that_did_not_move_keeps_the_files_own_text() {
    let mut drafts = base_drafts();
    drafts[0].role = Some("router".into());
    let once = rewrite_slots(BASE, &drafts).expect("first");
    let cfg = parse(&once);
    let plan: Vec<SlotDraft> = cfg.scan_plan().into_iter().map(SlotDraft::from).collect();
    let (changed, diff) = unified_diff(&once, &rewrite_slots(&once, &plan).expect("second"));
    assert!(
        !changed,
        "posting the plan back untouched changes nothing:\n{diff}"
    );
}

// ---------------------------------------------------------------------------
// The endpoints themselves: status codes, and the promise that nothing is written.
// ---------------------------------------------------------------------------

use axum::body::Body;
use axum::http::{Method, Request};
use http_body_util::BodyExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

use crate::server::Shared;
use crate::web::router;

static RUNS: AtomicUsize = AtomicUsize::new(0);

fn tmp_dir() -> std::path::PathBuf {
    std::env::temp_dir()
}

/// A run that really was started from a config file: `Api::new` reads
/// `running_text` back from `Config::source`, so "has a file to rewrite" can only
/// be tested by writing one.
struct Run {
    path: std::path::PathBuf,
}

impl Run {
    fn new(text: &str) -> Self {
        let path = tmp_dir().join(format!(
            "rr-slots-{}-{}.toml",
            std::process::id(),
            RUNS.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, text).expect("write the config file");
        Self { path }
    }

    fn api(&self) -> Arc<Api> {
        let cfg = crate::config::load(&self.path).expect("the file loads and validates");
        let shared = Arc::new(Shared::new("web", vec![]));
        shared.set_monitor(false);
        Arc::new(Api::new(shared, &cfg))
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn call(api: Arc<Api>, method: Method, uri: &str, body: &str) -> (StatusCode, Value) {
    let res = router(api)
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.collect().await.expect("the body collects").to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn get_answers_the_plan_as_drafts_with_what_the_chip_would_arm() {
    let run = Run::new(BASE);
    let api = run.api();
    let (status, v) = call(api, Method::GET, "/api/config/slots", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["data"]["source"], run.path.display().to_string());
    assert_eq!(v["data"]["rewritable"], true);
    assert_eq!(v["data"]["is_fabric"], false);
    assert_eq!(
        v["data"]["matches_running"], true,
        "a file nobody has applied over still says what the run is doing"
    );
    assert_eq!(
        v["data"]["note"],
        Value::Null,
        "an ordinary run has nothing to warn about"
    );
    assert_eq!(v["data"]["radios"][0]["name"], "bench-1");
    assert_eq!(v["data"]["frame_bytes"], DWELL_FRAME_BYTES as u64);
    assert!(v["data"]["cycle_ms"].as_u64().unwrap() > 0);

    let slots = v["data"]["slots"].as_array().expect("slots array");
    assert_eq!(slots.len(), 2);
    assert_eq!(slots[0]["name"], "longfast");
    assert_eq!(slots[0]["primary"], true);
    assert_eq!(
        slots[0]["effective"]["dwell_ms"], 2250,
        "the file's own dwell"
    );
    assert_eq!(
        slots[0]["effective"]["airtime_128b_ms"], 2000,
        "SF11/250/CR5 at 128 B is the number the dwell was derived from"
    );
    assert_eq!(slots[0]["effective"]["rx_window_ms"], 250);
    assert_eq!(slots[0]["effective"]["blind"], false);
    assert_eq!(
        slots[1]["effective"]["derived_preamble"], 32,
        "MeshCore SF7"
    );
    assert_eq!(slots[1]["effective"]["derived_sync_word"], "0x1424");
    assert_eq!(
        v["data"]["effective"]["slots"][0]["name"], "longfast",
        "the plan-wide view is config_api::summary, not a second implementation"
    );

    // `base=true` describes text instead of the run — and refuses to guess which.
    let api = run.api();
    let (status, v) = call(api.clone(), Method::GET, "/api/config/slots?base=true", "").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("needs the TOML"));
    let (status, v) = call(
        api,
        Method::GET,
        &format!("/api/config/slots?base=true&toml={}", urlencoded(BASE)),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["slots"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn post_answers_the_candidate_and_the_diff_and_writes_it() {
    let run = Run::new(BASE);
    let api = run.api();
    let before = std::fs::read_to_string(&run.path).expect("read the file");

    let mut drafts = base_drafts();
    drafts[0].sf = 12;
    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body(serde_json::to_value(&drafts).unwrap(), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["changed"], true);
    assert_eq!(
        v["data"]["restart_required"], true,
        "a new plan means a new run"
    );
    assert!(v["data"]["new_toml"]
        .as_str()
        .expect("new_toml")
        .contains("sf = 12"));
    assert!(v["data"]["diff"]
        .as_str()
        .expect("diff")
        .contains("-sf = 11"));
    assert_eq!(v["error"], Value::Null);
    // The default is the point: the plan write *is* the apply. The note collapses
    // to the one word the live line is about to show a spinner beside, and the
    // proof the run is on its way is the parked request the scan loop reads at the
    // top of its next iteration.
    assert_eq!(v["data"]["restarting"], true, "{v}");
    assert_eq!(v["data"]["note"], "restarting", "{v}");
    assert_eq!(
        crate::web::config_api::take_parked_restart(&api.shared).await,
        Some(crate::restart::Target::Same),
        "the loop is what reloads, and this write asked it"
    );
    assert_eq!(v["data"]["written"], run.path.display().to_string());
    assert_eq!(
        v["data"]["slots"][0]["sf"], 12,
        "the answer describes the plan just written"
    );
    assert_eq!(v["data"]["effective"]["slots"][0]["sf"], 12);

    // The write happened, and only the slot region moved; the run itself has not
    // retuned yet, because the scan loop owns the radio and it leaves at the top
    // of its next iteration — not when the HTTP handler returns.
    let written = std::fs::read_to_string(&run.path).expect("re-read the file");
    assert_ne!(written, before, "a changed plan is written");
    assert!(
        written.contains("sf = 11") || written.contains("sf = 12"),
        "{written}"
    );
    assert_eq!(api.running.slot.sf, 11, "the armed plan is unchanged");
    assert!(api.shared.take_tx().is_none(), "and no transmit was parked");
}

/// The opt-out, which is what a script staging several writes behind one reload
/// sends: the file still moves, the answer still says what is pending, and nothing
/// is parked. This is also the shape a `[[radios]]` run always gets (that route
/// refuses to re-exec a process serving every radio), so the clause it keeps is
/// not decoration — it is the only answer that run has.
#[tokio::test]
async fn a_staged_plan_write_writes_the_file_and_parks_nothing() {
    let run = Run::new(BASE);
    let api = run.api();

    let mut drafts = base_drafts();
    drafts[0].sf = 12;
    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body_restart(serde_json::to_value(&drafts).unwrap(), false),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["changed"], true);
    assert_eq!(v["data"]["restarting"], false, "{v}");
    assert_eq!(v["data"]["restart_required"], true);
    assert!(
        v["data"]["note"]
            .as_str()
            .unwrap()
            .contains("restart to apply"),
        "with nothing parked, the route's own clause is the whole answer: {v}"
    );
    assert_eq!(api.shared.take_restart(), None, "staged, not parked");
    assert!(std::fs::read_to_string(&run.path)
        .expect("read the file")
        .contains("sf = 12"));
}

#[tokio::test]
async fn applying_the_same_plan_twice_is_a_no_op() {
    let run = Run::new(BASE);
    let api = run.api();
    let drafts = serde_json::to_value(base_drafts()).unwrap();
    let (_, first) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body(drafts.clone(), None),
    )
    .await;
    assert_eq!(
        first["data"]["changed"], true,
        "the file is not canonical yet"
    );

    // Against a file that already says it canonically, the same drafts change
    // nothing — which is what makes `apply` then `apply` idempotent.
    let canonical = Run::new(first["data"]["new_toml"].as_str().unwrap());
    let api2 = canonical.api();
    let (status, second) = call(api2, Method::POST, "/api/config/slots", &body(drafts, None)).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(
        second["data"]["changed"], false,
        "the second application must be a no-op:\n{}",
        second["data"]["diff"]
    );
    assert_eq!(second["data"]["restart_required"], false);
    assert_eq!(second["data"]["diff"], "");
    assert_eq!(second["data"]["slots"].as_array().unwrap().len(), 2);
}

/// The round trip an editor actually performs: read the plan, send it back
/// without touching it. On a file written the way the committed examples are
/// written, that must be a no-op in every sense — no diff, no `restart_required`,
/// and not one byte moved on disk. A `changed: true` here would tell the operator
/// the plan moved when only the spelling did.
#[tokio::test]
async fn sending_the_plans_own_drafts_back_changes_nothing_at_all() {
    let run = Run::new(STYLED);
    let api = run.api();
    let before = std::fs::read_to_string(&run.path).expect("read the file");

    let (_, got) = call(api.clone(), Method::GET, "/api/config/slots", "").await;
    let drafts: Vec<Value> = got["data"]["slots"]
        .as_array()
        .expect("slots")
        .iter()
        .map(|s| s["draft"].clone())
        .collect();

    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body(Value::Array(drafts), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["changed"], false, "{}", v["data"]["diff"]);
    assert_eq!(v["data"]["diff"], "");
    assert_eq!(
        v["data"]["restart_required"], false,
        "nothing moved, so no run has to change"
    );
    // And no reload, with the default in force: a plan posted back untouched must
    // not cost a radio gap, which is the one way this route could hurt a run that
    // nobody asked it to change.
    assert_eq!(v["data"]["restarting"], false, "{v}");
    assert_eq!(
        api.shared.take_restart(),
        None,
        "a no-op never parks a reload"
    );
    assert!(
        v["data"]["note"].as_str().unwrap().contains("No changes"),
        "the answer must say there is nothing to do: {}",
        v["data"]["note"]
    );
    assert_eq!(
        std::fs::read_to_string(&run.path).expect("re-read the file"),
        before,
        "the file must not move"
    );
}

/// `Slot::ldro()` matches `auto`/`on`/`off` exactly, so a file that wrote
/// `"Auto"` gets an `eprintln` and auto behaviour on every read — and `GET`
/// hands that spelling straight back. The endpoint accepts it (a 400 for a value
/// it just served would be an editor that cannot save its own read) and writes
/// the spelling the driver accepts, as the visible one-line change it is.
#[tokio::test]
async fn a_policy_the_file_spelled_in_title_case_is_normalised_not_refused() {
    let text = STYLED.replace("ldro = \"auto\"", "ldro = \"Auto\"");
    assert!(text.contains("\"Auto\""));
    let run = Run::new(&text);
    let api = run.api();

    let (_, got) = call(api.clone(), Method::GET, "/api/config/slots", "").await;
    let drafts: Vec<Value> = got["data"]["slots"]
        .as_array()
        .expect("slots")
        .iter()
        .map(|s| s["draft"].clone())
        .collect();
    assert_eq!(
        drafts[1]["ldro"], "Auto",
        "GET reports the file, not what it would prefer"
    );

    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body(Value::Array(drafts), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["changed"], true);
    let diff = v["data"]["diff"].as_str().unwrap();
    assert!(diff.contains("-ldro = \"Auto\""), "{diff}");
    assert!(diff.contains("+ldro = \"auto\""), "{diff}");
    assert_eq!(
        diff.lines()
            .filter(|l| l.starts_with('-') || l.starts_with('+'))
            .count(),
        4,
        "the spelling is the only change:\n{diff}"
    );
    assert!(v["data"]["new_toml"]
        .as_str()
        .unwrap()
        .contains("ldro = \"auto\""));
    assert_eq!(
        v["data"]["slots"][1]["effective"]["ldro"], "auto",
        "the view reads the normalised policy"
    );
}

/// `apply` writes the file and does not reload the run, so the two can disagree —
/// and then the file is the only thing worth editing. Reading or rewriting the
/// startup text instead would show the operator a plan that has already been
/// replaced, and a POST would put the old slot region back over the new file.
#[tokio::test]
async fn a_file_the_run_has_not_restarted_into_is_the_one_that_gets_rewritten() {
    let run = Run::new(BASE);
    let api = run.api();
    // Exactly what `apply` leaves behind: a moved file, a run still on the old one.
    let ahead = format!("{BASE}\n[duty]\nbudget_pct = 45\n");
    std::fs::write(&run.path, &ahead).expect("move the file out from under the run");

    let (_, got) = call(api.clone(), Method::GET, "/api/config/slots", "").await;
    assert_eq!(
        got["data"]["matches_running"], false,
        "the answer must say the run is behind the file"
    );
    assert_eq!(
        got["data"]["effective"]["duty"]["budget_pct"], 45,
        "GET reads the file, not the config this process armed from"
    );

    let (_, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body(serde_json::to_value(base_drafts()).unwrap(), None),
    )
    .await;
    assert_eq!(v["data"]["matches_running"], false);
    let new = v["data"]["new_toml"].as_str().unwrap();
    assert!(
        new.contains("budget_pct = 45"),
        "the candidate is built from the file: {new}"
    );
    let diff = v["data"]["diff"].as_str().unwrap();
    assert!(
        !diff.contains("budget_pct"),
        "a key the file already has must not appear as a change:\n{diff}"
    );
}

/// A file that no longer parses is the run that needs this page most. It still
/// gets the plan the radio is armed with, and the note names the file and the
/// error rather than pretending the two agree.
#[tokio::test]
async fn a_file_that_no_longer_parses_answers_the_runs_plan_and_names_the_error() {
    let run = Run::new(BASE);
    let api = run.api();
    std::fs::write(&run.path, "[slot]\nname = 42\n").expect("write a file that cannot parse");

    let (status, v) = call(api.clone(), Method::GET, "/api/config/slots", "").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        v["data"]["slots"].as_array().expect("slots").len(),
        2,
        "the run's plan is still worth showing"
    );
    let note = v["data"]["note"].as_str().expect("a note");
    assert!(note.contains("no longer parses"), "{note}");
    assert!(note.contains(&run.path.display().to_string()), "{note}");
    assert!(
        note.lines().count() == 1 && !note.contains('\n'),
        "a note goes in a banner, so the parser's ASCII art stays out of it: {note}"
    );
    assert!(note.contains("invalid type"), "the reason survives: {note}");
}

/// Every committed example in this repo is written this way: grouped
/// frequencies, a hex sync word. A renderer that decimalised them would report
/// changes nobody made, and the diff would stop being about the plan.
const STYLED: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "slots-api-test"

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
sync_word = 0x1424
ldro = "auto"

[duty]
budget_pct = 30
"#;

#[test]
fn a_tail_table_that_happens_to_spell_a_slot_key_is_left_untouched() {
    // The rewrite is positional: it replaces the region's lines and keeps the
    // head and tail byte for byte. It never searches the file for `key = value`
    // text, because a rewrite that did would let editing one slot's duty budget
    // clobber an unrelated table that spelled the same name. This file is
    // deliberately nonsense as a config (`[duty] sf` is not a key `Config`
    // accepts) — `check` is what refuses it, and only after the rewrite has
    // proved it touches nothing outside the region.
    let text = r#"[radio]
backend = "sim"
[radio.sim]
medium = "scope-test"

[slot]
name = "a"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
duty_pct = 25

[duty]
window_s = 3600
duty_pct = 99
sf = 12
"#;
    let drafts = vec![SlotDraft {
        name: "a".into(),
        protocol: "meshtastic".into(),
        freq_hz: 906875000,
        bw_khz: 250,
        sf: 11,
        cr: 5,
        preamble: None,
        sync_word: None,
        ldro: None,
        dwell_ms: None,
        radio: None,
        duty_pct: Some(7),
        role: None,
        relay: None,
        identities: None,
        identity: None,
    }];

    let new = rewrite_slots(text, &drafts).expect("rewrite");
    assert!(
        new.contains("[duty]\nwindow_s = 3600\nduty_pct = 99\nsf = 12\n"),
        "the tail was rewritten, not kept:\n{new}"
    );
    // And the region did change, so the assertion above is not just a no-op.
    assert!(
        new.contains("duty_pct = 7"),
        "the slot's own duty budget did not move:\n{new}"
    );
    let (changed, diff) = unified_diff(text, &new);
    assert!(changed);
    // Context lines quote the tail; only the two `duty_pct` lines may change.
    let moved: Vec<&str> = diff
        .lines()
        .filter(|l| {
            (l.starts_with("+") || l.starts_with("-"))
                && !l.starts_with("+++")
                && !l.starts_with("---")
        })
        .collect();
    assert_eq!(
        moved,
        vec!["-duty_pct = 25", "+duty_pct = 7"],
        "the diff reaches outside the region:\n{diff}"
    );
}

#[test]
fn a_plan_that_did_not_move_keeps_the_files_own_number_style() {
    let cfg: Config = toml::from_str(STYLED).expect("STYLED parses");
    let drafts: Vec<SlotDraft> = cfg
        .scan_plan()
        .iter()
        .map(|s| SlotDraft::from(*s))
        .collect();
    let new = rewrite_slots(STYLED, &drafts).expect("rewrite");
    assert_eq!(
        new, STYLED,
        "sending a plan back untouched must not move a byte"
    );
    assert!(!unified_diff(STYLED, &new).0);

    // One moved value is still exactly one moved line: the untouched keys stay
    // out of the diff, including the grouped frequency two lines above it.
    let mut edited = drafts.clone();
    edited[1].sync_word = Some(0x3444);
    let new = rewrite_slots(STYLED, &edited).expect("edit");
    let (changed, diff) = unified_diff(STYLED, &new);
    assert!(changed);
    assert!(diff.contains("-sync_word = 0x1424"), "{diff}");
    assert!(diff.contains("+sync_word = 13380"), "{diff}");
    assert!(
        !diff.contains("freq_hz"),
        "an untouched key must not appear in the diff:\n{diff}"
    );
    assert!(new.contains("freq_hz = 906_875_000"), "{new}");
    assert!(new.contains("ldro = \"auto\""), "{new}");
    assert_eq!(parse(&new).scan_plan()[1].sync_word, Some(0x3444));
}

#[tokio::test]
async fn an_invalid_plan_is_400_with_the_file_and_the_derivation_still_shown() {
    let run = Run::new(BASE);
    let api = run.api();
    let drafts = json!([
        slot("longfast", "meshtastic", 906_875_000, 11),
        {
            "name": "meshcore-us", "protocol": "meshcore", "freq_hz": 910_525_000,
            "bw_khz": 62, "sf": 7, "cr": 5, "sync_word": 0x24B4
        }
    ]);
    let (status, v) = call(api, Method::POST, "/api/config/slots", &body(drafts, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["ok"], false);
    assert!(
        v["error"]
            .as_str()
            .expect("error")
            .contains("cannot receive its own protocol's frames"),
        "Config::validate's rule, surfaced verbatim: {v}"
    );
    let proposed = v["new_toml"].as_str().expect("new_toml");
    assert!(proposed.contains("sync_word = 9396"), "{proposed}");
    assert!(
        v["diff"].as_str().unwrap().contains("+sync_word = 9396"),
        "{}",
        v["diff"]
    );
    assert_eq!(v["changed"], true);
    assert_eq!(
        v["slots"][1]["effective"]["derived_sync_word"], "0x24B4",
        "the view still says what the drafted slot would arm"
    );
    assert!(
        v["data"].is_null(),
        "a refused plan is the flat error envelope, not a data envelope: {v}"
    );
}

#[tokio::test]
async fn a_run_with_no_file_says_so_after_checking_the_draft() {
    let mut cfg: Config = toml::from_str(BASE).expect("BASE parses");
    cfg.validate().expect("BASE validates");
    cfg.source = None;
    let shared = Arc::new(Shared::new("web", vec![]));
    let api = Arc::new(Api::new(shared, &cfg));
    assert!(api.running_text.is_none());

    // A draft that cannot be a slot is refused before a file is even asked for.
    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        r#"{"slots":[]}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("at least one slot"));
    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        r#"{"slots":[{"name":"a"}]}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        v["error"].as_str().unwrap().contains("missing field"),
        "a draft missing its frequency must not be a slot: {v}"
    );

    // A sound draft against a run with no file is the 409, with the way out.
    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body(json!([slot("a", "meshtastic", 906_875_000, 11)]), None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(v["error"].as_str().unwrap().contains("no config file"));

    // `base_toml` needs no file on disk: the diff is against the text provided.
    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body(
            json!([slot("a", "meshtastic", 906_875_000, 11)]),
            Some(BASE),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["changed"], true);
    assert_eq!(v["data"]["slots"].as_array().unwrap().len(), 1);

    // GET still describes the running plan, and says it cannot be rewritten.
    let (status, v) = call(api, Method::GET, "/api/config/slots", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["data"]["source"], Value::Null);
    assert_eq!(v["data"]["rewritable"], false);
    assert!(v["data"]["note"]
        .as_str()
        .unwrap()
        .contains("no config file"));
    assert_eq!(v["data"]["slots"].as_array().unwrap().len(), 2);
}

/// Query-string encoding just for what a TOML file actually contains.
fn urlencoded(text: &str) -> String {
    let mut out = String::new();
    for b in text.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A posted `base_toml` is respected — it is the buffer someone is editing — but
/// the diff is still the file's, because `apply` overwrites the file. A stale
/// buffer therefore shows up as the change it would make, not as a no-op.
#[tokio::test]
async fn a_posted_buffer_is_rewritten_and_the_diff_is_still_the_files() {
    let run = Run::new(BASE);
    let api = run.api();
    std::fs::write(&run.path, format!("{BASE}\n[duty]\nbudget_pct = 45\n")).expect("move the file");

    let mut drafts = base_drafts();
    drafts[0].sf = 12;
    let (_, v) = call(
        api,
        Method::POST,
        "/api/config/slots",
        &body(serde_json::to_value(&drafts).unwrap(), Some(BASE)),
    )
    .await;
    let new = v["data"]["new_toml"].as_str().unwrap();
    assert!(new.contains("sf = 12"), "the buffer was rewritten: {new}");
    assert!(
        !new.contains("budget_pct"),
        "the candidate comes from the posted buffer, which has no [duty]: {new}"
    );
    let diff = v["data"]["diff"].as_str().unwrap();
    assert!(
        diff.contains("-sf = 11") && diff.contains("+sf = 12"),
        "the change to the plan is in the diff:\n{diff}"
    );
    assert!(
        diff.contains("-budget_pct = 45"),
        "the diff says what applying this buffer would do to the file — here, erase a \
         key the file gained since the buffer was written:\n{diff}"
    );
}

#[test]
fn slot_identities_are_written_and_a_removed_carrier_is_not_an_error() {
    let mut drafts = base_drafts();
    drafts[0].identities = Some(vec!["nodeinfo".into()]);
    drafts[1].identities = Some(vec!["mc_advertise".into()]);
    let new = rewrite_slots(BASE, &drafts).expect("rewrite");
    assert!(
        new.contains(r#"identities = ["nodeinfo"]"#),
        "the slot takes ownership of the identity:\n{new}"
    );
    assert!(
        new.contains(r#"identities = ["mc_advertise"]"#),
        "the MeshCore slot carries the advert kind:\n{new}"
    );
    let cfg = parse(&new);
    assert_eq!(
        cfg.identity_slot_name("mc_advertise").as_deref(),
        Some("meshcore-us")
    );
    assert_eq!(
        cfg.identity_slot_name("nodeinfo").as_deref(),
        Some("longfast")
    );

    // Remove the MeshCore slot. The advert definition (if present in the file)
    // would become dormant; the slot write itself must not fail.
    drafts.remove(1);
    let new = rewrite_slots(BASE, &drafts).expect("a removed slot still rewrites");
    let cfg = parse(&new);
    assert_eq!(cfg.identity_slot_name("mc_advertise"), None);
    assert_eq!(
        cfg.identity_slot_name("nodeinfo").as_deref(),
        Some("longfast")
    );
}

#[test]
fn a_slot_identity_on_the_wrong_air_is_refused_by_the_draft_check() {
    let mut drafts = base_drafts();
    drafts[0].identities = Some(vec!["mc_advertise".into()]);
    let err = first_draft_error(&drafts).expect("the wrong airframe is a draft error");
    assert!(err.contains("MeshCore"), "{err}");
}

#[test]
fn one_identity_kind_on_two_slots_is_a_draft_error() {
    let mut drafts = base_drafts();
    drafts[0].identities = Some(vec!["nodeinfo".into()]);
    let mut second = drafts[0].clone();
    second.name = "longfast-2".into();
    drafts.push(second);
    let err = first_draft_error(&drafts).expect("the duplicate kind is a draft error");
    assert!(err.contains("nodeinfo"), "{err}");
}

/// A slot carries ONE identity entity (2026-12-14, the operator's decision).
/// The draft check refuses it before a candidate is built, so the refusal names
/// the slot even when the ids are also unknown to `Config::validate`.
#[test]
fn two_identities_on_one_slot_is_a_draft_error() {
    let mut drafts = base_drafts();
    drafts[0].identities = Some(vec!["nodeinfo".into(), "position".into()]);
    let err = first_draft_error(&drafts).expect("two identities is a draft error");
    assert!(err.contains("carries 2 identities"), "{err}");
    assert!(
        err.contains("nodeinfo") && err.contains("position"),
        "{err}"
    );
}

/// The page's Preview is `dry_run`: the same document a write would answer —
/// the diff, the armed view, the warnings — with the file, the `.bak` and the
/// run untouched. This is what makes the sticky bar's "nothing is written
/// until Apply" true: before this flag, Preview POSTed the write route and
/// wrote the file.
#[tokio::test]
async fn a_dry_run_preview_answers_the_diff_and_writes_nothing() {
    let run = Run::new(BASE);
    let api = run.api();
    let before = std::fs::read_to_string(&run.path).expect("read the file");

    let mut drafts = base_drafts();
    drafts[0].sf = 12;
    let mut b: Value = serde_json::from_str(&body(
        serde_json::to_value(&drafts).expect("drafts serialise"),
        None,
    ))
    .expect("the helper's own body");
    b["dry_run"] = json!(true);

    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &b.to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["data"]["changed"], true, "the plan differs from the file");
    assert_eq!(
        v["data"]["restarting"], false,
        "no write, so nothing reloads"
    );
    assert_eq!(v["data"]["restart_required"], false);
    assert!(
        v["data"]["note"]
            .as_str()
            .unwrap()
            .contains("nothing was saved or applied"),
        "{v:?}"
    );
    let diff = v["data"]["diff"].as_str().unwrap();
    assert!(
        diff.contains("-sf = 11") && diff.contains("+sf = 12"),
        "{diff}"
    );
    assert_eq!(
        std::fs::read_to_string(&run.path).expect("re-read the file"),
        before,
        "the preview wrote nothing"
    );
    let bak = format!("{}.bak", run.path.display());
    assert!(
        !std::path::Path::new(&bak).exists(),
        "the preview left no backup behind"
    );

    // The same plan without the flag is the write, and writes.
    let (status, v) = call(
        api,
        Method::POST,
        "/api/config/slots",
        &body(serde_json::to_value(&drafts).unwrap(), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["data"]["changed"], true);
    let written = std::fs::read_to_string(&run.path).expect("re-read the file");
    assert!(written.contains("sf = 12"), "the write landed: {written}");
}

/// The per-slot MeshCore switch round-trips: an explicit `relay` is written as
/// its own key, `None` omits it (the slot then inherits `[mc_relay] enabled`,
/// which is how "back to the default" is written), and the view answers the
/// resolved value together with where it came from.
#[test]
fn a_slots_relay_key_round_trips_and_the_view_resolves_it() {
    // BASE holds no `[mc_relay]`, and a slot that opts in needs a path hash:
    // the table goes on after the plan, outside the region the rewrite replaces.
    let base = format!("{BASE}\n[mc_relay]\nenabled = false\npath_hash = \"0x7D1B09\"\n");
    let mut drafts = base_drafts();
    drafts[1].relay = Some(true); // meshcore-us opts in
    let new = rewrite_slots(&base, &drafts).expect("rewrite");
    assert!(
        new.contains("relay = true"),
        "the opt-in was written:\n{new}"
    );
    assert!(
        new.contains("path_hash"),
        "the table outside the region survives:\n{new}"
    );

    drafts[1].relay = Some(false);
    let off = rewrite_slots(&base, &drafts).expect("rewrite");
    assert!(
        off.contains("relay = false"),
        "the opt-out was written:\n{off}"
    );

    // `None` is inheritance, not a written `false`: the key leaves again.
    drafts[1].relay = None;
    let back = rewrite_slots(&base, &drafts).expect("rewrite");
    assert!(
        !back.contains("relay ="),
        "an inherited slot writes no key:\n{back}"
    );

    // The view resolves the override and names where it came from; a
    // Meshtastic slot answers none.
    let cfg = parse(&new);
    let slots: Vec<&Slot> = cfg.scan_plan();
    let views = slot_view(&slots, Some(&cfg));
    assert_eq!(views[0]["relay"], serde_json::Value::Null);
    assert_eq!(views[1]["relay"], serde_json::Value::Bool(true));
    assert_eq!(
        views[1]["relay_source"],
        serde_json::Value::String("slot".into())
    );
}

/// A slot that arms MeshCore relaying over an explicit `enabled = false` on a
/// file with no `path_hash` gets the one derivable stamp in the same write —
/// the slots half of the repair `POST /api/config/mc_relay` has always
/// performed. It exists because the dashboard has no `path_hash` editor:
/// without it, the one click that turns relaying on answered a wall of
/// validation prose with no way to act on it.
///
/// The shape this pins is an **explicit** one: with the relay on by default
/// (the keys absent) a missing `path_hash` already reads as `"auto"` and
/// resolves from the armed identity with no write at all — the repair is for
/// the states the default treatment does not reach, where an explicit table
/// and a missing stamp would otherwise be a refusal. The deployed shape's
/// identity is an `[[identities]]` row, which counts exactly like the legacy
/// table.
#[tokio::test]
async fn arming_meshcore_relaying_writes_the_auto_path_hash_repair() {
    let base = format!(
        "{BASE}\n[mc_relay]\nenabled = false\n[[identities]]\nid = \"mc-main\"\nkind = \
         \"mc_advertise\"\nenabled = true\nname = \"repair bench\"\n"
    );
    let run = Run::new(&base);
    let api = run.api();
    let before = std::fs::read_to_string(&run.path).expect("read the file");

    let mut drafts = base_drafts();
    drafts[1].relay = Some(true); // meshcore-us opts in
    let body_text = body(serde_json::to_value(&drafts).unwrap(), None);

    // Preview: the repair is in the candidate and the warnings, and the file is
    // untouched — Preview answers what Apply would.
    let mut preview: Value = serde_json::from_str(&body_text).expect("the body");
    preview["dry_run"] = json!(true);
    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &preview.to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let warnings = v["data"]["warnings"].as_array().expect("warnings");
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("path_hash")),
        "the preview names the repair: {warnings:?}"
    );
    assert!(
        v["data"]["new_toml"]
            .as_str()
            .unwrap()
            .contains("path_hash = \"auto\""),
        "the preview's candidate carries the stamp: {:?}",
        v["data"]["new_toml"]
    );
    assert_eq!(
        std::fs::read_to_string(&run.path).expect("re-read the file"),
        before,
        "the preview wrote nothing"
    );

    // The write: the repair landed in the file beside the opt-in.
    let (status, v) = call(api, Method::POST, "/api/config/slots", &body_text).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let written = std::fs::read_to_string(&run.path).expect("re-read the file");
    assert!(
        written.contains("path_hash = \"auto\""),
        "the repair landed: {written}"
    );
    assert!(
        written.contains("relay = true"),
        "and so did the opt-in: {written}"
    );
}

/// The repair is for the **absent** key only: a typed value keeps its bytes even
/// when malformed (overwriting an operator's bytes is worse than the refusal),
/// and a file with no armed MeshCore identity keeps the validation refusal —
/// which names both fixes. Both refusals leave the file untouched.
#[tokio::test]
async fn the_relay_stamp_repair_never_overwrites_and_never_invents() {
    // Typed but malformed: the validator's refusal, and the value is untouched.
    let base = format!(
        "{BASE}\n[mc_relay]\nenabled = false\npath_hash = \"not-hex\"\n[[identities]]\nid = \
         \"mc-main\"\nkind = \"mc_advertise\"\nenabled = true\nname = \"repair bench\"\n"
    );
    let run = Run::new(&base);
    let api = run.api();
    let before = std::fs::read_to_string(&run.path).expect("read the file");
    let mut drafts = base_drafts();
    drafts[1].relay = Some(true);
    let (status, v) = call(
        api.clone(),
        Method::POST,
        "/api/config/slots",
        &body(serde_json::to_value(&drafts).unwrap(), None),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    assert!(
        v["new_toml"].as_str().unwrap().contains("not-hex"),
        "a typed value is never overwritten: {:?}",
        v["new_toml"]
    );
    assert_eq!(
        std::fs::read_to_string(&run.path).expect("re-read the file"),
        before,
        "a refusal writes nothing"
    );

    // No armed identity: nothing to derive, so the refusal stands.
    let run2 = Run::new(&format!("{BASE}\n[mc_relay]\nenabled = false\n"));
    let api2 = run2.api();
    let before2 = std::fs::read_to_string(&run2.path).expect("read the file");
    let mut drafts2 = base_drafts();
    drafts2[1].relay = Some(true);
    let (status, v) = call(
        api2,
        Method::POST,
        "/api/config/slots",
        &body(serde_json::to_value(&drafts2).unwrap(), None),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let err = v["error"].as_str().expect("the refusal");
    assert!(
        err.contains("storm") || err.contains("path_hash"),
        "the refusal names the stamp: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&run2.path).expect("re-read the file"),
        before2,
        "a refusal writes nothing"
    );
}

/// The zero-egress fact, in the answer. A plan that arms MeshCore relaying
/// with `same_slot = false` over a one-MeshCore-slot plan has nowhere for the
/// forward to leave — armed but mute — and the slot write that armed it never
/// touches the table's key, so the warning belongs on this route (the operator
/// round of 2026-12-20 toggled the slot switch on exactly this shape and got a
/// clean write with no mention of the blocker). The same plan with the default
/// `same_slot` says nothing.
#[tokio::test]
async fn arming_relay_over_a_one_slot_plan_warns_when_same_slot_leaves_no_egress() {
    let base = format!(
        "{BASE}\n[mc_relay]\nenabled = false\nsame_slot = false\n[[identities]]\nid = \
         \"mc-main\"\nkind = \"mc_advertise\"\nenabled = true\nname = \"egress bench\"\n"
    );
    let run = Run::new(&base);
    let api = run.api();
    let mut drafts = base_drafts();
    drafts[1].relay = Some(true); // meshcore-us opts in
    let (status, v) = call(
        api,
        Method::POST,
        "/api/config/slots",
        &body(serde_json::to_value(&drafts).unwrap(), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let warnings = v["data"]["warnings"].as_array().expect("warnings");
    assert!(
        warnings.iter().any(|w| {
            let s = w.as_str().unwrap();
            s.contains("same_slot = false leaves no egress") && s.contains("meshcore-us")
        }),
        "the write names the zero-egress plan and the slot: {warnings:?}"
    );

    // The contrast: the same file with the default `same_slot` arms the same
    // relay and stays quiet — the egress is the ingress slot itself.
    let base2 = format!(
        "{BASE}\n[mc_relay]\nenabled = false\n[[identities]]\nid = \"mc-main\"\nkind = \
         \"mc_advertise\"\nenabled = true\nname = \"egress bench\"\n"
    );
    let run2 = Run::new(&base2);
    let mut drafts2 = base_drafts();
    drafts2[1].relay = Some(true);
    let (status2, v2) = call(
        run2.api(),
        Method::POST,
        "/api/config/slots",
        &body(serde_json::to_value(&drafts2).unwrap(), None),
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "{v2}");
    let warnings2 = v2["data"]["warnings"].as_array().expect("warnings");
    assert!(
        !warnings2
            .iter()
            .any(|w| w.as_str().unwrap().contains("no egress")),
        "the single-radio shape (same_slot on) says nothing: {warnings2:?}"
    );
}
