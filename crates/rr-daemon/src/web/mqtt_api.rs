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
//! ## The bus is per airframe
//!
//! One `[mqtt]` table, two publisher sessions, two topic trees
//! ([`crate::config::Air`]): Meshtastic's is firmware's contract
//! (`msh/<region>/2/e/<channel>/!<gateway>`, binary `ServiceEnvelope`),
//! MeshCore's is this project's own JSON rows under `rustrepeater/meshcore`.
//! So the body's per-airframe keys are **objects** (`"meshtastic": {...}`) and
//! the shared keys (`url`, `qos`, `password`, …) sit at the top. `topic_root` and
//! `client_id` without an airframe name are refused with a 400 naming the two
//! slices, rather than silently written into one of them.
//!
//! ## What this route does not do
//!
//! It never touches the live publisher: the scan loop owns the runtime, so the
//! answer is `restart_required`. Two rows come back and they are not the same
//! thing — `effective` is what the **file** will arm after a restart, derived
//! through the publisher's own helpers, and `bus_now` is the two
//! [`super::super::server::BusView`] rows the running threads pushed, which an
//! edit cannot change. `matches_running: false` is the flag that says the two
//! disagree.
//!
//! ## The password is why this route is gated like a key writer
//!
//! `[mqtt] password` is a broker credential and this route accepts it in a JSON
//! body, so `[web] key_edits` gates a body that **carries one** exactly as it
//! gates a channel key `set`: loopback by default, `"any"` only with a credential
//! and a startup warning. A credential typed into a browser over a cleartext link
//! is readable by anyone on the path — the same trade the `/channels` page
//! documents, and the same remedy is offered. A body that carries no secret stays
//! ungated, the reading [`super::mc_relay_api`] is built on: the gate exists to
//! keep a credential off a cleartext link, and a topic root has none.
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
//! `password_env` still wins over it while its variable is set
//! ([`Mqtt::resolve_password`]), and a write that lands behind a set variable says
//! so. A password written behind a variable that is **not** in this daemon's
//! environment removes the name in the same write and says so in `warnings`: the
//! name would keep outranking the value at every startup, and a `restart_required`
//! for a credential the run never reads is the dead button with a green
//! checkmark. The fallback itself ([`Mqtt::resolve_password`] using a stored
//! password when the variable is unset, and saying so at startup) is for files
//! that already hold the combination; the route does not write one.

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

use crate::config::{node_id_form, Air, Config, Mqtt};
use crate::web::{advert_api, channels_api, config_api, slots_api, Api};

/// The `[mqtt]` keys this route may move, and only these. Shared keys sit at the
/// top; the two airframes carry their own slice of root and client id.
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
    /// Meshtastic's slice: firmware's `msh/<region>` tree.
    #[serde(default)]
    meshtastic: Option<AirBody>,
    /// MeshCore's slice: this project's own JSON rows.
    #[serde(default)]
    meshcore: Option<AirBody>,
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
    /// MeshCore rows only: decoded text in the JSON rows. The Meshtastic slice's
    /// equivalent is `meshtastic.encryption` (firmware's own knob).
    #[serde(default)]
    plaintext: Option<bool>,
    /// Removed by name: the bus shape is derived from the airframe, not a key the
    /// file states. A legacy `[mqtt] format` is refused until it is deleted.
    #[serde(default)]
    format: Option<String>,
}

/// One airframe's slice of the body: the two keys its `[mqtt.<air>]` table may
/// move, plus Meshtastic's own two.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AirBody {
    #[serde(default)]
    topic_root: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    /// Firmware's `encryption_enabled` — the Meshtastic slice only. A MeshCore
    /// slice carrying it is refused: there is no such knob on a JSON row feed.
    #[serde(default)]
    encryption: Option<bool>,
    /// The gateway node id for firmware's `2/e/` topics — Meshtastic slice only.
    #[serde(default)]
    gateway_id: Option<String>,
}

/// One key to move, with the text it will be shown as in a warning.
struct Edit {
    key: &'static str,
    value: Tv,
}

/// One airframe's key to move: which `[mqtt.<air>]` table it lands in.
struct AirEdit {
    air: &'static str,
    key: &'static str,
    value: Tv,
}

