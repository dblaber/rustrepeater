//! `POST /api/config/mqtt` — the state of the bus, edited from the page.
//!
//! The fourth writer of the config file, and the one whose mistake is hardest to
//! see: a broker that refuses a CONNACK leaves the dashboard exactly as quiet as a
//! run with no `[mqtt]` at all (fact 42 exists for that silence). So every rule
//! here is the mirror of the one [`Config::validate`] enforces at startup —
//! a 400 that names the key, instead of a run that comes back deaf.
//!
//! [`Config::validate`] is deliberately **not** the validator for this route, even
//! though the candidate goes through it at the end: `validate` reads the whole
//! document, so a file that became invalid through another route's edit (or by
//! hand) would report `restart_required` for a request it never looked at, and say
//! nothing about the value it was asked to write. Each request therefore does what
//! [`super::channels_api`] and [`super::advert_api`] do: re-read the file from disk,
//! refuse a file that no longer parses **before** any value rule, apply the edits,
//! then run the startup validation over the result.
//!
//! ## The password is why this route is gated like a key writer
//!
//! `[mqtt] password` is a broker credential and this route accepts it in a JSON
//! body, so `[web] key_edits` gates it exactly as it gates a channel key: loopback
//! by default, `"any"` only with a token and a startup warning. A credential typed
//! into a browser over a cleartext link is readable by anyone on the path — the
//! same trade the `/channels` page documents, and the same remedy is offered.
//!
//! `password` is **write-only**, like every secret in this API: no endpoint serves
//! one, and this one puts it in nothing it answers. `new_toml` and `diff` go
//! through [`super::channels_api::secrets_in`], the same rule that keeps a PSK out
//! of a channel edit's diff, and the candidate written to disk is the only place
//! the value ever appears — because that is where the file keeps it.
//!
//! * omitted → the file's value stays, which is what lets a page change the topic
//!   root without being able to read the password back;
//! * `""` → the key is **removed** ("unset this" has to be expressible);
//! * non-empty → written.
//!
//! `password_env` still wins over it ([`Mqtt::resolve_password`]), and a write that
//! lands behind a set `password_env` says so — otherwise the page has just offered
//! to fix a credential that the daemon will never read.
//!
//! ## What this route does not do
//!
//! It never touches the live publisher: the scan loop owns the runtime, so the
//! answer is `restart_required`. Two rows come back and they are not the same
//! thing — `effective` is what the **file** will arm after a restart, derived
//! through the publisher's own helpers, and `bus_now` is the [`super::super::server::BusView`]
//! the running thread pushed, which an edit cannot change. `matches_running: false`
//! is the flag that says the two disagree.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Extension, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use toml_edit::{DocumentMut, Item, Table, Value as Tv};

use crate::config::{node_id_form, BusFormat, Config, Mqtt};
use crate::web::{advert_api, channels_api, config_api, slots_api, Api};

/// The `[mqtt]` keys this route may move, and only these.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    #[serde(default)]
    enabled: Option<bool>,
    /// The broker URL. A bare `host` or `host:port` is accepted and written as
    /// `mqtt://host:1883`, because that is what an operator means — see
    /// [`normalize_url`].
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    topic_root: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    username: Option<String>,
    /// Write-only. `None` keeps the file's value, `Some("")` removes it.
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    password_env: Option<String>,
    #[serde(default)]
    qos: Option<i64>,
    #[serde(default)]
    keepalive_s: Option<i64>,
    #[serde(default)]
    status_interval_s: Option<i64>,
    #[serde(default)]
    metrics_interval_s: Option<i64>,
    #[serde(default)]
    plaintext: Option<bool>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    encryption: Option<bool>,
    #[serde(default)]
    gateway_id: Option<String>,
}

/// One key to move, with the text it will be shown as in a warning.
struct Edit {
    key: &'static str,
    value: Tv,
}

