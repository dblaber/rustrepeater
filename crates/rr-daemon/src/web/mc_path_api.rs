//! `POST /api/config/mc_path_size` — the flood-path hash size this node
//! declares when it originates a MeshCore flood.
//!
//! `[mc_relay] path_hash_size` is the originator's choice, the companion's
//! `hash_mode` + 1: a fresh flood writes the size in its `path_len` byte
//! with zero entries, and every relay behind it preserves the declaration
//! and stamps that many bytes (`Mesh::routeRecvPacket` reads
//! `getPathHashSize()` off the frame). It governs only what **this node
//! originates** — adverts and `/tx` group texts. Relaying a heard flood
//! always keeps the size its originator declared, so changing this key
//! never rewrites other nodes' traffic. The default is 3 bytes: the least
//! ambiguous size firmware accepts, at two extra bytes of air per hop.
//!
//! ## What it writes, and what it does not
//!
//! One key: `path_hash_size`. It does **not** touch `enabled`, `path_hash`,
//! `same_slot` or any other `[mc_relay]` key. An absent `[mc_relay]` table
//! is created, because a file that never named the key inherits the
//! default 3 and must still be able to name a different one.
//!
//! ## The write rules are the other routes' rules
//!
//! The base is the file **on disk**, not `api.running_text`; a file that no
//! longer parses is refused before any value rule; the candidate goes
//! through the same `Config::validate` a restart would run; a refusal is a
//! 400 that still carries `new_toml` and `diff`; a no-op write moves no
//! byte and keeps no backup. Nothing here touches the radio: a write that
//! moved the file parks the cooperative reload on the loop's own request
//! slot (the answer's `restarting`), and `restart_required` is what a
//! staged write (`restart: false`) or a `[[radios]]` fabric run — the two
//! cases that park nothing — still has to do itself.
//!
//! No secret is in the body or in the answer, which is why this route is
//! not gated by `[web] key_edits`. `new_toml` and `diff` still go through
//! the channel scrubber, because the document beside the edited table can
//! hold a PSK and diff context would print it.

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

/// The sizes firmware's `sendFlood` accepts, in the order the page offers
/// them. The numbers are the file's own values; the notes say what the
/// size buys, because a picker with hard-coded notes drifts from the
/// daemon's own rule (the page lists what the daemon takes).
pub(crate) const PATH_HASH_SIZE_CHOICES: &[(u8, &str)] = &[
    (
        1,
        "1 byte per hop — shipped firmware's default; 1-in-256 first-byte collisions",
    ),
    (2, "2 bytes per hop — less ambiguous, mid-size paths"),
    (
        3,
        "3 bytes per hop — least ambiguous; up to 21 hops under the 64-byte path ceiling",
    ),
];

/// The body is the size and the reload flag, and nothing else. An unknown
/// key is refused rather than ignored: a page that sends `enabled` here
/// must learn it is a different route, not have the value vanish.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    path_hash_size: u8,
    /// Absent means: reload the run with what was just written. `false`
    /// writes the file and leaves the run alone, for a caller staging
    /// several writes.
    #[serde(default = "config_api::reload_wanted")]
    restart: bool,
}