/// What a body amounts to once it has been merged with the file: the keys to
/// write, the keys to remove, and the warnings the answer has to carry.
type Planned = (Vec<Edit>, Vec<AirEdit>, BTreeSet<&'static str>, Vec<String>);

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
                    "body must be JSON carrying any of \"enabled\", \"url\", \"username\", \
                     \"password\", \"password_env\", \"qos\", \"keepalive_s\", \
                     \"status_interval_s\", \"metrics_interval_s\", \"plaintext\", and the \
                     per-airframe objects \"meshtastic\"/\"meshcore\" (each: \"topic_root\", \
                     \"client_id\", and for meshtastic only \"encryption\", \"gateway_id\"): \
                     {e}"
                ),
            )
        }
    };

    // Only a body that carries the credential is gated, and the gate is the
    // channel key's: a secret typed into a browser over a cleartext link is
    // readable by anyone on the path, and it runs before anything reads or
    // writes the file. A body with no secret stays ungated — `key_edits` exists
    // to keep a credential off a cleartext link, and a topic root has none.
    if req.password.as_deref().is_some_and(|pw| !pw.is_empty()) {
        if let Some(refused) =
            channels_api::peer_gate(&api, peer.map(|Extension(ci)| ci), "broker password")
        {
            return refused;
        }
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

    let (edits, air_edits, removals, mut warnings) = match plan(&api, &base, &req) {
        Ok(ok) => ok,
        Err(msg) => return error(StatusCode::BAD_REQUEST, msg),
    };
    if edits.is_empty() && air_edits.is_empty() && removals.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "nothing to set: name at least one of the `[mqtt]` keys this route writes",
        );
    }

    let new = match rewrite(&base, &edits, &air_edits, &removals) {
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
                note: "the file already said this".to_string(),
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
                // The editor's half: the table as the file now has it.
                "mqtt_file": mqtt_view(new, &cfg.mqtt),
                // The next run's bus, and the one this run has: two different
                // questions, and a page that showed only one would have to guess.
                // Both are per airframe now — two sessions, two trees.
                "effective": bus_effective(cfg),
                "bus_now": api.shared.bus_all(),
                "warnings": warnings,
                "note": note,
                "new_toml": channels_api::scrub(new, secrets),
                "diff": channels_api::scrub(diff, secrets),
            }
        })),
    )
        .into_response()
}

/// What the write has not done yet, read from the publisher's own rows rather than
/// asserted (fact 38's rule: the engine tells, the API never infers) — and in one
/// clause, because this is the sentence under a green checkmark, not a report.
///
/// Two things it deliberately does not repeat. *That* the write is only a file
/// write: `restart_required` already answers that, and a confirmation that says it
/// three times is a confirmation nobody reads. And *why* a bus is down:
/// `bus_now`/`/api/status` carry `last_error` per airframe and the card prints it
/// beside each row, so the note that once pasted it in twice (both airs share one
/// unset `password_env`) only doubled the wall of text under the checkmark.
fn note_after_write(api: &Api, cfg: &Config) -> String {
    let mut publishing: Vec<&'static str> = Vec::new();
    let mut asked: Vec<&'static str> = Vec::new();
    let mut broker: Option<String> = None;
    for air in Air::ALL {
        let now = api.shared.bus(air.as_bus_air());
        if !now.configured {
            continue;
        }
        if now.connected {
            publishing.push(air.as_str());
            if broker.is_none() {
                broker = now.broker;
            }
        } else {
            asked.push(air.as_str());
        }
    }
    let mut note = if !publishing.is_empty() {
        format!(
            "restart to apply — this run publishes {}{}",
            publishing.join(" + "),
            broker.map(|b| format!(" to {b}")).unwrap_or_default()
        )
    } else if !asked.is_empty() {
        format!(
            "restart to apply — this run asked for a {} bus and has none",
            asked.join(" + ")
        )
    } else {
        "restart to apply — this run publishes nothing".to_string()
    };
    // The one thing the write cannot answer and the card's chip can: a firmware
    // bus with no gateway node id has no last topic level, so it stays silent
    // however the table reads.
    if cfg.mqtt.gateway_id(cfg).is_none() {
        note.push_str("; Meshtastic still needs a gateway id");
    }
    note
}