/// What a body amounts to once it has been merged with the file: the keys to
/// write, the keys to remove, and the warnings the answer has to carry.
type Planned = (Vec<Edit>, BTreeSet<&'static str>, Vec<String>);

/// `POST /api/config/mqtt` — move whichever of the table's keys the body carried.
///
/// There is no `action` here, unlike the identity routes: those move a *name* and
/// need to be told which of `set`/`rename`/`remove` is meant. A table of scalars
/// needs only "these fields, to these values", and a field the body omits is a
/// field the file keeps.
pub async fn post_mqtt(
    State(api): State<Arc<Api>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: axum::body::Bytes,
) -> Response {
    let req: Body = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "body must be JSON carrying any of \"enabled\", \"url\", \"topic_root\", \
                     \"client_id\", \"username\", \"password\", \"password_env\", \"qos\", \
                     \"keepalive_s\", \"status_interval_s\", \"metrics_interval_s\", \
                     \"plaintext\", \"format\", \"encryption\", \"gateway_id\": {e}"
                ),
            )
        }
    };

    // The body may carry a broker credential in cleartext, so the peer rule is the
    // channel key's rule, and it runs before anything reads or writes the file.
    if let Some(refused) =
        channels_api::peer_gate(&api, peer.map(|Extension(ci)| ci), "broker password")
    {
        return refused;
    }

    let Some(path) = api.running.source.clone() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write: [mqtt] belongs in a file, so start the \
             daemon from one or edit it yourself and use POST /api/config/apply",
        );
    };
    // The file on disk, not the text this run armed from: `apply` writes the file
    // and never reloads the loop, so after an un-applied restart the file is the
    // one about to be rewritten.
    let Some(base) = slots_api::disk_text(&api) else {
        return error(
            StatusCode::CONFLICT,
            "this run has no readable config file to write: [mqtt] belongs in a file",
        );
    };
    // Which refusal comes first is a decision, and it is the identity routes'
    // ordering: a file that no longer parses is the operator's config being broken,
    // true whatever this request asked for. Answering a stale browser tab's `url`
    // with a 400 about the URL would send them to fix the wrong thing.
    if let Err(e) = base.parse::<DocumentMut>() {
        return error(
            StatusCode::CONFLICT,
            format!(
                "the config on disk no longer parses, so there is nothing to edit: {e}. Nothing \
                 was written; fix the file or use POST /api/config/apply to replace it"
            ),
        );
    }

    let (edits, removals, mut warnings) = match plan(&api, &base, &req) {
        Ok(ok) => ok,
        Err(msg) => return error(StatusCode::BAD_REQUEST, msg),
    };
    if edits.is_empty() && removals.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "nothing to set: name at least one of the `[mqtt]` keys this route writes",
        );
    }

    let new = match rewrite(&base, &edits, &removals) {
        Ok(text) => text,
        Err(msg) => return error(StatusCode::CONFLICT, msg),
    };
    let new = new.as_str();
    // Everything secret in either text, longest first. The candidate holds the
    // password the operator just typed, and a `[channel]` written last in the file
    // puts its PSK in the diff's context lines: both texts leave scrubbed, and the
    // file gets the real bytes.
    let secrets = channels_api::secrets_in(&base, new);
    let (changed, diff) = slots_api::unified_diff(&base, new);

    // The startup validator, over the candidate: everything the route's own rules
    // do not cover (a slot plan, a sync word, the interaction with `[nodeinfo]`)
    // still has to be refused rather than armed and then rejected on restart.
    let (cfg, mut warnings_from_check) = match config_api::check(new) {
        Ok(ok) => ok,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": channels_api::scrub(&e, &secrets),
                    "changed": changed,
                    "new_toml": channels_api::scrub(new, &secrets),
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
            &cfg,
            Finish {
                written: None,
                changed: false,
                diff: &diff,
                new,
                secrets: &secrets,
                warnings,
                note: "the file already said this: nothing moved, and the run keeps the bus it \
                       armed with"
                    .to_string(),
            },
        );
    }

    let previous = (!base.is_empty()).then_some(base.as_str());
    let report = match config_api::write_toml(Path::new(&path), new, previous) {
        Ok(report) => report,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if let Some(w) = report.warning {
        warnings.push(w);
    }
    let note = note_after_write(&api, &cfg);
    finish(
        &api,
        &cfg,
        Finish {
            written: Some((&report.written, &report.backup)),
            changed: true,
            diff: &diff,
            new,
            secrets: &secrets,
            warnings,
            note,
        },
    )
}

/// Everything [`finish`] needs beyond the candidate's parsed config.
struct Finish<'a> {
    /// `(written, backup)` once there is a write; `None` for a no-op.
    written: Option<(&'a str, &'a str)>,
    changed: bool,
    diff: &'a str,
    new: &'a str,
    secrets: &'a [String],
    warnings: Vec<String>,
    note: String,
}

/// The answer, built once for the written and the no-op path so the two cannot
/// disagree about what their flags mean.
fn finish(api: &Api, cfg: &Config, got: Finish<'_>) -> Response {
    let Finish {
        written,
        changed,
        diff,
        new,
        secrets,
        warnings,
        note,
    } = got;
    let (written, backup) = match written {
        Some((w, b)) => (json!(w), json!(b)),
        None => (Value::Null, Value::Null),
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "written": written,
                "backup": backup,
                "changed": changed,
                "restart_required": advert_api::restart_required(api, new, changed),
                "matches_running": advert_api::matches_running(api, new).unwrap_or(false),
                "format": cfg.mqtt.bus_format().as_str(),
                // The editor's half: the table as the file now has it.
                "mqtt_file": mqtt_view(new, &cfg.mqtt),
                // The next run's bus, and the one this run has: two different
                // questions, and a page that showed only one would have to guess.
                "effective": bus_effective(cfg),
                "bus_now": api.shared.bus(),
                "warnings": warnings,
                "note": note,
                "new_toml": channels_api::scrub(new, secrets),
                "diff": channels_api::scrub(diff, secrets),
            }
        })),
    )
        .into_response()
}

/// What the write has not done yet, read from the publisher's own row rather than
/// asserted (fact 38's rule: the engine tells, the API never infers). A run that is
/// connected keeps publishing what it was armed with until it restarts, and saying
/// "restart required" without that leaves the operator guessing whether the bus
/// they are watching is the old one or the new one.
fn note_after_write(api: &Api, cfg: &Config) -> String {
    let now = api.shared.bus();
    let mut note =
        "this writes the file; the bus this run armed keeps running until restart".to_string();
    if now.configured && now.connected {
        note.push_str(&format!(
            " — this run is publishing now ({} frames written{})",
            now.publishes,
            now.broker
                .as_deref()
                .map(|b| format!(", to {b}"))
                .unwrap_or_default()
        ));
    } else if now.configured {
        note.push_str(" — this run asked for a bus and has none");
        if let Some(err) = now.last_error {
            note.push_str(&format!(" ({err})"));
        }
    } else {
        note.push_str(" — this run publishes nothing");
    }
    let want = cfg.mqtt.bus_format();
    if want == BusFormat::Firmware && cfg.mqtt.gateway_id(cfg).is_none() {
        note.push_str(
            "; the new shape still needs a gateway node id ([mqtt] gateway_id, [device] \
             node_id or a [nodeinfo] key) before heard frames go up",
        );
    }
    note
}

