//! `POST /api/config/relay` — the receive mechanism, edited from the page.
//!
//! `[relay] scan` decides *how* a multi-slot plan listens: `"cad"` (the
//! default, yayrf's shape) probes each slot with a short CAD and arms RX only
//! on a detection, so a frame that starts anywhere in the cycle is caught;
//! `"dwell"` time-slices continuous RX instead, the older mechanism whose
//! coverage is `dwell − airtime` over the whole cycle (`crate::coverage`). It
//! is one key with an outsized effect — a dwell plan is structurally blind for
//! most of each cycle — and until this route existed the only way to change it
//! from the dashboard was the raw TOML editor, which means a whole-file paste
//! for one word.
//!
//! ## What it writes, and what it does not
//!
//! One key: `scan`. It does **not** touch `role`, `lbt`, `rx_timeout_s`,
//! `wake_slot` or the slot plan; a slot's `dwell_ms` is a `/slots` edit and
//! `wake_slot` is a file edit (its shape rules live in `Config::validate`).
//! An absent `[relay]` table is created, because the default the file inherits
//! is now `"cad"` and a file that never named the key must still be able to
//! name it.
//!
//! The CAD planner's answer comes back as a `warnings` line when the cycle does
//! not fit the shortest preamble: that is a property of the plan this write
//! produces, exactly like the blind-slot warning `POST /api/config/validate`
//! carries, and it is a warning and not a refusal because a plan that does not
//! fit is still a legal plan — the operator may be probing one air they know
//! is quiet.
//!
//! ## The write rules are the other routes' rules
//!
//! The base is the file **on disk**, not `api.running_text`; a file that no
//! longer parses is refused before any value rule; the candidate goes through
//! the same `Config::validate` a restart would run; a refusal is a 400 that
//! still carries `new_toml` and `diff`; a no-op write moves no byte and keeps
//! no backup. Nothing here touches the radio: a write that moved the file
//! parks the cooperative reload on the loop's own request slot (the answer's
//! `restarting`), and `restart_required` is what a staged write (`restart:
//! false`) or a `[[radios]]` fabric run — the two cases that park nothing —
//! still has to do itself.
//!
//! No secret is in the body or in the answer, which is why this route is not
//! gated by `[web] key_edits`. `new_toml` and `diff` still go through the
//! channel scrubber, because the document beside the edited table can hold a
//! PSK and diff context would print it.

use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use toml_edit::{DocumentMut, Item, Table, Value as Tv};

use crate::web::{advert_api, channels_api, config_api, slots_api, Api};

/// The two receive mechanisms, in the order the page offers them. The strings
/// are the file's own values: a page that invented a spelling would write a key
/// `Config::validate` refuses at the next restart.
pub(crate) const SCAN_CHOICES: &[(&str, &str)] = &[
    (
        "cad",
        "probe each slot, arm RX on a detection — hears most of what airs",
    ),
    (
        "dwell",
        "time-sliced RX — simple, blind for most of each cycle",
    ),
];

/// The body is the mechanism and the reload flag, and nothing else. An unknown
/// key is refused rather than ignored: a page that sends `role` here must learn
/// it is a file edit, not have the value vanish.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    scan: String,
    /// Absent means: reload the run with what was just written. `false` writes
    /// the file and leaves the run alone, for a caller staging several writes.
    #[serde(default = "config_api::reload_wanted")]
    restart: bool,
}