pub async fn post_mc_path_size(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    let req: Body = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "body must be JSON with the single key \"path_hash_size\" (1, 2 or 3): {e}"
                ),
            )
        }
    };
    if !(1..=3).contains(&req.path_hash_size) {
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "[mc_relay] path_hash_size {} is not 1, 2 or 3 — the bytes per \
                 flood-path entry this node declares when it originates a flood",
                req.path_hash_size
            ),
        );
    }

    let Some(path) = api.running.source.clone() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write: [mc_relay] belongs in one — start \
                  the daemon from a file, or use POST /api/config/apply",
        );
    };
    // The file on disk, not the text this run armed from: `apply` writes the
    // file and never reloads the loop, so the disk is what a second pending
    // write edits.
    let Some(base) = slots_api::disk_text(&api) else {
        return error(
            StatusCode::CONFLICT,
            "this run has no readable config file to write: [mc_relay] belongs in a file",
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

    let (new, mut warnings) = match rewrite(&base, req.path_hash_size) {
        Ok(v) => v,
        Err(msg) => return error(StatusCode::CONFLICT, msg),
    };
    let secrets = channels_api::secrets_in(&base, &new);
    let (changed, diff) = slots_api::unified_diff(&base, &new);

    // `check` runs the same validation a restart would. A refusal still
    // answers with the candidate and the diff, because that is the text
    // the operator has to fix.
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
            format!(
                "the file already says path_hash_size = {}",
                req.path_hash_size
            ),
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
    finish(
        &api,
        &req,
        Some((&report.written, &report.backup)),
        true,
        restarting,
        &diff,
        &new,
        warnings,
        format!(
            "restart to originate floods with {}-byte path hashes",
            req.path_hash_size
        ),
    )
}

/// Rewrite `[mc_relay] path_hash_size`, creating the table when the file
/// has none. Every other key keeps the bytes the file used for it.
fn rewrite(base: &str, path_hash_size: u8) -> Result<(String, Vec<String>), String> {
    let mut doc: DocumentMut = base
        .parse()
        .map_err(|e| format!("the config on disk no longer parses: {e}"))?;
    if doc.as_table().get("mc_relay").is_none() {
        let mut t = Table::new();
        t.set_implicit(false);
        doc["mc_relay"] = Item::Table(t);
    }
    let table = doc["mc_relay"].as_table_mut().ok_or_else(|| {
        "[mc_relay] in the config on disk is not a table, so it cannot be edited here".to_string()
    })?;
    advert_api::put(
        table,
        "path_hash_size",
        &Tv::from(i64::from(path_hash_size)),
    );
    Ok((doc.to_string(), Vec::new()))
}

/// The one answer builder, so the written and no-op paths cannot disagree
/// about what their flags mean. `restarting` comes from the handler and
/// nowhere else.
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
                "path_hash_size": req.path_hash_size,
                "written": written,
                "backup": backup,
                "changed": changed,
                "restart_required": advert_api::restart_required(api, new, changed),
                "restarting": restarting,
                "matches_running": advert_api::matches_running(api, new).unwrap_or(false),
                "mc_relay": config_api::mc_relay_view(&cfg),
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

    /// A two-slot plan with no `[mc_relay]` table at all: the file inherits
    /// the 3-byte default, and this route is what makes that inherited state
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
                "rr-mcpathapi-{}-{}",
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
        let res = post_mc_path_size(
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
    async fn setting_one_writes_one_key_and_keeps_the_rest() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"path_hash_size":1,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["path_hash_size"], 1);
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(v["data"]["mc_relay"]["path_hash_size"], 1, "{v}");
        let text = run.text();
        assert!(text.contains("[mc_relay]\npath_hash_size = 1"), "{text}");
        // The slot region is untouched, and so is everything else.
        assert!(text.contains("freq_hz = 906_875_000"), "{text}");
        assert!(text.contains("sf = 7"), "{text}");
    }

    #[tokio::test]
    async fn the_inherited_default_is_nameable_and_a_repeat_is_a_no_op() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"path_hash_size":3,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        // The file had no `[mc_relay]` table, so writing the default is a
        // change: the key is now explicit, and the run is told to reload.
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert!(run.text().contains("[mc_relay]\npath_hash_size = 3"));
        let (status, v) = post(&api, r#"{"path_hash_size":3,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false, "{v}");
    }

    #[tokio::test]
    async fn a_size_firmware_refuses_is_rejected_and_writes_nothing() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"path_hash_size":4,"restart":false}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("path_hash_size"),
            "{v}"
        );
        assert!(!run.text().contains("[mc_relay]"), "the file was touched");
    }

    #[tokio::test]
    async fn a_changed_write_reloads_the_run_without_being_asked() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"path_hash_size":2}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["restarting"], true, "{v}");
        assert_eq!(v["data"]["note"], "restarting", "{v}");
        assert_eq!(
            crate::web::config_api::take_parked_restart(&api.shared).await,
            Some(crate::restart::Target::Same),
            "the cooperative reload is parked, not merely offered"
        );
        assert!(run.text().contains("[mc_relay]\npath_hash_size = 2"));
    }

    #[tokio::test]
    async fn a_run_without_a_file_is_refused() {
        // `source` is `#[serde(skip)]`, so a Config parsed from text is exactly
        // the file-less run: the route must refuse rather than write nowhere.
        let cfg: crate::config::Config = toml::from_str(BASE).expect("fixture parses");
        assert!(cfg.source.is_none());
        let shared = Arc::new(Shared::new("web", vec![]));
        let api = Arc::new(Api::new(shared, &cfg));
        let (status, v) = post(&api, r#"{"path_hash_size":3}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
    }
}
