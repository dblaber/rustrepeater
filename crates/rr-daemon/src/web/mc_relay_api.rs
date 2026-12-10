//! `POST /api/config/mc_relay` — the MeshCore relay switch, edited from the page.
//!
//! `[mc_relay] enabled` is the one key that decides whether a heard MeshCore frame
//! may leave this radio at all. It is also the key an operator cannot see from the
//! dashboard when it is wrong: `enabled = false` returns before the scan loop logs
//! anything, so RX looks perfect (a frame decoded, a snoop row, a signal level) and
//! TX stays at zero with no refusal line to explain it. That silence is why this
//! route exists — a one-bit edit through the file, a restart, and one page's toggle
//! instead of an operator editing TOML over ssh.
//!
//! ## What it writes, and what it does not
//!
//! One key: `enabled`. It does **not** touch `same_slot`, `contention`, `max_hops`
//! or `transport_codes`; an operator who wants those changes the file. Two
//! consequences are stated instead of hidden:
//!
//! * On a plan with one MeshCore slot, `enabled = true` with `same_slot = false`
//!   arms relay but gives it no egress slot. The answer carries a `warnings` line
//!   saying exactly that, because `same_slot` is a direction decision the route
//!   must not make for the operator.
//! * A relay copy must carry this node's path hash. When the file has no
//!   `path_hash` yet and arms `[mc_advertise]`, turning relay on would be refused
//!   by `Config::validate` for a stamp the operator did not type — so this route
//!   writes `path_hash = "auto"` beside `enabled = true` and says so in
//!   `warnings`. The identity that resolves it is the file's own `[mc_advertise]`
//!   key; with that table off the validator's own refusal is the answer, and the
//!   file is left alone.
//!
//! ## The write rules are the other routes' rules
//!
//! The base is the file **on disk**, not `api.running_text`: `apply` writes the
//! file and never reloads the loop, so after an un-applied write the disk is the
//! text about to change. A file that no longer parses is refused before any value
//! rule. The candidate goes through the same `Config::validate` a restart would
//! run, a refusal is a 400 that still carries `new_toml` and `diff` (that is the
//! text to fix), and a no-op write moves no byte and keeps no backup. Nothing here
//! touches the running scan loop: the answer is `restart_required`, exactly like
//! the identity and slot writers — the loop arms this on the next start.
//!
//! No secret is in the body or in the answer, which is why this route is not gated
//! by `[web] key_edits`: that gate exists to keep a channel/broker credential from
//! crossing a cleartext link, and this route carries none. `new_toml` and `diff`
//! still go through the channel scrubber, because the document beside the edited
//! table can hold a PSK and diff context would print it.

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

/// The body is one boolean and nothing else. An unknown key is refused rather
/// than ignored: a page that sends `same_slot` here must learn it is a file edit,
/// not have the value vanish.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    enabled: bool,
}