pub async fn post_relay(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    let req: Body = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "body must be JSON with the single key \"scan\" (\"cad\" or \
                     \"dwell\"): {e}"
                ),
            )
        }
    };
    if !SCAN_CHOICES.iter().any(|(name, _)| *name == req.scan) {
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "[relay] scan {:?} is not a receive mechanism — want \"cad\" or \"dwell\"",
                req.scan
            ),
        );
    }

    let Some(path) = api.running.source.clone() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write: [relay] belongs in one — start \
                 the daemon from a file, or use POST /api/config/apply",
        );
    };
    // The file on disk, not the text this run armed from: `apply` writes the file
    // and never reloads the loop, so the disk is what a second pending write edits.
    let Some(base) = slots_api::disk_text(&api) else {
        return error(
            StatusCode::CONFLICT,
            "this run has no readable config file to write: [relay] belongs in a file",
        );
    };
    if let Err(e) = base.parse::<DocumentMut>() {
        return error(
            StatusCode::CONFLICT,
            format!(
                "the file no longer parses ({e}): fix it by hand, or replace it with \
                     POST /api/config/apply"
            ),
        );
    }

    let (new, mut warnings) = match rewrite(&base, &req.scan) {
        Ok(v) => v,
        Err(msg) => return error(StatusCode::CONFLICT, msg),
    };
    let secrets = channels_api::secrets_in(&base, &new);
    let (changed, diff) = slots_api::unified_diff(&base, &new);

    // `check` runs the same validation a restart would, and carries the one
    // warning that belongs to this write: a CAD plan whose cycle does not fit
    // the shortest preamble. A refusal still answers with the candidate and the
    // diff, because that is the text the operator has to fix.
    let (_cfg, mut warnings_from_check) = match config_api::check(&new) {
        Ok(ok) => ok,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": channels_api::scrub(&e, &secrets),
                    "changed": changed,
                    "new_toml": channels_api::scrub(&new, &secrets),
                    "diff": channels_api::scrub(&diff, &secrets),
                })),
            )
                .into_response();
        }
    };
    warnings.append(&mut warnings_from_check);

    if !changed {
        return finish(
            &api,
            &req,
            None,
            false,
            false,
            "",
            &new,
            warnings,
            format!("the file already says scan = \"{}\"", req.scan),
        );
    }

    let previous = (!base.is_empty()).then_some(base.as_str());
    let report = match config_api::write_toml(Path::new(&path), &new, previous) {
        Ok(report) => report,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if let Some(w) = report.warning {
        warnings.push(w);
    }
    // The file moved, so the run follows it — one park, on the write path only.
    let restarting = config_api::park_reload(&api, true, changed, req.restart);
    let note = if req.scan == "cad" {
        "restart to start CAD probing"
    } else {
        "restart to start time-sliced RX"
    };
    finish(
        &api,
        &req,
        Some((&report.written, &report.backup)),
        true,
        restarting,
        &diff,
        &new,
        warnings,
        note.to_string(),
    )
}

/// Rewrite `[relay] scan`, creating the table when the file has none. Every
/// other key in `[relay]` keeps the bytes the file used for it.
fn rewrite(base: &str, scan: &str) -> Result<(String, Vec<String>), String> {
    let mut doc: DocumentMut = base
        .parse()
        .map_err(|e| format!("the config on disk no longer parses: {e}"))?;
    if doc.as_table().get("relay").is_none() {
        let mut t = Table::new();
        t.set_implicit(false);
        doc["relay"] = Item::Table(t);
    }
    let table = doc["relay"].as_table_mut().ok_or_else(|| {
        "[relay] in the config on disk is not a table, so it cannot be edited here".to_string()
    })?;
    advert_api::put(table, "scan", &Tv::from(scan));
    Ok((doc.to_string(), Vec::new()))
}

/// The one answer builder, so the written and no-op paths cannot disagree about
/// what their flags mean. `restarting` comes from the handler and nowhere else.
#[allow(clippy::too_many_arguments)]
fn finish(
    api: &Api,
    req: &Body,
    written: Option<(&str, &str)>,
    changed: bool,
    restarting: bool,
    diff: &str,
    new: &str,
    warnings: Vec<String>,
    note: String,
) -> Response {
    let secrets = channels_api::secrets_in(new, new);
    let (cfg, mut warnings_from_check) = match config_api::check(new) {
        Ok(ok) => ok,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let mut warnings = warnings;
    warnings.append(&mut warnings_from_check);
    warnings.sort();
    warnings.dedup();
    let (written, backup) = match written {
        Some((w, b)) => (json!(w), json!(b)),
        None => (Value::Null, Value::Null),
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "scan": req.scan,
                "written": written,
                "backup": backup,
                "changed": changed,
                "restart_required": advert_api::restart_required(api, new, changed),
                "restarting": restarting,
                "matches_running": advert_api::matches_running(api, new).unwrap_or(false),
                "cad": config_api::cad_view(&cfg),
                "warnings": warnings,
                "note": config_api::restart_note(restarting, note),
                "new_toml": channels_api::scrub(new, &secrets),
                "diff": channels_api::scrub(diff, &secrets),
            }
        })),
    )
        .into_response()
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"ok": false, "error": msg.into()}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Shared;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    /// A two-slot plan with no `[relay]` table at all: the file inherits the
    /// `"cad"` default, and this route is what makes the inherited state
    /// nameable without a hand edit.
    const BASE: &str = r#"
