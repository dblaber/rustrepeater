//! The config endpoints: read it (redacted), validate a candidate, apply one.
//!
//! Two rules shape this file.
//!
//! **Secrets never leave.** `/api/config` serves the *running* config with every
//! key that looks like a secret replaced by `{"redacted": true, "len": n}`. The
//! match is by substring, so it over-redacts (a future `psk2` or `token_file` is
//! caught before anyone remembers to add it) — over-redacting is an annoyance,
//! a leaked PSK is not. `[mc_advertise] key` is a *path* and stays visible: the
//! secret is the file it names, and this API never reads that.
//!
//! **Applying is not reloading.** The scan loop armed itself once, from the
//! config it was given; it cannot be retuned by an HTTP request without a
//! redesign of the loop. So `apply` validates, writes the file (with a backup)
//! and answers `restart_required: true`. A dashboard that implied otherwise
//! would be lying about the air.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use super::Api;
use crate::config::{Config, DWELL_FRAME_BYTES};

/// Keys whose *value* must never be serialised out of the process. Matched as a
/// substring of the lower-cased key name — see the module comment for why this
/// errs towards redacting too much.
const SECRET_HINTS: &[&str] = &[
    "psk",
    "secret",
    "token",
    "password",
    "passphrase",
    "apikey",
    "api_key",
    "private",
];

fn is_secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    SECRET_HINTS.iter().any(|hint| k.contains(hint))
}

/// What a secret is replaced with: the fact that something is there, and how
/// big it is, never the value.
fn marker_for(v: &toml::Value) -> toml::Value {
    let mut marker = toml::map::Map::new();
    marker.insert("redacted".into(), toml::Value::Boolean(true));
    match v {
        toml::Value::String(s) => {
            marker.insert("len".into(), toml::Value::Integer(s.chars().count() as i64));
        }
        toml::Value::Array(items) => {
            marker.insert("count".into(), toml::Value::Integer(items.len() as i64));
        }
        other => {
            marker.insert(
                "kind".into(),
                toml::Value::String(match other {
                    toml::Value::Integer(_) => "integer".into(),
                    toml::Value::Float(_) => "float".into(),
                    toml::Value::Boolean(_) => "boolean".into(),
                    toml::Value::Datetime(_) => "datetime".into(),
                    _ => "unknown".into(),
                }),
            );
        }
    };
    toml::Value::Table(marker)
}