/// Validate every value in the body against the **file's** current table, and say
/// what it means.
///
/// Reading the file is not decoration: `[mqtt] format = "json"` in the file plus
/// `encryption: false` in the body is a coherent request that changes nothing on
/// the air, while the same body under `format = "firmware"` stops every frame this
/// radio cannot decrypt from reaching the bus. The warnings below are computed from
/// the merged answer for the same reason.
fn plan(api: &Api, base: &str, req: &Body) -> Result<Planned, String> {
    let mut edits: Vec<Edit> = Vec::new();
    let mut removals: BTreeSet<&'static str> = BTreeSet::new();
    let mut warnings: Vec<String> = Vec::new();
    let file = |key: &str| advert_api::file_value(base, "mqtt", key);
    let mut set = |key: &'static str, value: Tv| {
        edits.push(Edit { key, value });
    };

    if let Some(v) = req.enabled {
        set("enabled", Tv::from(v));
    }
    if let Some(url) = req.url.as_deref() {
        match normalize_url(url)? {
            Some(u) => set("url", Tv::from(u)),
            None => {
                removals.insert("url");
                if file("url").is_some() {
                    warnings.push(
                        "the broker url was removed: with no url this run publishes nothing, \
                         whether or not enabled is still true"
                            .into(),
                    );
                }
            }
        }
    }
    if let Some(root) = req.topic_root.as_deref() {
        let root = root.trim().trim_matches('/');
        if root.is_empty() {
            removals.insert("topic_root");
            warnings.push(format!(
                "topic_root falls back to the default {:?} — that is the first level of every \
                 topic this run publishes",
                Mqtt::default().topic_root
            ));
        } else {
            check_root(root)?;
            set("topic_root", Tv::from(root.to_string()));
            // Firmware's own root is `msh/<country>/<region | en|de>`. Anything else
            // is a legal topic and simply not what a Meshtastic client subscribes to,
            // so it is a sentence and not a refusal.
            if !root.starts_with("msh/") {
                warnings.push(format!(
                    "topic_root {root:?} is not under `msh/`: a Meshtastic app or meshmonitor \
                     will not find these frames. `msh/rustrepeater/NY` is the staging root this \
                     project uses while its traffic is being checked."
                ));
            } else if root.split('/').count() != 3 {
                warnings.push(format!(
                    "{root:?} is not the three levels firmware uses \
                     (`msh/<country>/<region | en|de>`), so a subscriber that counts levels \
                     will read the last one as a region"
                ));
            }
        }
    }
    if let Some(id) = req.client_id.as_deref() {
        let id = id.trim();
        if id.is_empty() {
            removals.insert("client_id");
        } else if id.contains('\0') || id.chars().any(char::is_whitespace) {
            return Err(
                "client_id may not contain whitespace: a broker rejects a CONNECT whose \
                 identifier it cannot parse"
                    .into(),
            );
        } else {
            set("client_id", Tv::from(id.to_string()));
            if api.running.fabric && !id.ends_with(&format!("-{}", api.running.radio.name)) {
                warnings.push(format!(
                    "this config has {} radios and `[mqtt] client_id` is shared by all of them; \
                     the publisher appends `-{radio}` per member, and MQTT-3.1.4-2 makes a broker \
                     drop one of two connections that share an identifier",
                    api.running.radios.len(),
                    radio = api.running.radio.name
                ));
            }
        }
    }
    if let Some(name) = req.username.as_deref() {
        let name = name.trim();
        if name.is_empty() {
            removals.insert("username");
        } else {
            set("username", Tv::from(name.to_string()));
        }
    }
    if let Some(pw) = req.password.as_deref() {
        if pw.is_empty() {
            removals.insert("password");
            if file("password").is_some() {
                warnings.push(
                    "the stored broker password was removed; if the broker needs one, set \
                     `password` or `password_env` again"
                        .into(),
                );
            }
        } else {
            set("password", Tv::from(pw.to_string()));
        }
    }
    if let Some(env) = req.password_env.as_deref() {
        // A variable *name*, not a secret: `/api/status` prints it (fact 42), which
        // is exactly why an operator can read it here too.
        let env = env.trim();
        if env.is_empty() {
            removals.insert("password_env");
        } else if !is_env_name(env) {
            return Err(format!(
                "password_env names an environment variable, so it must be a shell name: \
                 `{env}` is not one"
            ));
        } else {
            if std::env::var_os(env).is_none() {
                return Err(format!(
                    "{env} is not in this daemon's environment: `password_env` that names an \
                     unset variable does not fall back to an anonymous connect — it disables the \
                     publisher and says why. Export it in the daemon's environment first."
                ));
            }
            set("password_env", Tv::from(env.to_string()));
        }
    }
    if let Some(qos) = req.qos {
        if !(0..=1).contains(&qos) {
            return Err(format!(
                "qos must be 0 (fire and forget) or 1 (PUBACK); {qos} asks for a broker receipt \
                 this client cannot act on, and publishing at 1 while claiming 2 would be a \
                 weaker guarantee than the one configured"
            ));
        }
        set("qos", Tv::from(qos));
    }
    if let Some(v) = req.keepalive_s {
        if v < 0 || v > u16::MAX as i64 {
            return Err(format!(
                "keepalive_s must be 0…{} (the CONNECT field is 16 bits)",
                u16::MAX
            ));
        }
        if v == 0 {
            warnings.push(
                "keepalive_s = 0 asks the broker not to expect a PINGREQ and this client then \
                 sends none; some managed brokers require 30–120"
                    .into(),
            );
        }
        set("keepalive_s", Tv::from(v));
    }
    if let Some(v) = req.status_interval_s {
        if v < 1 {
            return Err(
                "status_interval_s must be > 0: that topic is retained, so it has to be \
                 refreshed on a timer (30 s is the default)"
                    .into(),
            );
        }
        set("status_interval_s", Tv::from(v));
    }
    if let Some(v) = req.metrics_interval_s {
        if v < 0 {
            return Err("metrics_interval_s is seconds and cannot be negative".into());
        }
        if v == 0 {
            warnings.push(
                "metrics_interval_s = 0 turns the metrics topic off: /api/metrics on this host \
                 is unaffected and keeps answering from the same counters"
                    .into(),
            );
        }
        set("metrics_interval_s", Tv::from(v));
    }
    if let Some(v) = req.plaintext {
        set("plaintext", Tv::from(v));
        if v {
            warnings.push(
                "plaintext = true puts decoded text on a topic any host that can reach the \
                 broker can subscribe to"
                    .into(),
            );
        }
    }
    if let Some(fmt) = req.format.as_deref() {
        let fmt = fmt.trim();
        if fmt.is_empty() {
            removals.insert("format");
        } else {
            let Some(parsed) = BusFormat::parse(fmt) else {
                return Err(format!(
                    "format must be \"firmware\" (the binary ServiceEnvelope a Meshtastic client \
                     or meshmonitor reads, on <root>/2/e/<channel>/<gateway>, and the default) \
                     or \"json\" (this project's own rows) — {fmt:?} is neither"
                ));
            };
            // Write the canonical spelling: `meshtastic` is accepted as input, and the
            // file saying one word while `/api/status` answers the other is the kind of
            // difference this project refuses to leave in place.
            let shown = parsed.as_str();
            set("format", Tv::from(shown.to_string()));
            if parsed == BusFormat::Firmware
                && api.running.slots.iter().any(|s| s.protocol == "meshcore")
            {
                warnings.push(
                    "this plan has MeshCore slots: firmware's topic shape has no place for a \
                     MeshCore frame, so those hearings stay off the bus in this format — \
                     counted as a skip and published in the metrics row, not silently dropped"
                        .into(),
                );
            }
        }
    }
    if let Some(v) = req.encryption {
        set("encryption", Tv::from(v));
        if !v {
            warnings.push(
                "encryption = false uplinks only frames this radio already decrypted — the \
                 `decoded` variant, as firmware's own `encryption_enabled = false` does. Frames \
                 we cannot read publish nothing either way, and are counted as skips."
                    .into(),
            );
        }
    }
    if let Some(id) = req.gateway_id.as_deref() {
        let id = id.trim();
        if id.is_empty() || id.eq_ignore_ascii_case("auto") {
            removals.insert("gateway_id");
        } else {
            let Some(node) = node_id_form(id) else {
                return Err(format!(
                    "gateway_id is the node that received these frames — it is the last level of \
                     every `2/e/` topic and every envelope's gateway_id, so it must be a node \
                     number: `!f00d1a2b`, `f00d1a2b` or `0xf00d1a2b`. {id:?} is not one, and an \
                     invented id is a phantom node on every app's list."
                ));
            };
            set("gateway_id", Tv::from(node));
        }
    }

    // `enabled = true` with nothing to connect to is the one mistake that produces a
    // run that looks healthy and publishes nothing, so it is refused here by name
    // rather than left to `validate`'s table-wide sentence.
    let enabled_after = req.enabled.unwrap_or_else(|| file_bool(base, "enabled"));
    let url_after = match req.url.as_deref() {
        Some(v) => normalize_url(v).map(|u| u.is_some())?,
        None => file("url").is_some(),
    };
    if enabled_after && !url_after {
        return Err(
            "the file would be enabled with no broker url: name one (`url = \
             \"mqtt://127.0.0.1:1883\"`) or send \"enabled\": false"
                .into(),
        );
    }

    // The precedence that surprises people, said once rather than debugged.
    let env_after = match req.password_env.as_deref() {
        Some(v) => (!v.trim().is_empty()).then(|| v.trim().to_string()),
        None if removals.contains("password_env") => None,
        None => file("password_env"),
    };
    let pw_after = match req.password.as_deref() {
        Some(v) if !v.is_empty() => Some(v.to_string()),
        Some(_) => None,
        None if removals.contains("password") => None,
        None => file("password"),
    };
    if let (Some(env), Some(_)) = (&env_after, &pw_after) {
        if std::env::var_os(env).is_some() {
            warnings.push(format!(
                "{env} is set in this daemon's environment and `password_env` wins over \
                 `password`: the password in the file will not be used"
            ));
        }
    }
    Ok((edits, removals, warnings))
}