[radio]
backend = "ch341"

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

[state]
path = "__DIR__/state.json"
"#;

    struct Run {
        path: PathBuf,
        dir: PathBuf,
    }

    impl Run {
        fn new(text: &str) -> Self {
            let root = std::env::temp_dir();
            let dir = root.join(format!(
                "rr-relayapi-{}-{}",
                std::process::id(),
                RUNS.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).expect("create dir");
            let path = dir.join("cfg.toml");
            std::fs::write(&path, text.replace("__DIR__", &dir.display().to_string()))
                .expect("write fixture");
            Self { path, dir }
        }

        fn api(&self) -> Arc<Api> {
            let cfg = crate::config::load(&self.path).expect("fixture loads");
            let shared = Arc::new(Shared::new("web", vec![]));
            shared.set_monitor(false);
            Arc::new(Api::new(shared, &cfg))
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.path).expect("read back")
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn post(api: &Arc<Api>, body: &str) -> (StatusCode, Value) {
        let res = post_relay(
            State(api.clone()),
            axum::body::Bytes::from(body.to_string()),
        )
        .await;
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .expect("body");
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn switching_to_dwell_writes_one_key_and_keeps_the_rest() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"scan":"dwell","restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["scan"], "dwell");
        assert_eq!(v["data"]["restart_required"], true);
        let text = run.text();
        assert!(text.contains("[relay]\nscan = \"dwell\""), "{text}");
        // The slot region is untouched, and so is everything else.
        assert!(text.contains("freq_hz = 906_875_000"), "{text}");
        assert!(text.contains("sf = 7"), "{text}");
    }

    /// The default moved to `"cad"`, so a file that never named the key now
    /// inherits it — and this route is what makes that state nameable: writing
    /// the value the file already runs is a no-op, writing the other one is a
    /// real change.
    #[tokio::test]
    async fn the_inherited_default_is_nameable_and_switching_back_is_a_write() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"scan":"cad","restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        // The file had no `[relay]` table, so writing the default is a change:
        // the key is now explicit, and the run is told to reload onto it.
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert!(run.text().contains("[relay]\nscan = \"cad\""));
        let (status, v) = post(&api, r#"{"scan":"cad","restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false, "{v}");
    }

    #[tokio::test]
    async fn an_unknown_mechanism_is_refused_and_writes_nothing() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"scan":"telepathy","restart":false}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains("cad"), "{v}");
        assert!(!run.text().contains("[relay]"), "the file was touched");
    }

    /// A CAD plan whose cycle does not fit the shortest preamble is legal but
    /// wrong, and the answer says so — the same warning `check` carries for the
    /// raw editor, on the route an operator actually uses. The fixture's shape
    /// is the one that forces it: an SF12/62.5 slot whose single-symbol visit
    /// (≈149 ms) already outgrows the SF11/250 slot's 131 ms preamble budget,
    /// so no halving the planner can do brings the cycle under it.
    #[tokio::test]
    async fn a_cad_plan_that_cannot_fit_warns_without_refusing() {
        let text = BASE.replace(
            "freq_hz = 910_525_000\nbw_khz = 62\nsf = 7",
            "freq_hz = 915_125_000\nbw_khz = 62\nsf = 12",
        );
        let run = Run::new(&text);
        let api = run.api();
        let (status, v) = post(&api, r#"{"scan":"cad","restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["scan"], "cad");
        assert!(
            v["data"]["warnings"].as_array().unwrap().iter().any(|w| w
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .contains("preamble")),
            "the fit warning is missing: {v}"
        );
    }

    #[tokio::test]
    async fn a_run_without_a_file_is_refused() {
        // `source` is `#[serde(skip)]`, so a Config parsed from text is exactly
        // the file-less run: the route must refuse rather than write nowhere.
        let cfg: crate::config::Config = toml::from_str(BASE).expect("fixture parses");
        assert!(cfg.source.is_none());
        let shared = Arc::new(Shared::new("web", vec![]));
        let api = Arc::new(Api::new(shared, &cfg));
        let (status, v) = post(&api, r#"{"scan":"cad"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
    }
}
