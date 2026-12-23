//! `POST /api/config/mc_relay` — the MeshCore relay switch, edited from the page.
//!
//! `[mc_relay] enabled` is the key that decides whether a heard MeshCore frame
//! may leave this radio at all — and it is three-state: the key **absent** means
//! relaying is on by default (dormant until a flood-path stamp resolves, which
//! the startup banner says), `true` arms it and demands a resolvable stamp, and
//! `false` turns it off. It is also the key an operator cannot see from the
//! dashboard when it is wrong: `enabled = false` returns before the scan loop logs
//! anything, so RX looks perfect (a frame decoded, a snoop row, a signal level) and
//! TX stays at zero with no refusal line to explain it. That silence is why this
//! route exists — a one-bit edit through the file, a restart, and one page's toggle
//! instead of an operator editing TOML over ssh.
//!
//! ## What it writes, and what it does not
//!
//! One key: `enabled`. It does **not** touch `same_slot`, `contention`, `max_hops`
//! or `transport_codes`; an operator who wants those changes the file. Because an
//! absent table is the on-by-default state and not the off one, toggling **off**
//! on a table-less file writes the explicit `false` — the no-op shortcut this
//! route used to have would have left the run relaying by default. Three
//! consequences are stated instead of hidden:
//!
//! * On a plan with one MeshCore slot, `enabled = true` with `same_slot = false`
//!   arms relay but gives it no egress slot. The answer carries a `warnings` line
//!   saying exactly that, because `same_slot` is a direction decision the route
//!   must not make for the operator. (`same_slot` itself defaults to `true` —
//!   the single-radio shape every MeshCore repeater has.)
//! * A relay copy must carry this node's path hash. When the file has no
//!   `path_hash` yet and arms a MeshCore identity, turning relay on would be
//!   refused by `Config::validate` for a stamp the operator did not type — so
//!   this route writes `path_hash = "auto"` beside `enabled = true` and says so
//!   in `warnings`. The identity that resolves it is the file's own —
//!   `[mc_advertise]` or an enabled `[[identities]]` row; with neither armed
//!   there is nothing to derive from, the key stays out, and the validator's
//!   refusal of an explicit `true` without a stamp is the answer, and the file
//!   is left alone.
//!
//! ## The write rules are the other routes' rules
//!
//! The base is the file **on disk**, not `api.running_text`: `apply` writes the
//! file and never reloads the loop, so after an un-applied write the disk is the
//! text about to change. A file that no longer parses is refused before any value
//! rule. The candidate goes through the same `Config::validate` a restart would
//! run, a refusal is a 400 that still carries `new_toml` and `diff` (that is the
//! text to fix), and a no-op write moves no byte and keeps no backup. Nothing here
//! touches the radio: a write that moved the file parks the cooperative reload on
//! the loop's own request slot (the answer's `restarting`), and `restart_required`
//! is what a staged write (`restart: false`) or a `[[radios]]` fabric run — the two
//! cases that park nothing — still has to do itself.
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