pub async fn post_mc_relay(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    let req: Body = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("body must be JSON with the single key \"enabled\" (true or false): {e}"),
            )
        }
    };

    let Some(path) = api.running.source.clone() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write: [mc_relay] belongs in a file, so start the \
             daemon from one or edit it yourself and use POST /api/config/apply",
        );
    };
    // The file on disk, not the text this run armed from: `apply` writes the file
    // and never reloads the loop, so the disk is what a second pending write edits.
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
                "the config on disk no longer parses, so there is nothing to edit: {e}. Nothing \
                 was written; fix the file or use POST /api/config/apply to replace it"
            ),
        );
    }

    // `Some` is the parsed table; `None` means the file has no `[mc_relay]` block
    // at all, which is already the off answer.
    let has_table = base
        .parse::<DocumentMut>()
        .is_ok_and(|d| d.as_table().contains_key("mc_relay"));
    if !req.enabled && !has_table {
        return finish(
            &api,
            &req,
            None,
            false,
            "",
            base.as_str(),
            Vec::new(),
            "the file has no [mc_relay] table, so relay was already off: nothing moved".to_string(),
        );
    }

    let (new, mut warnings) = match rewrite(&base, req.enabled) {
        Ok(v) => v,
        Err(msg) => return error(StatusCode::CONFLICT, msg),
    };
    let secrets = channels_api::secrets_in(&base, &new);
    let (changed, diff) = slots_api::unified_diff(&base, &new);

    let (cfg, mut warnings_from_check) = match config_api::check(&new) {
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

    // A one-radio plan with same_slot = false has no egress slot for a MeshCore
    // forward. The route does not change a direction decision; it says the fact.
    let mc_slots = cfg
        .scan_plan()
        .iter()
        .filter(|s| s.protocol == "meshcore")
        .count();
    if cfg.mc_relay.enabled && !cfg.mc_relay.same_slot && mc_slots <= 1 {
        warnings.push(
            "relay is on, but a one-slot MeshCore plan with [mc_relay] same_slot = false has no \
             egress slot: set same_slot = true to carry the copy back out of the slot it arrived \
             on (this route does not change that direction for you)"
                .to_string(),
        );
    }

    if !changed {
        return finish(
            &api,
            &req,
            None,
            false,
            "",
            &new,
            warnings,
            format!(
                "the file already says enabled = {}: nothing moved, and the run keeps what it \
                 armed with",
                req.enabled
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
    let note = if cfg.mc_relay.enabled {
        "wrote the file; MeshCore relay is armed on the next start, and this run keeps its \
         current decision until then"
    } else {
        "wrote the file; MeshCore relay is off on the next start, and this run keeps its current \
         decision until then"
    };
    finish(
        &api,
        &req,
        Some((&report.written, &report.backup)),
        true,
        &diff,
        &new,
        warnings,
        note.to_string(),
    )
}

/// Rewrite `[mc_relay] enabled`, creating the table when the file has none.
///
/// The `path_hash` repair is deliberately narrow: only when the key is **absent**
/// (not an empty string, not a value someone typed) and the file arms
/// `[mc_advertise]`, because that is the one identity the engine can resolve it
/// against. A file that names `path_hash` already keeps its own bytes.
fn rewrite(base: &str, enabled: bool) -> Result<(String, Vec<String>), String> {
    let mut doc: DocumentMut = base
        .parse()
        .map_err(|e| format!("the config on disk no longer parses: {e}"))?;
    let mut warnings = Vec::new();

    if doc.as_table().get("mc_relay").is_none() {
        let mut t = Table::new();
        t.set_implicit(false);
        doc["mc_relay"] = Item::Table(t);
    }
    let table = doc["mc_relay"].as_table_mut().ok_or_else(|| {
        "[mc_relay] in the config on disk is not a table, so it cannot be edited here".to_string()
    })?;
    advert_api::put(table, "enabled", &Tv::from(enabled));

    // `Config::validate` refuses `enabled = true` with no resolvable stamp, so a
    // file that arms `[mc_advertise]` and leaves `path_hash` out is given the one
    // value the engine can derive — and the answer says it wrote it.
    if enabled {
        let table = doc["mc_relay"]
            .as_table()
            .ok_or_else(|| "[mc_relay] is not a table".to_string())?;
        let hash_missing = !table
            .get("path_hash")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let advert_on = doc
            .as_table()
            .get("mc_advertise")
            .and_then(Item::as_table)
            .and_then(|t| t.get("enabled"))
            .and_then(Item::as_bool)
            .unwrap_or(false);
        if advert_on && hash_missing {
            let table = doc["mc_relay"].as_table_mut().expect("table");
            advert_api::put(table, "path_hash", &Tv::from("auto"));
            warnings.push(
                "also wrote path_hash = \"auto\": a relayed copy must carry this node's \
                 flood-path hash, and [mc_advertise] supplies the identity it resolves to"
                    .to_string(),
            );
        }
    }

    Ok((doc.to_string(), warnings))
}

/// The one answer builder, so the written and no-op paths cannot disagree about
/// what their flags mean.
#[allow(clippy::too_many_arguments)]
fn finish(
    api: &Api,
    req: &Body,
    written: Option<(&str, &str)>,
    changed: bool,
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
                "enabled": req.enabled,
                "written": written,
                "backup": backup,
                "changed": changed,
                "restart_required": advert_api::restart_required(api, new, changed),
                "matches_running": advert_api::matches_running(api, new).unwrap_or(false),
                "mc_relay_file": config_api::mc_relay_view(&cfg.mc_relay),
                "warnings": warnings,
                "note": note,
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

[mc_advertise]
enabled = true
name = "scope bench"
type = "repeater"
interval_s = 7200
key = "__DIR__/identity.key"

[state]
path = "__DIR__/state.json"

[mc_relay]
enabled = false
same_slot = true
contention = true
"#;

    struct Run {
        path: PathBuf,
        dir: PathBuf,
    }

    impl Run {
        fn new(text: &str) -> Self {
            let preferred = PathBuf::from("/tmp/opencode");
            let root = if preferred.is_dir() {
                preferred
            } else {
                std::env::temp_dir()
            };
            let dir = root.join(format!(
                "rr-mcrelayapi-{}-{}",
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
        let res = post_mc_relay(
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

    fn fixture() -> Run {
        let text = format!("{BASE}\n");
        Run::new(&text)
    }

    #[tokio::test]
    async fn enabling_writes_enabled_and_the_stamp_the_file_lacks() {
        let run = fixture();
        // Remove the path_hash the previous fixture never had: the file arms an
        // advert, so `auto` is resolvable and must be written or the candidate
        // is refused.
        let api = run.api();
        let (status, v) = post(&api, r#"{"enabled":true}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["mc_relay_file"]["enabled"], true);
        assert_eq!(v["data"]["mc_relay_file"]["path_hash"], "auto");
        assert_eq!(v["data"]["restart_required"], true);
        let text = run.text();
        assert!(text.contains("path_hash = \"auto\""), "{text}");
        assert!(text.contains("[mc_relay]\nenabled = true"), "{text}");
        assert!(
            v["data"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("path_hash")),
            "{v}"
        );
    }

    #[tokio::test]
    async fn disabling_writes_only_the_bit_and_keeps_the_stamp() {
        let run = fixture();
        let api = run.api();
        let _ = post(&api, r#"{"enabled":true}"#).await;
        let (status, v) = post(&api, r#"{"enabled":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["mc_relay_file"]["enabled"], false);
        assert_eq!(v["data"]["mc_relay_file"]["path_hash"], "auto");
        assert!(run.text().contains("[mc_relay]\nenabled = false"));
    }

    #[tokio::test]
    async fn the_same_value_is_a_byte_for_byte_no_op() {
        let run = fixture();
        let api = run.api();
        let _ = post(&api, r#"{"enabled":true}"#).await;
        let before = run.text();
        let (status, v) = post(&api, r#"{"enabled":true}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false);
        assert_eq!(v["data"]["written"], Value::Null);
        assert_eq!(run.text(), before);
    }

    #[tokio::test]
    async fn the_body_names_one_key_and_nothing_else() {
        let run = fixture();
        let api = run.api();
        let (status, v) = post(&api, r#"{"enabled":true,"same_slot":true}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            v["error"].as_str().unwrap().contains("unknown field"),
            "{v}"
        );
    }

    #[tokio::test]
    async fn a_file_that_no_longer_parses_is_refused_before_any_value_rule() {
        // A valid file gives `Config` its run; the source the route reads is then
        // pointed at a second file that does not parse, which is the state a hand
        // edit between two requests leaves.
        let run = Run::new(BASE);
        let mut cfg = crate::config::load(&run.path).expect("fixture loads");
        let bad = run.dir.join("broken.toml");
        std::fs::write(&bad, "[radio\n").expect("write broken file");
        cfg.source = Some(bad.display().to_string());
        let shared = Arc::new(Shared::new("web", vec![]));
        shared.set_monitor(false);
        let api = Arc::new(Api::new(shared, &cfg));

        let (status, v) = post(&api, r#"{"enabled":true}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            v["error"].as_str().unwrap().contains("no longer parses"),
            "{v}"
        );
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), "[radio\n");
    }
}