/// Replace secret-looking values in a parsed TOML document, collecting the paths
/// it touched so the client can see what it is *not* being shown.
fn redact(v: &mut toml::Value, path: &str, out: &mut Vec<String>) {
    match v {
        toml::Value::Table(map) => {
            for (k, child) in map.iter_mut() {
                let here = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                // An empty value is not a secret, and hiding it would make a
                // missing PSK harder to notice than a redacted one.
                let empty = matches!(child, toml::Value::String(s) if s.is_empty());
                if is_secret(k) && !child.is_table() && !empty {
                    out.push(here);
                    *child = marker_for(child);
                    continue;
                }
                redact(child, &here, out);
            }
        }
        toml::Value::Array(items) => {
            for (i, child) in items.iter_mut().enumerate() {
                redact(child, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

/// Dotted paths of the secret-looking keys that carry a value. Used by `apply`
/// to notice when a candidate config would silently drop a channel key.
fn secret_paths(text: &str) -> BTreeSet<String> {
    let mut out = Vec::new();
    if let Ok(mut doc) = text.parse::<toml::Value>() {
        redact(&mut doc, "", &mut out);
    }
    out.into_iter().collect()
}

/// A request body that is either `{"text": "<toml>"}` or the TOML itself.
///
/// Accepting both is what lets `curl --data-binary @new.toml` work as well as a
/// JSON client. The ambiguity is theoretical: a TOML document that parses as a
/// JSON object with a `text` key is not a config this daemon would accept.
fn body_text(body: &[u8]) -> Result<String, String> {
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        if let Some(t) = v.get("text").and_then(Value::as_str) {
            return Ok(t.to_string());
        }
        if v.is_object() {
            // Almost certainly a dashboard posting back what `GET /api/config`
            // gave it. Say so: the JSON is not TOML, *and* that document has no
            // keys in it, so applying it would be a silent downgrade.
            return Err(concat!(
                "expected raw TOML (`--data-binary @file.toml`) or ",
                "{\"text\": \"<toml>\"}: a JSON config object is not TOML, and the object ",
                "GET /api/config serves is redacted — posting it back would drop every ",
                "channel key"
            )
            .to_string());
        }
    }
    Ok(String::from_utf8_lossy(body).into_owned())
}

/// `GET /api/config` — the running config, redacted, plus whether the file on
/// disk still matches it (it stops matching after `apply`, until a restart).
pub async fn get_config(State(api): State<Arc<Api>>) -> Response {
    let cfg = &api.running;
    let Some(source) = &cfg.source else {
        return Json(json!({"ok": true, "data": {
            "source": null,
            "note": "this run was not started from a config file",
            "config": summary(cfg),
        }}))
        .into_response();
    };
    let text = match std::fs::read_to_string(source) {
        Ok(t) => t,
        Err(e) => {
            return Json(json!({"ok": false, "error": format!("reading {source}: {e}")}))
                .into_response()
        }
    };
    let mut redacted = Vec::new();
    let shown = match text.parse::<toml::Value>() {
        Ok(mut doc) => {
            redact(&mut doc, "", &mut redacted);
            serde_json::to_value(doc).unwrap_or(Value::Null)
        }
        Err(e) => {
            return Json(json!({"ok": false, "error": format!("{source} no longer parses: {e}")}))
                .into_response()
        }
    };
    Json(json!({
        "ok": true,
        "data": {
            "source": source,
            "matches_running": api.running_text.as_deref() == Some(text.as_str()),
            "redacted": redacted,
            "config": shown,
            "effective": summary(cfg),
        }
    }))
    .into_response()
}

/// What the config *means* after derivation: dwell, preamble, sync word,
/// coverage, the CAD plan, the duty budget, which channels are armed. The file
/// says `sf = 7`; this says what the radio will be told.
pub fn summary(cfg: &Config) -> Value {
    let plan = cfg.scan_plan();
    let cov = crate::coverage::coverage(&plan, DWELL_FRAME_BYTES);
    let cad = crate::cad::plan(&plan);
    let (window_s, budget_pct) = cfg.duty.budget();
    let slots: Vec<Value> = plan
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let line = &cov.slots[i];
            json!({
                "name": s.name,
                "protocol": s.protocol,
                "freq_hz": s.freq_hz,
                "sf": s.sf,
                "bw_khz": s.bw_khz,
                "cr": s.cr,
                "ldro": match s.ldro() { Some(true) => "on", Some(false) => "off", None => "auto" },
                "sync_word": format!("{:#06X}", s.sync_word()),
                "preamble": s.preamble(),
                "dwell_ms": s.dwell_ms(),
                "airtime_128b_ms": line.airtime_ms,
                "window_ms": line.window_ms,
                "coverage_pct": (line.coverage_pct * 10.0).round() / 10.0,
                "duty_pct": cfg.duty_pct_for(s),
            })
        })
        .collect();

    // Channel *hashes* are public facts about the air (they are in every frame
    // header); the keys that produce them are not shown.
    let channels: Vec<Value> = cfg
        .channel
        .iter()
        .map(|c| {
            let hash = c
                .psk()
                .map(|psk| {
                    format!(
                        "{:02X}",
                        rr_meshtastic::crypto::channel_hash(c.name.as_bytes(), &psk)
                    )
                })
                .unwrap_or_else(|e| format!("unreadable: {e}"));
            json!({"name": c.name, "hash": hash})
        })
        .chain(cfg.mc_channels.iter().map(|c| {
            let hash = c
                .secret()
                .map(|s| format!("{:02X}", rr_meshcore::channel::channel_hash_variants(&s).0))
                .unwrap_or_else(|e| format!("unreadable: {e}"));
            json!({"name": c.name, "protocol": "meshcore", "hash": hash})
        }))
        .collect();

    json!({
        "device": {"name": cfg.device.name, "node_id": cfg.node_id().map(|id| format!("{id:08X}"))},
        "radios": cfg.radios().iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
        "fabric": cfg.is_fabric(),
        "monitor_only": false,
        "scan": cfg.relay.scan,
        "role": cfg.relay.role,
        "backoff_ms": cfg.relay.backoff_ms,
        "lbt": cfg.relay.lbt,
        "lbt_force_ms": cfg.relay.lbt_force_ms,
        "rx_timeout_s": cfg.relay.rx_timeout_s,
        "duty": {"window_s": window_s, "budget_pct": budget_pct},
        "coverage": {"cycle_ms": cov.cycle_ms, "frame_bytes": DWELL_FRAME_BYTES},
        "cad": {
            "symbols": cad.symbols,
            "cycle_ms": (cad.cycle_ms * 10.0).round() / 10.0,
            "shortest_preamble_ms": (cad.preamble_ms * 10.0).round() / 10.0,
            "fits": cad.fits,
            "report": cad.report(),
        },
        "slots": slots,
        "channels": channels,
        "mc_relay": {
            "enabled": cfg.mc_relay.enabled,
            "same_slot": cfg.mc_relay.same_slot,
            "contention": cfg.mc_relay.contention,
            "max_hops": cfg.mc_relay.max_hops,
            "path_hash": cfg.mc_relay.path_hash.as_deref().map(hex_or_auto),
        },
        "mc_advertise": {
            "enabled": cfg.mc_advertise.enabled,
            "name": cfg.mc_advertise.name,
            "type": cfg.mc_advertise.adv_type,
            "interval_s": cfg.mc_advertise.interval_s,
            "slot": cfg.mc_advertise.slot,
            "key": cfg.mc_advertise.key,
        },
        // The bridge is inert without a second radio; claiming it is on for a
        // one-radio config would tell the operator something that is not true.
        "bridge": {
            "enabled": cfg.is_fabric() && cfg.bridge.enabled,
            "mt_shift": cfg.bridge.mt_shift,
            "mt_require_channel": cfg.bridge.mt_require_channel,
            "mc_shift": cfg.bridge.mc_shift,
        },
        "state_path": cfg.state.path,
        "server_port": cfg.server.port,
        "web_listen": cfg.web.listen,
        "authenticated": cfg.web.token.is_some() || cfg.web.token_env.is_some(),
    })
}

/// `path_hash` is written as `"auto"` or as bytes; show it the way the config
/// does, and the way the log prints it.
fn hex_or_auto(raw: &str) -> String {
    if raw == "auto" {
        return "auto".to_string();
    }
    let trimmed = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
    match u8::from_str_radix(trimmed, 16) {
        Ok(b) => format!("0x{b:02X}"),
        Err(_) => raw.to_string(),
    }
}

/// `GET /api/config/effective` — [`summary`] on its own, for a dashboard that
/// does not want the file too.
pub async fn effective(State(api): State<Arc<Api>>) -> Json<Value> {
    Json(json!({"ok": true, "data": summary(&api.running)}))
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ValidateQ {
    /// Also report the derived plan (default true; `?plan=false` for a pure
    /// yes/no, which is what a pre-commit hook wants).
    plan: Option<bool>,
}

/// `POST /api/config/validate` — parse + cross-field checks, nothing written,
/// nothing applied. Warnings are things the config *allows* but that will hurt:
/// a dwell shorter than the frame it expects, a CAD plan that cannot fit.
pub async fn validate(Query(q): Query<ValidateQ>, body: axum::body::Bytes) -> Response {
    let text = match body_text(&body) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response()
        }
    };
    match check(&text) {
        Ok((cfg, warnings)) => {
            let mut data = json!({"valid": true, "warnings": warnings});
            if q.plan.unwrap_or(true) {
                data["effective"] = summary(&cfg);
            }
            Json(json!({"ok": true, "data": data})).into_response()
        }
        Err(e) => Json(json!({"ok": false, "error": e})).into_response(),
    }
}

/// Parse, validate, then look for the things that are legal and still wrong.
pub(crate) fn check(text: &str) -> Result<(Config, Vec<String>), String> {
    let cfg: Config = toml::from_str(text).map_err(|e| format!("{e}"))?;
    cfg.validate().map_err(|e| format!("{e:#}"))?;
    let mut warnings = Vec::new();
    let plan = cfg.scan_plan();
    let cov = crate::coverage::coverage(&plan, DWELL_FRAME_BYTES);
    for line in &cov.slots {
        if line.window_ms == 0 {
            warnings.push(format!(
                "slot {:?} dwell {} ms is not longer than the {} ms airtime of a {DWELL_FRAME_BYTES} B \
                 frame: it can never complete one, so it is blind whatever the switch order",
                line.name, line.dwell_ms, line.airtime_ms
            ));
        }
    }
    let cad = crate::cad::plan(&plan);
    if cfg.relay.scan == "cad" && !cad.fits {
        warnings.push(cad.report());
    }
    if cfg.web.listen.is_some() && cfg.web.token.is_none() && cfg.web.token_env.is_none() {
        warnings.push("[web] has no token: the API is unauthenticated (loopback only)".into());
    }
    Ok((cfg, warnings))
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ApplyQ {
    /// Write anyway when the candidate drops a secret the running config holds.
    allow_secret_loss: Option<bool>,
}

/// `POST /api/config/apply` — validate, back up, write. Does **not** reload the
/// running scan loop: the answer says `restart_required`.
pub async fn apply(
    State(api): State<Arc<Api>>,
    Query(q): Query<ApplyQ>,
    body: axum::body::Bytes,
) -> Response {
    let text = match body_text(&body) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response()
        }
    };
    let (_cfg, warnings) = match check(&text) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response()
        }
    };
    let Some(path) = api.running.source.clone() else {
        return (
            StatusCode::CONFLICT,
            Json(json!({"ok": false, "error": "this run has no config file to write to"})),
        )
            .into_response();
    };
    let running_text = api.running_text.clone().unwrap_or_default();
    // The redaction in `GET /api/config` means a dashboard cannot round-trip a
    // config: what it posts back has no keys in it. Refusing is the honest
    // answer, and it names what is missing instead of quietly dropping to an
    // unencrypted channel.
    let before = secret_paths(&running_text);
    let after = secret_paths(&text);
    let lost: Vec<&String> = before.difference(&after).collect();
    if !lost.is_empty() && !q.allow_secret_loss.unwrap_or(false) {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "code": "secret_loss",
                "error": format!(
                    "this config would drop {} secret field(s) the running one has: {} — they are \
                     never served over HTTP, so post the file from your real source of truth (or \
                     ?allow_secret_loss=true if that is what you want)",
                    lost.len(),
                    lost.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                ),
            })),
        )
            .into_response();
    }
    let backup = format!("{path}.bak");
    if !running_text.is_empty() {
        if let Err(e) = std::fs::write(&backup, &running_text) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": format!("writing {backup}: {e}")})),
            )
                .into_response();
        }
    }
    // Same-directory temp file, then rename: the operator either sees the old
    // config or the new one, never half of the new one at 3 a.m.
    let tmp = format!("{path}.rr-new");
    // Keep the file's own mode (a config may hold PSKs and be 0600 already;
    // silently widening or narrowing that from an HTTP call would be rude).
    let mode = std::fs::metadata(&path)
        .map(|m| m.permissions())
        .unwrap_or_else(|_| std::fs::Permissions::from_mode(0o600));
    if let Err(e) = std::fs::write(&tmp, &text)
        .and_then(|()| std::fs::set_permissions(&tmp, mode))
        .and_then(|()| std::fs::rename(&tmp, &path))
    {
        let _ = std::fs::remove_file(&tmp);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": format!("writing {path}: {e}")})),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "written": path,
                "backup": backup,
                "restart_required": true,
                "warnings": warnings,
                "note": "the scan loop keeps the config it armed with; restart to apply",
            }
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WITH_SECRETS: &str = r#"
[device]
name = "bench"