/// Validate every value in the body against the **file's** current table, and say
/// what it means.
///
/// Reading the file is not decoration: `[mqtt] plaintext = false` in the file plus
/// `plaintext: true` in the body is a coherent request that changes nothing on the
/// air while opening the MeshCore rows, and the warnings below are computed from the
/// merged answer for the same reason.
fn plan(api: &Api, base: &str, req: &Body) -> Result<Planned, String> {
    let mut edits: Vec<Edit> = Vec::new();
    let mut air_edits: Vec<AirEdit> = Vec::new();
    let mut removals: BTreeSet<&'static str> = BTreeSet::new();
    let mut warnings: Vec<String> = Vec::new();
    let file = |key: &str| advert_api::file_value(base, "mqtt", key);
    let mut set = |key: &'static str, value: Tv| {
        edits.push(Edit { key, value });
    };

    // A legacy `[mqtt] format` is no longer a key this file may carry: the bus
    // shape is derived from the airframe (firmware's envelope for Meshtastic,
    // this project's JSON rows for MeshCore). A body that names it is refused with
    // the fix, so an old browser tab cannot silently do nothing.
    if let Some(fmt) = req.format.as_deref() {
        let _ = fmt;
        return Err(
            "\"format\" is no longer a key: the bus shape follows the airframe — Meshtastic \
             always publishes firmware's binary ServiceEnvelope on <root>/2/e/<channel>/<gateway>, \
             MeshCore always publishes this project's JSON rows. Delete the `format` line from \
             [mqtt] by hand (POST /api/config/apply) and restart."
                .into(),
        );
    }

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
        // is exactly why an operator can read it here too. Whether the variable is
        // in this daemon's environment is judged once, in the merged block at the
        // end, because the honest answer depends on what the file will hold as
        // well as on the name.
        let env = env.trim();
        if env.is_empty() {
            removals.insert("password_env");
        } else if !is_env_name(env) {
            return Err(format!(
                "password_env names an environment variable, so it must be a shell name: \
                 `{env}` is not one"
            ));
        } else {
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
                "plaintext = true puts decoded MeshCore text on a topic any host that can reach \
                 the broker can subscribe to"
                    .into(),
            );
        }
    }

    // The two airframes' slices.
    if let Some(mt) = &req.meshtastic {
        plan_air(
            api,
            base,
            "meshtastic",
            Air::Meshtastic,
            mt,
            &mut air_edits,
            &mut removals,
            &mut warnings,
        )?;
    }
    if let Some(mc) = &req.meshcore {
        plan_air(
            api,
            base,
            "meshcore",
            Air::Meshcore,
            mc,
            &mut air_edits,
            &mut removals,
            &mut warnings,
        )?;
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
    //
    // First the removal rule: a password written in this body behind a
    // `password_env` the file already names, whose variable is **not** in this
    // daemon's environment. The name outranks the value at every startup, so
    // leaving it would answer `restart_required` for a credential the run never
    // reads — a dead button with a green checkmark — and the route removes it in
    // the same write, through the one write path, with a warning naming both
    // facts. A body that sets or removes the name itself is the operator's own
    // decision and is not touched here; when the variable *is* set the name stays
    // (it is the preferred mechanism) and the warning below says the file's value
    // will not be used.
    let pw_written = req.password.as_deref().is_some_and(|pw| !pw.is_empty());
    if pw_written && req.password_env.is_none() {
        if let Some(env) = file("password_env") {
            if std::env::var_os(&env).is_none() {
                removals.insert("password_env");
                warnings.push(format!(
                    "password_env = {env:?} removed: it outranks the password you just set \
                     and is not in this environment"
                ));
            }
        }
    }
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
    // The merged credential state, in the shapes an operator can act on: the
    // variable set (it wins, the file's value is ignored), named and unset with a
    // password stored (the run falls back to it and says so at startup), or named
    // and unset with nothing stored (a refusal, and only when this body is what
    // named the variable — a file that already holds that state is the startup
    // refusal's business, not every unrelated edit's).
    if let Some(env) = &env_after {
        if std::env::var_os(env).is_some() {
            if pw_after.is_some() {
                warnings.push(format!(
                    "{env} is set in this daemon's environment and `password_env` wins over \
                     `password`: the password in the file will not be used"
                ));
            }
        } else if pw_after.is_some() {
            warnings.push(format!(
                "{env} is not in this daemon's environment: the run uses the file's stored \
                 [mqtt] password and says so at startup"
            ));
        } else if req
            .password_env
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return Err(format!(
                "{env} is not in this daemon's environment and no [mqtt] password is stored: \
                 the publisher refuses rather than connecting anonymously. Export {env} before \
                 the restart, or set the broker password on the config screen."
            ));
        }
    }
    Ok((edits, air_edits, removals, warnings))
}

/// Validate one airframe's slice against the file and queue its edits.
#[allow(clippy::too_many_arguments)] // the two slices' edits, the file's text and
                                     // the warnings are shared accumulators, so
                                     // splitting them apart would split one plan.