/// The body is the relay bit and the reload flag, and nothing else. An unknown
/// key is refused rather than ignored: a page that sends `same_slot` here must
/// learn it is a file edit, not have the value vanish.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    enabled: bool,
    /// Absent means: reload the run with what was just written. `false` writes
    /// the file and leaves the run alone, for a caller staging several writes.
    #[serde(default = "config_api::reload_wanted")]
    restart: bool,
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
            "this run has no config file to write: [mc_relay] belongs in one — start \
                 the daemon from a file, or use POST /api/config/apply",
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
                "the file no longer parses ({e}): fix it by hand, or replace it with \
                     POST /api/config/apply"
            ),
        );
    }

    // An absent `[mc_relay]` table is **not** the off answer any more: the key
    // absent means relaying is on by default (dormant until a stamp resolves),
    // so toggling off on a table-less file writes the explicit `false` — the
    // no-op shortcut would leave the run relaying by default and tell the
    // operator nothing moved. The diff below is the witness either way.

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
    if cfg.mc_relay.relay_enabled() && !cfg.mc_relay.same_slot && mc_slots <= 1 {
        warnings.push(
            "MeshCore relay is enabled, but a one-slot plan with same_slot = false has no other slot to forward to"
                .to_string(),
        );
    }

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
            format!("the file already says enabled = {}", req.enabled),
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
    // The `path_hash = "auto"` repair above is part of this same write, so it
    // needs no parking of its own: `changed` already counted both keys.
    let restarting = config_api::park_reload(&api, true, changed, req.restart);
    let note = if req.enabled {
        "restart to enable the MeshCore relay"
    } else {
        "restart to stop the MeshCore relay"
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

/// Rewrite `[mc_relay] enabled`, creating the table when the file has none.
///
/// The `path_hash` repair is deliberately narrow: only when the key is **absent**
/// (not an empty string, not a value someone typed) and the file arms a MeshCore
/// identity — `[mc_advertise]` **or an enabled `[[identities]]` row**, since the
/// identity moved to rows and the repair used to read only the legacy table —
/// because that is the one identity the engine can resolve it against. A file
/// that names `path_hash` already keeps its own bytes.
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

    // `path_hash = "auto"` is the one stamp this node can derive, so a file
    // that arms a MeshCore identity and leaves `path_hash` out is given it,
    // and the answer says it wrote it. The armed check is
    // `Config::mc_advert_armed`: a declared `[[identities]]` row counts
    // exactly like the legacy table. With none armed there is nothing to
    // derive from, the key stays out, and `Config::validate` refuses an
    // explicit `true` without a stamp — naming both fixes; that refusal is
    // the message.
    if enabled {
        let table = doc["mc_relay"]
            .as_table()
            .ok_or_else(|| "[mc_relay] is not a table".to_string())?;
        let hash_missing = !table
            .get("path_hash")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let armed = toml::from_str::<crate::config::Config>(base)
            .map(|c: crate::config::Config| c.mc_advert_armed())
            .unwrap_or(false);
        if armed && hash_missing {
            let table = doc["mc_relay"].as_table_mut().expect("table");
            advert_api::put(table, "path_hash", &Tv::from("auto"));
            warnings.push("also wrote path_hash = \"auto\"".to_string());
        }
    }

    Ok((doc.to_string(), warnings))
}

