//! `POST /api/config/radio` — the MeshToad's RX LED pulse, edited from the page.
//!
//! `[radio] rx_led_pulse_ms` dips `RXEN` low for that many milliseconds
//! after each RX-Done, so the board's green LED — gated by `RXEN` through
//! Q1, with no LED pin of its own — blinks once per received packet
//! instead of staying lit for as long as the radio sits in RX. `0` (the
//! default) leaves it a plain "in RX" lamp. The pulse exists only on the
//! CH341 backend: `Config::validate` refuses a non-zero value anywhere
//! else, and the engine's `Radio::rx_led_pulse()` answers `None` there,
//! so a file that names the key on a `spidev` hat or a `sim` run never
//! starts rather than pretending to blink.
//!
//! ## What it writes, and what it does not
//!
//! One key: `rx_led_pulse_ms` in `[radio]` — the primary radio. It does
//! not touch `backend`, `pins`, or a `[[radios]]` member's own copy; a
//! fabric's extra radios keep whatever their entries say, and a value
//! for one of those is a hand edit. `[radio]` is required by every
//! config, so the table is never created here.
//!
//! ## The write rules are the other routes' rules
//!
//! The base is the file **on disk**, not `api.running_text`; a file that
//! no longer parses is refused before any value rule; the candidate goes
//! through the same `Config::validate` a restart would run (which is
//! where the CH341-only refusal lives, so a `spidev` file gets a 400
//! carrying the candidate and diff, not a silent no-op); a no-op write
//! moves no byte and keeps no backup. Nothing here touches the radio: a
//! write that moved the file parks the cooperative reload on the loop's
//! own request slot (the answer's `restarting`), and `restart_required`
//! is what a staged write (`restart: false`) or a `[[radios]]` fabric
//! run — the two cases that park nothing — still has to do itself.
//!
//! No secret is in the body or in the answer, which is why this route is
//! not gated by `[web] key_edits`. `new_toml` and `diff` still go
//! through the channel scrubber, because the document beside the edited
//! table can hold a PSK and diff context would print it.

use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use toml_edit::{DocumentMut, Value as Tv};

use crate::web::{advert_api, channels_api, config_api, slots_api, Api};

/// The longest pulse `validate` accepts: a dip past a second disconnects
/// the FEM for a whole frame, which is a blind window, not a pulse.
pub(crate) const RX_LED_PULSE_MAX_MS: u64 = 1000;

/// The body is the pulse width and the reload flag, and nothing else.
/// An unknown key is refused rather than ignored: a page that sends
/// `backend` here must learn it is a file edit, not have the value
/// vanish. `0` turns the blink off.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    rx_led_pulse_ms: u64,
    /// Absent means: reload the run with what was just written. `false`
    /// writes the file and leaves the run alone, for a caller staging
    /// several writes.
    #[serde(default = "config_api::reload_wanted")]
    restart: bool,
}

pub async fn post_radio(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    let req: Body = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "body must be JSON with the single key \"rx_led_pulse_ms\" \
                     (0 = off, or 1–{RX_LED_PULSE_MAX_MS} ms): {e}"
                ),
            )
        }
    };
    if req.rx_led_pulse_ms > RX_LED_PULSE_MAX_MS {
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "[radio] rx_led_pulse_ms {} is longer than a second: a dip that \
                 long disconnects the FEM for a whole frame, which is a blind \
                 window, not a pulse",
                req.rx_led_pulse_ms
            ),
        );
    }

    let Some(path) = api.running.source.clone() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write: [radio] belongs in one — start \
                  the daemon from a file, or use POST /api/config/apply",
        );
    };
    // The file on disk, not the text this run armed from: `apply` writes
    // the file and never reloads the loop, so the disk is what a second
    // pending write edits.
    let Some(base) = slots_api::disk_text(&api) else {
        return error(
            StatusCode::CONFLICT,
            "this run has no readable config file to write: [radio] belongs in a file",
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

    let (new, mut warnings) = match rewrite(&base, req.rx_led_pulse_ms) {
        Ok(v) => v,
        Err(msg) => return error(StatusCode::CONFLICT, msg),
    };
    let secrets = channels_api::secrets_in(&base, &new);
    let (changed, diff) = slots_api::unified_diff(&base, &new);

    // `check` runs the same validation a restart would — including the
    // CH341-only refusal, which is how a non-CH341 file learns the pulse
    // does not exist for it. A refusal still answers with the candidate
    // and the diff, because that is the text the operator has to fix.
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
                "the file already says rx_led_pulse_ms = {}",
                req.rx_led_pulse_ms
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
        if req.rx_led_pulse_ms == 0 {
            "restart to stop blinking the RX LED".to_string()
        } else {
            format!(
                "restart to blink the RX LED for {} ms per packet",
                req.rx_led_pulse_ms
            )
        },
    )
}