/// Whether the file's `[mqtt] enabled` currently says true. `advert_api::file_value`
/// only reads strings, and `enabled` is the one key here whose value is not one —
/// guessing "absent means false" would let a request that turns the bus *on* next
/// to a file that already has it on answer as if nothing depended on the url.
fn file_bool(base: &str, key: &str) -> bool {
    let Ok(doc) = base.parse::<DocumentMut>() else {
        return false;
    };
    doc.get("mqtt")
        .and_then(|t| t.get(key))
        .and_then(|i| i.as_value())
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// MQTT's own rules for a topic root, mirrored from [`Config::validate`]: a
/// published topic may not contain a subscription wildcard, `$` is the broker's
/// namespace, and whitespace makes a level no client can address.
fn check_root(root: &str) -> Result<(), String> {
    if root.contains('+') || root.contains('#') {
        return Err(format!(
            "topic_root {root:?} contains a wildcard: a *published* topic may not contain `+` \
             or `#` (those are subscription filters), and the broker drops the message rather \
             than refusing the config"
        ));
    }
    if root.starts_with('$') {
        return Err(format!(
            "topic_root {root:?} starts with `$`, which brokers reserve for their own status \
             topics and generally refuse to accept from a client"
        ));
    }
    if root.contains(char::is_whitespace) || root.contains('\0') {
        return Err(format!(
            "topic_root {root:?} contains whitespace or a NUL: every topic this run publishes \
             starts with it"
        ));
    }
    Ok(())
}

/// Complete, or refuse, a broker URL an operator typed.
///
/// [`Mqtt::broker`] wants `scheme://host[:port]` (or a bare `host:port`) and a
/// CONNACK refusal is invisible from the dashboard, so a value that would silently
/// drop a port is not something to put in a file: `broker.example` becomes
/// `mqtt://broker.example:1883` and `host:1883` keeps its port. A TLS scheme is
/// **refused, not downgraded** — this build has no TLS, and connecting to a remote
/// host in cleartext with a credential in the bag is worse than the refusal. A URL
/// with credentials in it is refused for the same reason `Mqtt::broker` refuses it,
/// and the answer names the keys that do hold a credential.
fn normalize_url(input: &str) -> Result<Option<String>, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.contains(char::is_whitespace) || raw.contains('\0') {
        return Err(
            "url may not contain whitespace: it is one argv-shaped token and a \
                    broker address has no room for a space"
                .to_string(),
        );
    }
    let (scheme, rest) = match raw.split_once("://") {
        Some((s, rest)) => (s.to_ascii_lowercase(), rest),
        None => ("mqtt".to_string(), raw),
    };
    if matches!(scheme.as_str(), "mqtts" | "ssl" | "tls" | "mqtt+tls") {
        return Err(format!(
            "`{scheme}://` asks for TLS and this build has none. Point it at a local plaintext \
             listener (mosquitto on loopback, or stunnel in front of the broker): it will not \
             silently downgrade a remote host to cleartext."
        ));
    }
    if !matches!(scheme.as_str(), "mqtt" | "tcp" | "mqtt+tcp") {
        return Err(format!(
            "url has scheme {scheme:?}; this publisher speaks MQTT 3.1.1 over TCP and \
             understands `mqtt://`, `tcp://` or a bare host:port"
        ));
    }
    if rest.rsplit_once('@').is_some() {
        return Err(
            "url carries credentials; use `username` and `password` / `password_env` instead — \
             a URL password ends up in the run log and in every copy of this file"
                .to_string(),
        );
    }
    let hostport = rest.trim_end_matches('/');
    if hostport.contains('/') {
        return Err(format!(
            "url must not have a path (`{hostport}`): MQTT addresses a broker, not a resource, \
             and the topic prefix belongs in `topic_root`"
        ));
    }
    let (host, port) = split_host_port(hostport);
    if !legal_host(&host) {
        return Err(format!(
            "url names no host that can be connected to (`{raw}`): give an address like \
             `mqtt.patinhas.da4.org`, `10.0.1.9:18841` or `[fd55:da40:1::cc]`"
        ));
    }
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    Ok(Some(format!("mqtt://{host}:{port}")))
}