[radio]
backend = "sim"
[radio.sim]
medium = "m"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

# `[mc_advertise]` below needs a MeshCore slot to advertise on (validate
# refuses an advert with nowhere to go), so the fixture is a two-slot plan.
[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

# Synthetic key material (0x00..0x1f): a committed test must never carry a real
# channel key, and these tests only care about the shape of the value.
[channel]
name = "dmb"
psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="

[[mc_channels]]
name = "dmb"
secret_b64 = "AAAAAAAAAAAAAAAAAAAAAA=="

[mc_advertise]
enabled = true
name = "bench"
key = "/home/op/.config/rustrepeater/mc-identity.key"
"#;

    #[test]
    fn redaction_hides_keys_and_leaves_paths_and_hashes() {
        let mut doc = WITH_SECRETS.parse::<toml::Value>().unwrap();
        let mut redacted = Vec::new();
        redact(&mut doc, "", &mut redacted);
        let json = serde_json::to_value(&doc).unwrap();
        let text = json.to_string();
        assert!(
            !text.contains("AAECAwQFBgcICQoLDA0ODx"),
            "MT PSK must not appear"
        );
        assert!(
            !text.contains("AAAAAAAAAAAAAAAAAAAAAA"),
            "MC secret must not appear"
        );
        assert_eq!(json["channel"]["psk_b64"]["redacted"], true);
        assert_eq!(json["channel"]["psk_b64"]["len"], 44);
        assert_eq!(json["mc_channels"][0]["secret_b64"]["redacted"], true);
        // A key *path* is not a secret: hiding it makes the config unusable.
        assert_eq!(
            json["mc_advertise"]["key"],
            "/home/op/.config/rustrepeater/mc-identity.key"
        );
        assert_eq!(json["channel"]["name"], "dmb", "names stay");
        assert!(
            redacted.contains(&"channel.psk_b64".to_string())
                && redacted.contains(&"mc_channels[0].secret_b64".to_string()),
            "{redacted:?}"
        );
    }

    #[test]
    fn an_empty_secret_is_reported_as_empty_not_hidden() {
        let text = WITH_SECRETS.replace(
            r#"psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=""#,
            r#"psk_b64 = """#,
        );
        let mut doc = text.parse::<toml::Value>().unwrap();
        let mut redacted = Vec::new();
        redact(&mut doc, "", &mut redacted);
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(json["channel"]["psk_b64"], "");
        assert!(!redacted.iter().any(|p| p.ends_with("psk_b64")));
    }

    #[test]
    fn secret_paths_are_what_apply_would_lose() {
        let before = secret_paths(WITH_SECRETS);
        assert_eq!(before.len(), 2, "{before:?}");
        let after =
            secret_paths(&WITH_SECRETS.replace("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=", ""));
        let lost: Vec<&String> = before.difference(&after).collect();
        assert_eq!(lost, vec!["channel.psk_b64"]);
        assert!(
            secret_paths("not toml {{{").is_empty(),
            "unparseable is no paths"
        );
    }

    #[test]
    fn check_accepts_a_good_config_and_warns_about_a_blind_dwell() {
        let (cfg, warnings) = check(WITH_SECRETS).expect("valid");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cfg.scan_plan().len(), 2);
        // A dwell shorter than the frame's airtime is legal TOML and blind.
        let blind = WITH_SECRETS.replace("sf = 11", "sf = 12\ndwell_ms = 100");
        let (_, warnings) = check(&blind).expect("still valid");
        assert!(
            warnings.iter().any(|w| w.contains("blind")),
            "expected a coverage warning, got {warnings:?}"
        );
        // Anything `Config::validate` refuses is a 400 with its message.
        let bad = format!("{WITH_SECRETS}\n[relay]\nscan = \"telepathy\"\n");
        let err = check(&bad).expect_err("an unknown scan mode is refused");
        assert!(err.contains("scan"), "{err}");
    }

    #[test]
    fn summary_states_the_derived_plan_not_the_file() {
        let cfg = check(WITH_SECRETS).unwrap().0;
        let v = summary(&cfg);
        assert_eq!(v["slots"][0]["name"], "longfast");
        assert_eq!(v["slots"][0]["sync_word"], "0x24B4");
        assert_eq!(v["slots"][0]["preamble"], 16);
        assert_eq!(v["slots"][0]["dwell_ms"], 2250, "derived, not written");
        assert!(v["slots"][0]["coverage_pct"].as_f64().unwrap() > 0.0);
        assert_eq!(v["channels"][0]["name"], "dmb");
        assert_eq!(v["channels"][1]["protocol"], "meshcore");
        assert_eq!(
            v["mc_advertise"]["key"],
            "/home/op/.config/rustrepeater/mc-identity.key"
        );
        assert_eq!(v["web_listen"], Value::Null);
        assert_eq!(v["authenticated"], false);
        assert!(v["cad"]["report"].as_str().unwrap().contains("symbols"));
        // A one-radio config has no bridge to report, even if the file enables one.
        assert_eq!(v["fabric"], false);
        assert_eq!(v["bridge"]["enabled"], false);
        assert!(
            !v.to_string().contains("AAECAwQFBgcICQoLDA0ODx"),
            "the summary must never carry a key"
        );
    }

    #[test]
    fn path_hash_is_shown_as_the_config_wrote_it() {
        assert_eq!(hex_or_auto("auto"), "auto");
        assert_eq!(hex_or_auto("0x7d"), "0x7D");
        assert_eq!(hex_or_auto("b4"), "0xB4");
        assert_eq!(hex_or_auto("not-a-byte"), "not-a-byte");
    }

    #[test]
    fn a_json_envelope_and_a_raw_body_are_the_same_request() {
        assert_eq!(
            body_text(WITH_SECRETS.as_bytes()).unwrap().len(),
            WITH_SECRETS.len()
        );
        let wrapped = serde_json::to_vec(&json!({"text": WITH_SECRETS})).unwrap();
        assert_eq!(body_text(&wrapped).unwrap(), WITH_SECRETS);
    }

    #[test]
    fn posting_back_a_redacted_json_object_is_refused_with_the_reason() {
        // The shape a dashboard gets from `GET /api/config` is JSON *and* has no
        // keys in it; both facts belong in the error, not a TOML parse message.
        let obj = serde_json::to_vec(&json!({"channel": {"psk_b64": {"redacted": true}}})).unwrap();
        let err = body_text(&obj).expect_err("a JSON object is not a config");
        assert!(err.contains("redacted"), "{err}");
        // Plain text that is not JSON at all is still handed to the parser, so
        // the validator's own message is what the operator sees.
        assert_eq!(body_text(b"not toml at all").unwrap(), "not toml at all");
    }
}