/// The one answer builder, so the written and no-op paths cannot disagree about
/// what their flags mean. `restarting` comes from the handler and nowhere else:
/// a helper that also answers refusals must not be a place a reload can be parked.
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
                "enabled": req.enabled,
                "written": written,
                "backup": backup,
                "changed": changed,
                "restart_required": advert_api::restart_required(api, new, changed),
                "restarting": restarting,
                "matches_running": advert_api::matches_running(api, new).unwrap_or(false),
                "mc_relay_file": config_api::mc_relay_view(&cfg),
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
            let root = std::env::temp_dir();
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
        let (status, v) = post(&api, r#"{"enabled":true,"restart":false}"#).await;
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
        let _ = post(&api, r#"{"enabled":true,"restart":false}"#).await;
        let (status, v) = post(&api, r#"{"enabled":false,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["mc_relay_file"]["enabled"], false);
        assert_eq!(v["data"]["mc_relay_file"]["path_hash"], "auto");
        assert!(run.text().contains("[mc_relay]\nenabled = false"));
    }

    /// An absent `[mc_relay]` table is the **on-by-default** state, not the off
    /// one: toggling off on a table-less file must write the explicit `false`.
    /// The shortcut this route used to take ("the file has no [mc_relay] table,
    /// so relay was already off: nothing moved") would have left the run
    /// relaying by default while telling the operator nothing moved.
    #[tokio::test]
    async fn disabling_on_a_table_less_file_writes_the_explicit_false() {
        let text = BASE.replace(
            "[mc_relay]\nenabled = false\nsame_slot = true\ncontention = true\n",
            "",
        );
        assert!(!text.contains("[mc_relay]"), "the fixture lost its table");
        let run = Run::new(&text);
        let api = run.api();
        let (status, v) = post(&api, r#"{"enabled":false,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["mc_relay_file"]["enabled"], false);
        assert!(
            run.text().contains("[mc_relay]\nenabled = false"),
            "{}",
            run.text()
        );
    }

    /// The same repair for the **row** shape: the armed MeshCore identity is an
    /// `[[identities]]` row and the legacy table is absent. The repair used to
    /// read only `[mc_advertise].enabled`, so a file whose identity moved to a
    /// row was refused with no stamp instead of being helped — the same stale
    /// read the identity-entity model fixed everywhere else (`mc_advert_armed`).
    #[tokio::test]
    async fn enabling_repairs_the_stamp_for_a_row_identity_too() {
        let text = r#"
[radio]
backend = "ch341"

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910_525_000
bw_khz = 62
sf = 7
cr = 5

[[identities]]
id = "mc-main"
kind = "mc_advertise"
enabled = true
name = "row bench"
key = "__DIR__/mc.key"

[state]
path = "__DIR__/state.json"

[mc_relay]
enabled = false
same_slot = true
"#;
        let run = Run::new(text);
        let api = run.api();
        let (status, v) = post(&api, r#"{"enabled":true,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["mc_relay_file"]["path_hash"], "auto", "{v}");
        assert!(
            run.text().contains("path_hash = \"auto\""),
            "the repair landed: {}",
            run.text()
        );
        assert!(
            v["data"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("path_hash")),
            "the answer says it wrote it: {v}"
        );
    }

    #[tokio::test]
    async fn the_same_value_is_a_byte_for_byte_no_op() {
        let run = fixture();
        let api = run.api();
        let _ = post(&api, r#"{"enabled":true,"restart":false}"#).await;
        let before = run.text();
        let (status, v) = post(&api, r#"{"enabled":true,"restart":false}"#).await;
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
        // A body this route never accepted has nothing to reload onto: the park
        // is downstream of the parse, and `restart` was left at its default here.
        assert!(api.shared.take_restart().is_none(), "{v} parked");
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
        // The same refusal class one step further in: the file could not be read,
        // so nothing was written and a run has nothing new to become.
        assert!(api.shared.take_restart().is_none(), "{v} parked");
    }

    /// The write and the reload are one request now: a file that moved is the
    /// operator asking the **run** to change, not only the file. Graded on the
    /// parked request itself rather than on the note, because the note is prose
    /// and `take_restart()` is the thing the scan loop actually acts on.
    #[tokio::test]
    async fn a_changed_relay_write_reloads_the_run_without_being_asked() {
        let run = fixture();
        let api = run.api();
        let (status, v) = post(&api, r#"{"enabled":true}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["restarting"], true, "{v}");
        assert_eq!(v["data"]["note"], "restarting", "{v}");
        assert_eq!(
            crate::web::config_api::take_parked_restart(&api.shared).await,
            Some(crate::restart::Target::Same),
            "the cooperative reload is parked, not merely offered"
        );
        // And the file really is the one the new image will read.
        assert!(run.text().contains("[mc_relay]\nenabled = true"));
    }

    /// `restart: false` is the staging opt-out: the file write is graded exactly
    /// as it was before, and the run is left alone so a caller can make three
    /// edits and reload once.
    #[tokio::test]
    async fn a_staged_relay_write_writes_the_file_and_leaves_the_run_alone() {
        let run = fixture();
        let api = run.api();
        let (status, v) = post(&api, r#"{"enabled":true,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(
            api.shared.take_restart(),
            None,
            "a staged write parks nothing"
        );
        // The write itself is unchanged by the opt-out.
        assert!(run.text().contains("[mc_relay]\nenabled = true"));
        assert!(
            v["data"]["note"]
                .as_str()
                .unwrap()
                .contains("restart to enable the MeshCore relay"),
            "{v}"
        );
    }

    /// A file that already said it moves no byte, so there is nothing for a run
    /// to reload — `restarting` is false with `restart` left at its default, which
    /// is the case a page's button must not disappear over.
    #[tokio::test]
    async fn a_no_op_relay_write_parks_no_reload() {
        let run = fixture();
        let api = run.api();
        let _ = post(&api, r#"{"enabled":true,"restart":false}"#).await;
        let (status, v) = post(&api, r#"{"enabled":true}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false, "{v}");
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(api.shared.take_restart(), None, "a no-op parks nothing");
    }
}