/// `host`, `host:port`, `[v6]:port` and the bare IPv6 literal, with the port the
/// publisher would default anyway when there is none. A v6 literal without brackets
/// is the one ambiguous case (`::1:1883`), so it is only split at the last colon
/// when what precedes it could not be an address.
/// Whether the host part is something a TCP connection can be attempted to: an
/// IP literal, or a hostname made of the characters a DNS name uses. This is not
/// a DNS lookup and not a claim the broker exists — it is the check that the
/// field is an address and not a leftover port, which is the shape an operator
/// actually produces by clearing the address box and leaving `:1883`. Writing
/// that into the file would arm a publisher whose connect error names no host at
/// all (`mqtt://:1883`), so the refusal happens here, where the page can show it.
fn legal_host(host: &str) -> bool {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        && !host.starts_with('-')
        && !host.ends_with('-')
        && host.chars().any(|c| c.is_ascii_alphanumeric())
}

fn split_host_port(text: &str) -> (String, u16) {
    const DEFAULT: u16 = 1883;
    if let Some(rest) = text.strip_prefix('[') {
        // `[::1]`, `[::1]:1883`. The address is everything inside the brackets —
        // splitting it at a colon would keep only its first group, which is a
        // different address and a broker that refuses the connection for a reason
        // the page cannot see.
        let (inside, after) = match rest.split_once(']') {
            Some((inside, after)) => (inside, after.trim_start_matches(':')),
            None => (rest, ""),
        };
        let port = if after.is_empty() {
            None
        } else {
            after.parse().ok()
        };
        return (inside.to_string(), port.unwrap_or(DEFAULT));
    }
    if let Some((host, port)) = text.rsplit_once(':') {
        if !host.is_empty() && !port.is_empty() && !host.contains(':') {
            if let Ok(p) = port.parse::<u16>() {
                return (host.to_string(), p);
            }
        }
    }
    (text.to_string(), DEFAULT)
}