fn plan_air(
    api: &Api,
    _base: &str,
    name: &'static str,
    air: Air,
    body: &AirBody,
    air_edits: &mut Vec<AirEdit>,
    removals: &mut BTreeSet<&'static str>,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    // `_base` is the file's text, kept as the base of the rewrite; these edits go
    // through `air_edits`, so nothing here reads it back.
    let mut set = |key: &'static str, value: Tv| {
        air_edits.push(AirEdit {
            air: name,
            key,
            value,
        });
    };

    if let Some(root) = body.topic_root.as_deref() {
        let root = root.trim().trim_matches('/');
        if root.is_empty() {
            let default = air.slice(&Mqtt::default()).topic_root.clone();
            removals_air(removals, name, "topic_root");
            warnings.push(format!(
                "[mqtt.{name}] topic_root falls back to the default {default:?} — that is the \
                 first level of every topic this airframe publishes"
            ));
        } else {
            check_root(root)?;
            set("topic_root", Tv::from(root.to_string()));
            // Firmware's own root is `msh/<country>/<region | en|de>`; anything else
            // is a legal topic and simply not what a Meshtastic client subscribes to,
            // so it is a sentence and not a refusal. MeshCore's default is not under
            // `msh/` on purpose — its rows are this project's own.
            if air == Air::Meshtastic && !root.starts_with("msh/") {
                warnings.push(format!(
                    "[mqtt.meshtastic] topic_root {root:?} is not under `msh/`: a Meshtastic app \
                     or meshmonitor will not find these frames. `msh/rustrepeater/NY` is the \
                     staging root this project uses while its traffic is being checked."
                ));
            } else if air == Air::Meshtastic && root.split('/').count() != 3 {
                warnings.push(format!(
                    "[mqtt.meshtastic] {root:?} is not the three levels firmware uses \
                     (`msh/<country>/<region | en|de>`), so a subscriber that counts levels \
                     will read the last one as a region"
                ));
            }
        }
    }
    if let Some(id) = body.client_id.as_deref() {
        let id = id.trim();
        if id.is_empty() {
            removals_air(removals, name, "client_id");
        } else if id.contains('\0') || id.chars().any(char::is_whitespace) {
            return Err(
                "[mqtt.<airframe>] client_id may not contain whitespace: a broker rejects a \
                 CONNECT whose identifier it cannot parse"
                    .into(),
            );
        } else {
            set("client_id", Tv::from(id.to_string()));
            if api.running.fabric && !id.ends_with(&format!("-{}", api.running.radio.name)) {
                warnings.push(format!(
                    "this config has {} radios and `[mqtt.{name}] client_id` is shared by all \
                     of them; the publisher appends `-{radio}` per member, and MQTT-3.1.4-2 \
                     makes a broker drop one of two connections that share an identifier",
                    api.running.radios.len(),
                    radio = api.running.radio.name
                ));
            }
        }
    }
    // Meshtastic's own two keys. MeshCore has no firmware contract, so a JSON-row
    // slice carrying either is a mistake worth naming.
    if air == Air::Meshtastic {
        if let Some(v) = body.encryption {
            set("encryption", Tv::from(v));
            if !v {
                warnings.push(
                    "[mqtt.meshtastic] encryption = false uplinks only frames this radio \
                     already decrypted — the `decoded` variant, as firmware's own \
                     `encryption_enabled = false` does. Frames we cannot read publish nothing \
                     either way, and are counted as skips."
                        .into(),
                );
            }
        }
        if let Some(id) = body.gateway_id.as_deref() {
            let Some(node) = node_id_form(id) else {
                return Err(format!(
                    "[mqtt.meshtastic] gateway_id is the node that received these frames — \
                     it is the last level of every `2/e/` topic and every envelope's \
                     gateway_id, so it must be a node number: `!f00d1a2b`, `f00d1a2b` or \
                     `0xf00d1a2b`. {id:?} is not one, and an invented id is a phantom node \
                     on every app's list."
                ));
            };
            set("gateway_id", Tv::from(node));
        }
    } else if body.encryption.is_some() || body.gateway_id.is_some() {
        return Err(
            "[mqtt.meshcore] has no `encryption` or `gateway_id`: MeshCore rows are this \
             project's own JSON (plaintext is `[mqtt] plaintext`), and there is no firmware \
             `2/e/` topic for a MeshCore frame to hang a gateway id on."
                .into(),
        );
    }

    Ok(())
}

/// Removals are keyed by the full dotted path, so two airframes can each drop a
/// `client_id` without one erasing the other's.
fn removals_air(removals: &mut BTreeSet<&'static str>, air: &'static str, key: &'static str) {
    match (air, key) {
        ("meshtastic", "topic_root") => removals.insert("mqtt.meshtastic.air.topic_root"),
        ("meshtastic", "client_id") => removals.insert("mqtt.meshtastic.air.client_id"),
        ("meshtastic", "encryption") => removals.insert("mqtt.meshtastic.encryption"),
        ("meshtastic", "gateway_id") => removals.insert("mqtt.meshtastic.gateway_id"),
        ("meshcore", "topic_root") => removals.insert("mqtt.meshcore.air.topic_root"),
        ("meshcore", "client_id") => removals.insert("mqtt.meshcore.air.client_id"),
        _ => unreachable!("the airframes carry exactly these keys"),
    };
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
        return Err(
            "a published topic may not contain a subscription wildcard (+ or #): the root is \
             the first level of every topic this run publishes, and a wildcard there is a \
             topic no broker will accept a PUBLISH on"
                .into(),
        );
    }
    if root.starts_with('$') {
        return Err(
            "$ is the broker's own namespace: a root that starts with it is refused by every \
             conforming broker"
                .into(),
        );
    }
    if root.chars().any(char::is_whitespace) {
        return Err(
            "a topic root may not contain whitespace: a level no client can address is not a \
             topic"
                .into(),
        );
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
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    let (scheme, rest) = match input.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => ("mqtt".to_string(), input),
    };
    match scheme.as_str() {
        "mqtt" => {}
        "mqtts" | "tls" | "ssl" => {
            return Err(format!(
                "`{input}` names TLS, and this build has no TLS: a quiet fallback to cleartext \
                 on a remote host would put the broker credential on the wire unprotected. Use \
                 a broker this daemon can reach in cleartext (a LAN host, or an SSH tunnel), or \
                 terminate TLS in front of it elsewhere."
            ))
        }
        other => {
            return Err(format!(
                "url must be mqtt://host:port, tcp://host:port or a bare host:port — `{other}` \
                 is not a scheme this publisher speaks"
            ))
        }
    }
    if rest.contains('@') {
        return Err(
            "a broker url may not carry credentials in the authority: `password` and \
             `password_env` are the keys that hold one, and a url with `user:pw@` in it ends up \
             in a log line, an error string and a browser tab"
                .into(),
        );
    }
    let (host, port) = split_host_port(rest);
    if !legal_host(&host) {
        return Err(format!(
            "`{host}` is not a host this publisher can attempt a connection to: an IP literal \
             or a DNS-style name, not a leftover port"
        ));
    }
    Ok(Some(format!("mqtt://{host}:{port}")))
}