/// Rewrite `[radio] rx_led_pulse_ms`. Every other key keeps the bytes the
/// file used for it; `[radio]` itself is required, so a missing table is
/// a file this route cannot be sure it understands.
fn rewrite(base: &str, rx_led_pulse_ms: u64) -> Result<(String, Vec<String>), String> {
    let mut doc: DocumentMut = base
        .parse()
        .map_err(|e| format!("the config on disk no longer parses: {e}"))?;
    let table = doc["radio"].as_table_mut().ok_or_else(|| {
        "[radio] in the config on disk is not a table, so it cannot be edited here".to_string()
    })?;
    advert_api::put(
        table,
        "rx_led_pulse_ms",
        &Tv::from(i64::try_from(rx_led_pulse_ms).unwrap_or(i64::MAX)),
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
                "rx_led_pulse_ms": req.rx_led_pulse_ms,
                "radio": {
                    "backend": cfg.radio.backend,
                    "rx_led_pulse_ms": cfg.radio.rx_led_pulse_ms,
                    "rx_led_supported": cfg.radio.backend == "ch341",
                },
                "written": written,
                "backup": backup,
                "changed": changed,
                "restart_required": advert_api::restart_required(api, new, changed),
                "restarting": restarting,
                "matches_running": advert_api::matches_running(api, new).unwrap_or(false),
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

    /// A CH341 plan with no `rx_led_pulse_ms` at all: the file inherits
    /// the off default, and this route is what makes the inherited state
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
                "rr-radioapi-{}-{}",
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
        let res = post_radio(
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
    async fn enabling_writes_one_key_and_keeps_the_rest() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"rx_led_pulse_ms":40,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["rx_led_pulse_ms"], 40);
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(v["data"]["radio"]["rx_led_supported"], true, "{v}");
        let text = run.text();
        assert!(text.contains("rx_led_pulse_ms = 40"), "{text}");
        // The slot region is untouched, and so is everything else.
        assert!(text.contains("freq_hz = 906_875_000"), "{text}");
    }

    #[tokio::test]
    async fn writing_the_value_the_file_already_says_is_a_no_op() {
        // An absent key and an explicit `0` are the same run but not the
        // same file: naming the default is a real write (one line), and
        // only re-writing what the file already says moves nothing.
        let text = BASE.replace(
            "backend = \"ch341\"",
            "backend = \"ch341\"\nrx_led_pulse_ms = 40",
        );
        let run = Run::new(&text);
        let api = run.api();
        let (status, v) = post(&api, r#"{"rx_led_pulse_ms":40,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false, "{v}");
        assert_eq!(v["data"]["written"], Value::Null, "{v}");
        // Turning it off from a file that names a width is a real write.
        let (status, v) = post(&api, r#"{"rx_led_pulse_ms":0,"restart":false}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert!(run.text().contains("rx_led_pulse_ms = 0"));
    }

    #[tokio::test]
    async fn a_pulse_over_a_second_is_refused_and_writes_nothing() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"rx_led_pulse_ms":5000,"restart":false}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains("second"), "{v}");
        assert!(
            !run.text().contains("rx_led_pulse_ms"),
            "the file was touched"
        );
    }

    #[tokio::test]
    async fn a_non_ch341_file_is_refused_by_validation_not_ignored() {
        let text = BASE.replace(
            "backend = \"ch341\"",
            "backend = \"sim\"\n\n[radio.sim]\nmedium = \"bench\"",
        );
        let run = Run::new(&text);
        let api = run.api();
        let (status, v) = post(&api, r#"{"rx_led_pulse_ms":40,"restart":false}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("CH341"),
            "the refusal must name the backend rule: {v}"
        );
        // The candidate is still answered, so the operator can see what
        // the file would have said — but nothing was written.
        assert!(v["new_toml"]
            .as_str()
            .unwrap()
            .contains("rx_led_pulse_ms = 40"));
        assert!(
            !run.text().contains("rx_led_pulse_ms"),
            "the file was touched"
        );
    }

    #[tokio::test]
    async fn a_run_without_a_file_is_refused() {
        let cfg: crate::config::Config = toml::from_str(BASE).expect("fixture parses");
        assert!(cfg.source.is_none());
        let shared = Arc::new(Shared::new("web", vec![]));
        let api = Arc::new(Api::new(shared, &cfg));
        let (status, v) = post(&api, r#"{"rx_led_pulse_ms":40}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
    }
}