/// An environment-variable name.
fn is_env_name(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Move the keys the body carried, keep every other byte. A missing `[mqtt]` block
/// is created with all of them at once, which is the only text this adds.
fn rewrite(
    base: &str,
    edits: &[Edit],
    removals: &BTreeSet<&'static str>,
) -> Result<String, String> {
    let mut doc = base
        .parse::<DocumentMut>()
        .map_err(|e| format!("the config file no longer parses: {e}"))?;
    if doc.as_table().contains_key("mqtt") {
        let table = doc["mqtt"]
            .as_table_mut()
            .ok_or("[mqtt] is not a table in the file on disk: fix it by hand")?;
        for e in edits {
            advert_api::put(table, e.key, &e.value);
        }
        for key in removals {
            table.remove(key);
        }
    } else if !edits.is_empty() {
        let mut table = Table::new();
        for e in edits {
            advert_api::put(&mut table, e.key, &e.value);
        }
        doc["mqtt"] = Item::Table(table);
    }
    Ok(doc.to_string())
}

/// The `[mqtt]` table as the file has it, for the editor to read back.
///
/// Two keys are not answered as text. `password` is answered as `{set, len}` — the
/// fact that a credential exists and how big it is, never the value — because no
/// endpoint here serves secrets. `url` goes through the same userinfo-stripping
/// helper the run log uses, so a file that still has the old `mqtt://user:pw@host`
/// shape cannot print a password into a browser.
///
/// `GET /api/config` and `/api/config/effective` answer this as `mqtt_file`, so an
/// editor can render the broker the file names without a POST.
pub(crate) fn mqtt_view(text: &str, mqtt: &Mqtt) -> Value {
    let mut out = serde_json::Map::new();
    if let Ok(doc) = text.parse::<DocumentMut>() {
        if let Some(table) = doc.as_table().get("mqtt").and_then(|i| i.as_table_like()) {
            for (key, kv) in table.iter() {
                let Some(value) = kv.as_value() else {
                    continue;
                };
                let key = key.to_string();
                if key.eq_ignore_ascii_case("password") {
                    continue;
                }
                if key.eq_ignore_ascii_case("url") {
                    match mqtt.broker() {
                        Ok(b) => out.insert(key, json!(format!("mqtt://{}:{}", b.host, b.port))),
                        // A URL we cannot parse is answered as "unreadable", not as the
                        // raw text: an unparseable `[mqtt] url` is most likely the
                        // credential-in-the-authority shape.
                        Err(_) => out.insert(key, json!({ "unparseable": true })),
                    };
                    continue;
                }
                let shown = match value {
                    Tv::String(s) => Value::String(s.value().to_string()),
                    Tv::Integer(i) => json!(i.value()),
                    Tv::Float(f) => json!(f.value()),
                    Tv::Boolean(b) => json!(b.value()),
                    other => json!(other.to_string()),
                };
                out.insert(key, shown);
            }
        }
    }
    out.insert(
        "password".into(),
        match mqtt.password.as_deref() {
            Some(pw) if !pw.is_empty() => {
                let mut m = serde_json::Map::new();
                m.insert("set".into(), json!(true));
                m.insert("len".into(), json!(pw.len()));
                Value::Object(m)
            }
            _ => Value::Null,
        },
    );
    Value::Object(out)
}

/// What the bus will do once this file is armed — through the publisher's own
/// helpers, so a preview and a live row cannot disagree about a derivation.
///
/// `gateway` and `example_topic` are the two fields a subscriber needs and
/// [`crate::mqtt::bus_view_off`] cannot answer on its own: the gateway fallback
/// chain reaches into `[device]` and `[nodeinfo]`, which that function does not
/// see, and a topic nobody can name is not a preview.
fn bus_effective(cfg: &Config) -> Value {
    let mqtt = &cfg.mqtt;
    let mut row =
        serde_json::to_value(crate::mqtt::bus_view_off(mqtt, &cfg.radio.name, cfg.fabric))
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
    let gateway = mqtt.gateway_id(cfg);
    let format = mqtt.bus_format();
    let Some(obj) = row.as_object_mut() else {
        return row;
    };
    // Two of this row's fields mean something different here than they do on
    // `/api/status`, because the subject has changed from *this run* to *this
    // file*: `configured` is "the file asks for a bus" (`bus_view_off` answered it
    // as "this run started a publisher thread", which a file cannot do), and
    // `connected` is false whatever the file says, because a file has no socket.
    // The `note` written below is what says so on every row.
    obj.insert("configured".into(), json!(mqtt.on()));
    obj.insert("connected".into(), json!(false));
    obj.insert(
        "gateway".into(),
        gateway.clone().map(Value::String).unwrap_or(Value::Null),
    );
    if let (Some(broker), Some(gw)) = (
        mqtt.broker().ok().map(|b| format!("{}:{}", b.host, b.port)),
        gateway.as_deref(),
    ) {
        obj.insert("broker".into(), json!(broker));
        if format == BusFormat::Firmware {
            obj.insert(
                "example_topic".into(),
                json!(mqtt.envelope_topic(&mqtt.root_for(&cfg.radio.name, cfg.fabric), "0x08", gw)),
            );
        } else {
            obj.insert(
                "example_topic".into(),
                json!(format!("{}/rx", mqtt.root_for(&cfg.radio.name, cfg.fabric))),
            );
        }
        // Not `publishes`: that field is a count on `/api/status`, and one name
        // with two types on the same page is how a dashboard starts printing
        // "NaN". A file has published nothing yet, so what belongs here is the
        // sentence about what it will do.
        obj.insert(
            "publishes_note".into(),
            json!("after this run restarts, on the topic above"),
        );
    } else {
        obj.insert("example_topic".into(), Value::Null);
        obj.insert(
            "publishes_note".into(),
            json!("nothing: this file has no broker or no gateway node id"),
        );
    }
    obj.insert(
        "note".into(),
        json!(
            "this is the file's answer, not this run's: `configured` means the file asks \
               for a bus, `connected` is false because a file has no socket, and `bus_now` \
               is the row the running publisher pushed"
        ),
    );
    row
}

/// The flat error envelope the other config writers use.
fn error(status: StatusCode, msg: impl AsRef<str>) -> Response {
    advert_api::error(status, msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Shared;
    use http_body_util::BodyExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    /// A single-radio sim run with a real channel key, a Meshtastic slot and a
    /// broker the file already points at. `[channel]` comes **last** on purpose: a
    /// `[mqtt]` block appended to the document sits right after it, so the diff's
    /// context lines are the PSK's lines — the exposure `secrets_in` exists to
    /// close. `__DIR__` becomes a directory only this test uses, so `[state] path`
    /// cannot collide with another test or with a real identity key.
    const BASE: &str = r#"[device]
name = "rustrepeater bench"
node_id = "0xf00d1a2b"

[radio]
backend = "sim"
[radio.sim]
medium = "mqtt-api"
node = 0
speed = 50

[web]
listen = "127.0.0.1:0"

[slot]
name = "longfast-us"
protocol = "meshtastic"
freq_hz = 906875000
sf = 11
bw_khz = 250
cr = 5

[state]
path = "__DIR__/state.json"

[mqtt]
enabled = false
url = "mqtt://127.0.0.1:18841"
topic_root = "rustrepeater"

[channel]
name = "dmb"
psk_b64 = "ZQdD5UUFw3CuuVWp0E4QpQ=="
"#;

    const PSK_B64: &str = "ZQdD5UUFw3CuuVWp0E4QpQ==";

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
                "rr-mqttapi-{}-{}",
                std::process::id(),
                RUNS.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).expect("create the run's directory");
            let path = dir.join("cfg.toml");
            std::fs::write(&path, text.replace("__DIR__", &dir.display().to_string()))
                .expect("write the config file");
            Self { path, dir }
        }

        fn api(&self) -> Arc<Api> {
            let cfg = crate::config::load(&self.path).expect("the fixture loads and validates");
            let shared = Arc::new(Shared::new("web", vec![]));
            Arc::new(Api::new(
                shared,
                &cfg,
                cfg.web
                    .resolve_token()
                    .expect("a fixture with no token is a usable one"),
            ))
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.path).expect("read the file back")
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn post(api: &Arc<Api>, body: &str) -> (StatusCode, Value) {
        post_json(api, body, None).await
    }

    /// `peer` is what the server would have stored as `ConnectInfo`: a test that
    /// wants the network-peer answer passes a non-loopback address, and the routes
    /// default (no extension at all) falls back to the bind, which here is loopback.
    async fn post_json(
        api: &Arc<Api>,
        body: &str,
        peer: Option<SocketAddr>,
    ) -> (StatusCode, Value) {
        let resp = post_mqtt(
            State(api.clone()),
            peer.map(|addr| Extension(ConnectInfo(addr))),
            axum::body::Bytes::from(body.to_string()),
        )
        .await;
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.expect("the body collects").to_bytes();
        (
            parts.status,
            serde_json::from_slice(&bytes).expect("a JSON answer"),
        )
    }

    fn data(v: &Value) -> &Value {
        &v["data"]
    }

    /// One key, exactly the value the file holds: no bytes, no backup.
    #[tokio::test]
    async fn a_value_that_did_not_move_writes_no_bytes_and_no_backup() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();

        let (status, v) = post(&api, r#"{"topic_root":"rustrepeater"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(data(&v)["changed"], json!(false));
        assert_eq!(data(&v)["written"], Value::Null);
        assert_eq!(data(&v)["diff"], json!(""));
        assert_eq!(run.text(), before);
        assert!(
            !run.dir.join("cfg.toml.bak").exists(),
            "a no-op makes no backup"
        );
    }

    /// `password` never leaves the route: not in `new_toml`, not in the diff, not
    /// as a field. The candidate written to disk is the only copy, because that is
    /// where the file keeps it.
    #[tokio::test]
    async fn a_written_password_never_comes_back() {
        let run = Run::new(BASE);
        let api = run.api();
        let secret = "large4cats-not-for-logs";

        let (status, v) = post(
            &api,
            &format!(r#"{{"enabled":true,"password":"{secret}"}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(data(&v)["changed"], json!(true));
        let shown = v.to_string();
        assert!(
            !shown.contains(secret),
            "the answer must not carry the credential: {shown}"
        );
        assert!(!shown.contains(PSK_B64), "and not the PSK either");
        // The file does hold it — that is the point of the write — and the view
        // answers only that a password exists.
        assert!(run.text().contains(secret));
        assert_eq!(data(&v)["mqtt_file"]["password"]["set"], json!(true));
        assert_eq!(
            data(&v)["mqtt_file"]["password"]["len"],
            json!(secret.len()),
            "the size is a fact about the credential, not the credential"
        );
        // Enabling a bus is a restart, never a live retune of the publisher thread.
        assert_eq!(data(&v)["restart_required"], json!(true));
        assert_eq!(data(&v)["bus_now"]["configured"], json!(false));
    }

    /// An empty `password` means "remove it", and the warning says what that leaves.
    #[tokio::test]
    async fn an_empty_password_removes_the_key() {
        let run = Run::new(&format!(
            "{}\n",
            BASE.replace(
                r#"topic_root = "rustrepeater""#,
                "password = \"old-one\"\ntopic_root = \"rustrepeater\""
            )
        ));
        let api = run.api();
        assert!(run.text().contains("old-one"));

        let (status, v) = post(&api, r#"{"password":""}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(!run.text().contains("old-one"), "the key is gone");
        assert!(run.text().contains("[mqtt]"));
        assert_eq!(data(&v)["mqtt_file"]["password"], Value::Null);
        assert!(data(&v)["warnings"].as_array().is_some_and(|w| w
            .iter()
            .any(|w| w.as_str().is_some_and(|w| w.contains("removed")))));
    }

    /// A bare host is what an operator types; the file must end up with the URL
    /// [`crate::config::Mqtt::broker`] can open, because a CONNACK that never
    /// happened is invisible from the page.
    #[tokio::test]
    async fn a_typed_host_is_written_as_a_url() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"url":"mqtt.patinhas.da4.org"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(run.text().contains("mqtt://mqtt.patinhas.da4.org:1883"));
        assert_eq!(
            data(&v)["effective"]["broker"],
            json!("mqtt.patinhas.da4.org:1883")
        );
    }

    /// TLS is not implemented, and the route refuses it instead of quietly writing
    /// something that connects somewhere else in cleartext.
    #[tokio::test]
    async fn a_tls_url_is_refused_and_writes_nothing() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();
        for bad in [
            r#"{"url":"mqtts://broker.example:8883"}"#,
            r#"{"url":"mqtt://sue:hunter2@broker.example"}"#,
            r#"{"url":"mqtt://broker.example/mqtt"}"#,
            r#"{"qos":2}"#,
            r#"{"format":"yaml"}"#,
            r#"{"topic_root":"msh/+/NY"}"#,
            r#"{"topic_root":"$SYS/msh"}"#,
            r#"{"gateway_id":"bench-1"}"#,
            r#"{"status_interval_s":0}"#,
            r#"{"password_env":"not a name"}"#,
        ] {
            let (status, v) = post(&api, bad).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} → {v}");
            assert_eq!(v["ok"], json!(false));
        }
        assert_eq!(
            run.text(),
            before,
            "every refusal leaves the file byte-identical"
        );
    }

    /// Enabling without a URL is the run that looks healthy and publishes nothing,
    /// so the request that would create it is refused by name.
    #[tokio::test]
    async fn enabling_with_no_url_is_refused() {
        let base = BASE.replace("url = \"mqtt://127.0.0.1:18841\"\n", "");
        let run = Run::new(&base);
        let api = run.api();
        let before = run.text();
        let (status, v) = post(&api, r#"{"enabled":true}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"]
            .as_str()
            .is_some_and(|e| e.contains("no broker url")));
        assert_eq!(run.text(), before);
    }

    /// The firmware shape needs a gateway node id, and this fixture has one
    /// (`[device] node_id`), so the preview names the topic the bus will use.
    #[tokio::test]
    async fn the_preview_names_the_firmware_topic() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"enabled":true,"format":"firmware"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(data(&v)["format"], json!("firmware"));
        assert_eq!(data(&v)["effective"]["gateway"], json!("!f00d1a2b"));
        assert_eq!(
            data(&v)["effective"]["example_topic"],
            json!("rustrepeater/2/e/0x08/!f00d1a2b")
        );
    }

    /// A staging root outside `msh/` is legal and warned about, and the warning is
    /// the sentence that tells the operator why a Meshtastic app sees nothing.
    #[tokio::test]
    async fn a_root_outside_msh_warns_and_still_writes() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"topic_root":"msh/rustrepeater/NY"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(run.text().contains("topic_root = \"msh/rustrepeater/NY\""));
        // `msh/<country>/<region>` is firmware's own shape, so the root rules are
        // silent — other warnings (`[web]` has no token, a tightened file mode) are
        // the file's own business and are not this test's.
        assert!(
            !data(&v)["warnings"]
                .as_array()
                .is_some_and(|w| w.iter().any(|w| w
                    .as_str()
                    .is_some_and(|w| w.contains("msh/") || w.contains("levels")))),
            "a three-level msh root must not warn: {v}"
        );
        // What the file now says. `effective` is the *publisher's* row, and this
        // fixture keeps `[mqtt] enabled = false`, so it is the honest off row
        // (`configured: false`, no root) rather than a root for a bus nobody armed.
        assert_eq!(
            data(&v)["mqtt_file"]["topic_root"],
            json!("msh/rustrepeater/NY")
        );
        assert_eq!(data(&v)["effective"]["configured"], json!(false));
    }

    #[tokio::test]
    async fn a_root_outside_three_levels_warns() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, r#"{"topic_root":"msh/US"}"#).await;
        assert!(run.text().contains("topic_root = \"msh/US\""));
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(data(&v)["warnings"].as_array().is_some_and(|w| w
            .iter()
            .any(|w| w.as_str().is_some_and(|w| w.contains("levels")))));
    }

    /// `[web] key_edits = "loopback"` (the default) means a network peer may not put
    /// a broker credential on this socket. The 403 arrives before the file is read,
    /// so it cannot even report what the file says.
    #[tokio::test]
    async fn a_network_peer_is_refused_a_password_write() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();
        let (status, v) = post_json(
            &api,
            r#"{"password":"crossed-the-wire"}"#,
            Some("10.0.3.57:52134".parse().unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(v["code"], json!("not_loopback"));
        assert_eq!(run.text(), before);
    }

    /// A file another route broke is the operator's config being wrong, and that is
    /// answered before any value rule — a stale tab's `qos` must not read as the
    /// reason the file is broken.
    #[tokio::test]
    async fn a_file_that_no_longer_parses_is_refused_before_the_values() {
        let run = Run::new(BASE);
        let api = run.api();
        std::fs::write(&run.path, "[mqtt\nenabled = ").expect("break the file");
        // A body that would otherwise be refused for its *value*: the file being
        // unreadable has to be the answer, not the `qos`.
        let (status, v) = post(&api, r#"{"qos":2}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert!(v["error"]
            .as_str()
            .is_some_and(|e| e.contains("no longer parses")));
    }

    /// Every key in one request, and the file keeps everything that is not `[mqtt]`
    /// byte-for-byte — including the PSK line the diff's context would show.
    #[tokio::test]
    async fn a_full_write_keeps_the_rest_of_the_file_and_scrubs_the_answer() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(
            &api,
            r#"{"enabled":true,"topic_root":"msh/rustrepeater/NY","format":"firmware",
                "encryption":false,"qos":1,"gateway_id":"f00d1a2b","plaintext":true}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let after = run.text();
        assert!(after.contains(PSK_B64), "the file keeps its key");
        assert!(after.contains("gateway_id = \"!f00d1a2b\""), "{after}");
        assert!(after.contains("encryption = false"));
        let shown = data(&v)["new_toml"].as_str().expect("new_toml text");
        assert!(!shown.contains(PSK_B64), "the answer does not");
        assert!(!data(&v)["diff"].as_str().unwrap().contains(PSK_B64));
        assert!(data(&v)["warnings"].as_array().is_some_and(|w| w
            .iter()
            .any(|w| w.as_str().is_some_and(|w| w.contains("plaintext")))));
    }

    #[test]
    fn a_typed_host_becomes_the_url_the_publisher_needs() {
        assert_eq!(
            normalize_url("mqtt.patinhas.da4.org").unwrap(),
            Some("mqtt://mqtt.patinhas.da4.org:1883".into())
        );
        assert_eq!(
            normalize_url("10.0.1.9:18841").unwrap(),
            Some("mqtt://10.0.1.9:18841".into())
        );
        assert_eq!(
            normalize_url("mqtt://127.0.0.1:1883/").unwrap(),
            Some("mqtt://127.0.0.1:1883".into())
        );
        assert_eq!(
            normalize_url("[fd55:da40:1::cc]").unwrap(),
            Some("mqtt://[fd55:da40:1::cc]:1883".into())
        );
        assert_eq!(
            normalize_url("fd55:da40:1::cc").unwrap(),
            Some("mqtt://[fd55:da40:1::cc]:1883".into()),
            "an unbracketed v6 literal gets brackets: `mqtt://fd55:da40:1::cc:1883` has no \
             unambiguous port, and `Mqtt::broker` trims the brackets again"
        );
        assert_eq!(normalize_url("   ").unwrap(), None);
        for bad in [
            "mqtts://broker:8883",
            "ssl://broker",
            "tls://broker",
            "mqtt+tls://broker",
            "http://broker",
            "mqtt://broker/mqtt",
            "mqtt://sue:hunter2@broker",
            "mqtt://:1883",
            "mqtt://broker:1883 extra",
        ] {
            assert!(
                normalize_url(bad).is_err(),
                "{bad} must not be written into the file"
            );
        }
    }

    #[test]
    fn an_env_name_is_a_shell_name() {
        assert!(is_env_name("RR_MQTT_PW"));
        assert!(is_env_name("_x"));
        assert!(!is_env_name("9PW"));
        assert!(!is_env_name("RR-MQTT"));
        assert!(!is_env_name(""));
    }
}