/// `host`, `host:port`, `[v6]:port` and the bare IPv6 literal, with the port the
/// publisher would default anyway when there is none. A v6 literal without brackets
/// is the one ambiguous case (`::1:1883`), so it is only split at the last colon
/// when what precedes it could not be an address.
fn split_host_port(text: &str) -> (String, u16) {
    let text = text.trim().trim_end_matches('/');
    if let Some(rest) = text.strip_prefix('[') {
        if let Some((host, port)) = rest.split_once("]:") {
            let port = port.parse().unwrap_or(1883);
            return (format!("[{host}]"), port);
        }
        if let Some(host) = rest.strip_suffix(']') {
            return (format!("[{host}]"), 1883);
        }
    }
    match text.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            let port = port.parse().unwrap_or(1883);
            (host.to_string(), port)
        }
        // No colon at all, or every colon is inside a v6 literal: the bare address.
        _ => (text.to_string(), 1883),
    }
}

/// Whether the host part is something a TCP connection can be attempted to: an
/// IP literal, or a hostname made of the characters a DNS name uses. This is not
/// a DNS lookup and not a claim the broker exists — it is the check that the
/// field is an address and not a leftover port, which is the shape an operator
/// actually produces by clearing the address box and leaving `:1883`. Writing
/// that into the file would arm a publisher whose connect error names no host at
/// all (`mqtt://:1883`), so the refusal happens here, where the page can show it.
fn legal_host(host: &str) -> bool {
    let host = host.trim_matches(|c| c == '[' || c == ']');
    if host.is_empty() {
        return false;
    }
    if host.contains(':') {
        return host.parse::<std::net::Ipv6Addr>().is_ok();
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
        && !host.starts_with('-')
        && !host.ends_with('-')
}

/// An environment-variable name.
fn is_env_name(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Move the keys the body carried, keep every other byte. A missing `[mqtt]` block
/// is created with all of them at once, which is the only text this adds; the two
/// airframe slices are sub-tables of it.
fn rewrite(
    base: &str,
    edits: &[Edit],
    air_edits: &[AirEdit],
    removals: &BTreeSet<&'static str>,
) -> Result<String, String> {
    let mut doc = base
        .parse::<DocumentMut>()
        .map_err(|e| format!("the config file no longer parses: {e}"))?;
    let mqtt = if doc.as_table().contains_key("mqtt") {
        doc["mqtt"]
            .as_table_mut()
            .ok_or("[mqtt] is not a table in the file on disk: fix it by hand".to_string())?
    } else if edits.is_empty() && air_edits.is_empty() {
        return Ok(base.to_string());
    } else {
        let mut table = Table::new();
        for e in edits {
            advert_api::put(&mut table, e.key, &e.value);
        }
        doc["mqtt"] = Item::Table(table);
        doc["mqtt"].as_table_mut().unwrap()
    };
    for e in edits {
        advert_api::put(mqtt, e.key, &e.value);
    }
    for key in removals {
        if let Some((top, rest)) = key.split_once('.') {
            // A dotted path removes from a sub-table: `mqtt.meshtastic.client_id`.
            if top != "mqtt" {
                continue;
            }
            if let Some((air, sub)) = rest.split_once('.') {
                if let Some(Item::Table(t)) = mqtt.get_mut(air) {
                    t.remove(sub);
                }
            }
        } else {
            mqtt.remove(key);
        }
    }
    for e in air_edits {
        // `topic_root` and `client_id` live in the `[mqtt.<air>.air]` sub-table
        // (`MqttAir`), the airframe's own keys beside it; everything else the
        // slice may move lands in `[mqtt.<air>]` itself.
        let sub = matches!(e.key, "topic_root" | "client_id");
        let mut table = mqtt
            .entry(e.air)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| {
                format!("[mqtt.{}] is not a table in the file on disk", e.air).to_string()
            })?;
        if sub {
            table = table
                .entry("air")
                .or_insert_with(|| Item::Table(Table::new()))
                .as_table_mut()
                .ok_or_else(|| {
                    format!("[mqtt.{}.air] is not a table in the file on disk", e.air).to_string()
                })?;
        }
        advert_api::put(table, e.key, &e.value);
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
/// The two airframe slices are answered as nested objects, so an editor can render
/// `mqtt_file.meshtastic.topic_root` and `mqtt_file.meshcore.topic_root` without
/// re-deriving where each key lives.
///
/// `GET /api/config` and `/api/config/effective` answer this as `mqtt_file`, so an
/// editor can render the broker the file names without a POST.
pub(crate) fn mqtt_view(text: &str, mqtt: &Mqtt) -> Value {
    let mut out = serde_json::Map::new();
    if let Ok(doc) = text.parse::<DocumentMut>() {
        if let Some(table) = doc.as_table().get("mqtt").and_then(|i| i.as_table_like()) {
            for (key, kv) in table.iter() {
                let key = key.to_string();
                // The slices are answered below, nested; a stray non-table value
                // under those names is skipped rather than stringified.
                if matches!(key.as_str(), "meshtastic" | "meshcore") {
                    continue;
                }
                let Some(value) = kv.as_value() else {
                    continue;
                };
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
            for air in Air::ALL {
                let name = air.as_str();
                let mut slice = serde_json::Map::new();
                if let Some(Item::Table(t)) = table.get(name) {
                    for (key, kv) in t.iter() {
                        let Some(value) = kv.as_value() else {
                            continue;
                        };
                        let shown = match value {
                            Tv::String(s) => Value::String(s.value().to_string()),
                            Tv::Integer(i) => json!(i.value()),
                            Tv::Float(f) => json!(f.value()),
                            Tv::Boolean(b) => json!(b.value()),
                            other => json!(other.to_string()),
                        };
                        slice.insert(key.to_string(), shown);
                    }
                    // `topic_root` and `client_id` live one level down, in the
                    // `[mqtt.<air>.air]` sub-table (`MqttAir`); the editor answers
                    // them flat, where they read back.
                    if let Some(Item::Table(a)) = t.get("air") {
                        for key in ["topic_root", "client_id"] {
                            if let Some(Item::Value(v)) = a.get(key) {
                                slice.insert(
                                    key.to_string(),
                                    match v {
                                        Tv::String(s) => json!(s.value()),
                                        Tv::Integer(i) => json!(i.value()),
                                        Tv::Float(f) => json!(f.value()),
                                        Tv::Boolean(b) => json!(b.value()),
                                        other => json!(other.to_string()),
                                    },
                                );
                            }
                        }
                    }
                }
                // The slice answers what the file will arm, even when the file has
                // no table for it yet — the defaults are what a restart would use.
                let defaults = Mqtt::default();
                slice
                    .entry("topic_root".to_string())
                    .or_insert_with(|| Value::String(air.slice(&defaults).topic_root.clone()));
                out.insert(name.into(), Value::Object(slice));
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
/// Two rows, keyed by airframe: the bus is per airframe, and a single object for
/// "the bus" cannot answer for two sessions with two trees.
///
/// `gateway` and `example_topic` are the two fields a subscriber needs and
/// [`crate::mqtt::bus_view_off`] cannot answer on its own: the gateway fallback
/// chain reaches into `[device]` and `[nodeinfo]`, which that function does not
/// see, and a topic nobody can name is not a preview.
fn bus_effective(cfg: &Config) -> Value {
    let mqtt = &cfg.mqtt;
    let mut out = serde_json::Map::new();
    for air in Air::ALL {
        let mut row = serde_json::to_value(crate::mqtt::bus_view_off(mqtt, cfg, cfg.fabric, air))
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
        let Some(obj) = row.as_object_mut() else {
            out.insert(air.as_str().into(), row);
            continue;
        };
        // Two of this row's fields mean something different here than they do on
        // `/api/status`, because the subject has changed from *this run* to *this
        // file*: `configured` is "the file asks for a bus" (`bus_view_off` answered
        // it as "this run started a publisher thread", which a file cannot do), and
        // `connected` is false whatever the file says, because a file has no socket.
        // The `note` written below is what says so on every row.
        obj.insert("configured".into(), json!(mqtt.on()));
        obj.insert("connected".into(), json!(false));
        if air == Air::Meshtastic {
            let gateway = mqtt.gateway_id(cfg);
            obj.insert(
                "gateway".into(),
                gateway.clone().map(Value::String).unwrap_or(Value::Null),
            );
            if let (Some(broker), Some(gw)) = (
                mqtt.broker().ok().map(|b| format!("{}:{}", b.host, b.port)),
                gateway.as_deref(),
            ) {
                obj.insert("broker".into(), json!(broker));
                obj.insert(
                    "example_topic".into(),
                    json!(mqtt.envelope_topic(
                        &mqtt.root_for(&cfg.radio.name, cfg.fabric, air, cfg),
                        "0x08",
                        gw
                    )),
                );
            }
        }
        if obj.get("broker").is_none() {
            if let Ok(b) = mqtt.broker() {
                obj.insert("broker".into(), json!(format!("{}:{}", b.host, b.port)));
            }
        }
        if obj.get("example_topic").is_none() && obj.get("broker").is_some() {
            obj.insert(
                "example_topic".into(),
                json!(format!(
                    "{}/rx",
                    mqtt.root_for(&cfg.radio.name, cfg.fabric, air, cfg)
                )),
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
        obj.insert(
            "note".into(),
            json!(
                "this is the file's answer, not this run's: `configured` means the file asks \
                   for a bus, `connected` is false because a file has no socket, and `bus_now` \
                   is the row the running publisher pushed"
            ),
        );
        out.insert(air.as_str().into(), row);
    }
    Value::Object(out)
}

/// The flat error envelope the other config writers use.
fn error(status: StatusCode, msg: impl AsRef<str>) -> Response {
    advert_api::error(status, msg)
}

#[cfg(test)]
mod tests {
    //! Graded on the same three promises the channel writer's tests hold, plus
    //! the two this route adds: a password write **removes a `password_env` name
    //! the environment does not carry** (so the write it answers `restart_required`
    //! for can actually work), and **no answer byte carries the submitted value**.
    //! Every credential here is synthetic.

    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    use crate::config::Config;
    use crate::server::Shared;
    use crate::web::router;

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    /// A bench with a bus that names a variable nobody exported — the ticket's
    /// shape: `configured: true`, `connected: false`, and a password the config
    /// screen is about to set.
    const BASE: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "mqtt-api-base"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[relay]
role = "client"

[mqtt]
enabled = true
url = "mqtt://127.0.0.1:1883"
username = "meshdev"
password_env = "RR_MQTT_PW_PIN_UNSET"
qos = 1

[web]
listen = "127.0.0.1:0"
"#;

    /// The same bench on a file with a stored password already.
    const WITH_PW: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "mqtt-api-pw"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[relay]
role = "client"

[mqtt]
enabled = true
url = "mqtt://127.0.0.1:1883"
password = "already-stored"

[web]
listen = "127.0.0.1:0"
"#;

    /// A listener that leaves the host, with the default `key_edits` and a
    /// credential, so the peer gate is exercised for real.
    const WIDE: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "mqtt-api-wide"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[relay]
role = "client"

[mqtt]
enabled = true
url = "mqtt://127.0.0.1:1883"

[web]
listen = "10.0.0.1:8090"
admin_password = "fixture-password"
"#;

    fn tmp_dir() -> PathBuf {
        let preferred = PathBuf::from("/tmp/opencode");
        if preferred.is_dir() {
            preferred
        } else {
            std::env::temp_dir()
        }
    }

    /// A run that really was started from a config file, as in the channel
    /// writer's harness: `Api::new` reads `running_text` back from the file, and
    /// this route writes that file.
    struct Run {
        path: PathBuf,
    }

    impl Run {
        fn new(text: &str) -> Self {
            let path = tmp_dir().join(format!(
                "rr-mqtt-api-{}-{}.toml",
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

        fn text(&self) -> String {
            std::fs::read_to_string(&self.path).expect("read the file back")
        }
        fn bytes(&self) -> Vec<u8> {
            std::fs::read(&self.path).expect("read the file back")
        }
        fn backup(&self) -> PathBuf {
            PathBuf::from(format!("{}.bak", self.path.display()))
        }
        fn set_mode(&self, mode: u32) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(mode))
                .expect("chmod the fixture");
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.backup());
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn local() -> Option<SocketAddr> {
        Some("127.0.0.1:5000".parse().expect("loopback"))
    }
    fn remote() -> Option<SocketAddr> {
        Some("10.0.0.7:5000".parse().expect("a network peer"))
    }

    /// POST a body to the route, with the fixtures' admin credential unless
    /// asked otherwise, and with the peer the real server would attach. The
    /// third value is the **raw** body: "the password is not in the answer" is
    /// a fact about bytes, not about a parsed `Value`.
    async fn post(
        api: Arc<Api>,
        text: &str,
        peer: Option<SocketAddr>,
    ) -> (StatusCode, Value, String) {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode("admin:fixture-password");
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/api/config/mqtt")
            .header("content-type", "application/json")
            .header("authorization", format!("Basic {b64}"))
            .body(Body::from(text.to_string()))
            .expect("build the request");
        if let Some(addr) = peer {
            request.extensions_mut().insert(ConnectInfo(addr));
        }
        let res = router(api).oneshot(request).await.expect("the router");
        let status = res.status();
        let bytes = res.collect().await.expect("the body collects").to_bytes();
        let raw = String::from_utf8_lossy(&bytes).into_owned();
        (
            status,
            serde_json::from_str(&raw).unwrap_or(Value::Null),
            raw,
        )
    }

    fn warnings_of(v: &Value) -> Vec<String> {
        v["data"]["warnings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|w| w.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    // ---------------------------------------------------------------------
    // The credential write: the dead name goes with it, and the value stays.
    // ---------------------------------------------------------------------

    /// The pin test for the precedence rule. The file names a variable the
    /// environment does not carry; the body writes a password. After the write
    /// the file holds **the password and no name** — the combination that would
    /// otherwise answer `restart_required` for a credential the run never reads —
    /// the warning names both facts, and the written text resolves to exactly
    /// the submitted password with no environment set. That last assertion is
    /// the one that makes the button honest.
    #[tokio::test]
    async fn a_password_write_removes_the_dead_password_env_and_says_so() {
        assert!(
            std::env::var_os("RR_MQTT_PW_PIN_UNSET").is_none(),
            "the fixture's variable must not exist for this test to mean anything"
        );
        let run = Run::new(BASE);
        let secret = "brand-new-secret";
        let (status, v, raw) = post(
            run.api(),
            &serde_json::json!({ "password": secret }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(
            v["data"]["restart_required"], true,
            "a credential is a new run"
        );

        let written = run.text();
        assert!(
            !written.contains("password_env"),
            "the dead name must not survive the write: {written}"
        );
        assert!(
            written.contains(&format!("password = \"{secret}\"")),
            "the password must be the file's: {written}"
        );
        let warnings = warnings_of(&v);
        assert!(
            warnings.iter().any(|w| w.contains("RR_MQTT_PW_PIN_UNSET")
                && w.contains("removed")
                && w.contains("outranks")),
            "the warning names both facts: {warnings:?}"
        );

        // The answer carries no credential: not the value in `new_toml` or the
        // diff, not in the `mqtt_file` view (a presence and a length), not in a
        // warning. The file on disk is the only place the value appears.
        assert!(
            !raw.contains(secret),
            "the submitted password is in the answer: {raw}"
        );
        assert_eq!(v["data"]["mqtt_file"]["password"]["set"], true);
        assert!(v["data"]["mqtt_file"]["password_env"].is_null());

        // And the written text resolves to the submitted password: the run that
        // picks this file up connects with it, with no environment set.
        let cfg: Config = toml::from_str(&written).expect("the written file parses");
        assert_eq!(
            cfg.mqtt.resolve_password().unwrap().as_deref(),
            Some(secret)
        );
    }

    /// The write path is the one write path: a file that gains a password is
    /// tightened to `0600` and says so, as a channel key's write does.
    #[tokio::test]
    async fn a_password_write_tightens_the_file_and_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let run = Run::new(WITH_PW);
        run.set_mode(0o644);
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "password": "another-secret" }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let mode = std::fs::metadata(&run.path)
            .expect("stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "a file holding a secret is 0600");
        assert!(
            warnings_of(&v)
                .iter()
                .any(|w| w.contains("tightened the file mode")),
            "and the answer says so: {:?}",
            warnings_of(&v)
        );
    }

    // ---------------------------------------------------------------------
    // The gate: the credential is what is refused off-host, not the route.
    // ---------------------------------------------------------------------

    /// A password crossing this network in cleartext is the trade `[web]
    /// key_edits` exists to refuse: `403 not_loopback`, the SSH remedy, and the
    /// file byte-identical afterwards.
    #[tokio::test]
    async fn a_network_peer_may_not_write_a_broker_password_to_a_loopback_run() {
        let run = Run::new(WIDE);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "password": "over-the-wire" }).to_string(),
            remote(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(v["code"], "not_loopback");
        let err = v["error"].as_str().expect("a reason");
        assert!(err.contains("ssh -L"), "and the way to do it anyway: {err}");
        assert!(
            err.contains("key_edits"),
            "and the flag that would allow it: {err}"
        );
        assert_eq!(run.bytes(), before, "a refused peer writes nothing");
    }

    /// The same body from loopback is a write, and a body that carries **no
    /// secret** is not gated at all: the gate exists to keep a credential off a
    /// cleartext link, and a QoS change has none.
    #[tokio::test]
    async fn a_secret_free_write_is_not_gated_and_a_password_write_still_is() {
        let run = Run::new(WIDE);
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "qos": 0 }).to_string(),
            remote(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "a secret-free write is ungated: {v}"
        );
        assert_eq!(v["data"]["changed"], true);

        let run = Run::new(WIDE);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "password": "over-the-wire" }).to_string(),
            local(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "loopback carries the credential: {v}"
        );
        assert_eq!(v["data"]["changed"], true);
        assert!(run.text().contains("password"));
        assert_ne!(run.bytes(), before, "the loopback write landed");
    }

    // ---------------------------------------------------------------------
    // The merged credential state: fallback, refusal, and the no-op.
    // ---------------------------------------------------------------------

    /// A body that names an unset variable behind a stored password is honest:
    /// the run falls back to the file's password and says so at startup, so the
    /// write proceeds with a warning instead of a refusal.
    #[tokio::test]
    async fn naming_an_unset_variable_behind_a_stored_password_warns_and_writes() {
        let run = Run::new(WITH_PW);
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "password_env": "RR_MQTT_PW_FALLBACK_UNSET" }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        assert!(
            run.text()
                .contains("password_env = \"RR_MQTT_PW_FALLBACK_UNSET\""),
            "the name the operator asked for is what got written"
        );
        assert!(
            warnings_of(&v)
                .iter()
                .any(|w| w.contains("RR_MQTT_PW_FALLBACK_UNSET")
                    && w.contains("not in this daemon's environment")),
            "and the fallback is said: {:?}",
            warnings_of(&v)
        );
    }

    /// The same name with nothing stored is the refusal: the publisher would
    /// refuse at startup rather than connect anonymously, so the route says so
    /// and names both fixes.
    #[tokio::test]
    async fn naming_an_unset_variable_with_no_password_is_refused() {
        let run = Run::new(BASE);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "password_env": "RR_MQTT_PW_REFUSE_UNSET" }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        let err = v["error"].as_str().expect("a reason");
        assert!(err.contains("RR_MQTT_PW_REFUSE_UNSET"), "{err}");
        assert!(err.contains("Export"), "the first fix: {err}");
        assert!(err.contains("config screen"), "the second: {err}");
        assert_eq!(run.bytes(), before, "a refusal writes nothing");
    }

    /// `restart_required` is true for a real change and false for a no-op that
    /// says the file already held the value.
    #[tokio::test]
    async fn restart_required_tracks_the_write() {
        let run = Run::new(BASE);
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "url": "mqtt://127.0.0.1:1883" }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false);
        assert_eq!(v["data"]["restart_required"], false, "a no-op arms nothing");
        assert!(v["data"]["written"].is_null());
        assert_eq!(v["data"]["note"], "the file already said this");

        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "qos": 0 }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(v["data"]["restart_required"], true);
        assert!(!v["data"]["written"].is_null());
    }
}
