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
//! the shared keys (`qos`, `plaintext`, …) sit at the top. `topic_root` and
//! `client_id` without an airframe name are refused with a 400 naming the two
//! slices, rather than silently written into one of them.
//!
//! Each slice may also name **its own broker**: `url`, `username`, `password`
//! and `password_env` inside `"meshtastic"`/`"meshcore"` override `[mqtt]`'s
//! for that protocol's session alone, so one protocol can publish to a LAN
//! gateway while the other publishes elsewhere. The credential rule is
//! shadowing: a slice that holds a `password` or a `password_env` resolves its
//! credential from those two keys alone; `url` and `username` fall back field
//! by field. The table's two credential rules the slice gets too — the silent
//! dead-`password_env` removal and the unset-variable refusal — because a dead
//! name behind a new password is the same dead button whichever broker it
//! pointed at.
//!
//! ## What this route does not do
//!
//! It never touches the live publisher: the scan loop owns the runtime, so the
//! answer is `restart_required` — and a write that moved the file parks the
//! cooperative reload that gets the run there (`restart: false` stages it
//! instead). Two rows come back and they are not the same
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
//! ([`Mqtt::resolve_password`]). A password written behind a variable that is
//! **not** in this daemon's environment removes the name in the same write,
//! and says nothing: the name would keep outranking the value at every
//! startup, and a `restart_required` for a credential the run never reads is
//! the dead button with a green checkmark — but the card's own state line and
//! the file are the receipt of the removal. The fallback itself
//! ([`Mqtt::resolve_password`] using a stored password when the variable is
//! unset, and saying so at startup) is for files that already hold the
//! combination; the route does not write one.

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

/// The `[mqtt]` keys this route may move, and only these. **A broker's keys live
/// in the broker's own slice**: the top level keeps only the two switches that
/// are genuinely one decision for the whole bus (`enabled`, `plaintext`), and
/// everything that describes a *connection* — `url`, `username`, the credential,
/// QoS and the two cadences — is sent inside `"meshtastic"` or `"meshcore"`, the
/// two sessions the daemon actually opens. The old top-level spellings are still
/// read by [`crate::config::Mqtt`] as the defaults both airframes inherit (that
/// is what an existing deployment runs on), so this route refuses them by name
/// rather than writing them or ignoring them.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    #[serde(default)]
    enabled: Option<bool>,
    /// Meshtastic's slice: firmware's `msh/<region>` tree, its own broker and its
    /// own credential.
    #[serde(default)]
    meshtastic: Option<AirBody>,
    /// MeshCore's slice: this project's own JSON rows, its own broker and its own
    /// credential.
    #[serde(default)]
    meshcore: Option<AirBody>,
    /// MeshCore rows only: decoded text in the JSON rows. The Meshtastic slice's
    /// equivalent is `meshtastic.encryption` (firmware's own knob).
    #[serde(default)]
    plaintext: Option<bool>,
    /// Removed by name: the bus shape is derived from the airframe, not a key the
    /// file states. A legacy `[mqtt] format` is refused until it is deleted.
    #[serde(default)]
    format: Option<String>,
    /// Absent means: reload the run with what was just written. `false` writes
    /// the file and leaves the run alone, for a caller staging several writes.
    /// The bus is the one table where this matters twice over: the credential and
    /// the broker are read once, when the publisher thread starts, so a write the
    /// run never reloads into changes the file and nothing else.
    #[serde(default = "crate::web::config_api::reload_wanted")]
    restart: bool,
    // ── Moved into a slice, kept here to refuse them by name ──────────────────
    // A field `deny_unknown_fields` simply rejects would leave an old tab or an
    // old script with serde's field list and no remedy, so these are read and
    // refused with the key they moved to. The table still *honours* all of them.
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    username: Option<String>,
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
}

/// One airframe's slice of the body: everything about **one broker** — the
/// address it dials, the credential it dials with, the tree it writes and the
/// four tunables of that connection. This is the only place the route writes a
/// broker.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AirBody {
    /// This airframe's broker URL. Same normalization and refusals as the table's
    /// old `url`; `""` removes it and the airframe inherits `[mqtt] url`.
    #[serde(default)]
    url: Option<String>,
    /// This airframe's broker user. `""` removes it.
    #[serde(default)]
    username: Option<String>,
    /// This airframe's broker password — write-only, like the table's. `""`
    /// removes it. Naming it (or `password_env`) gives the airframe its own
    /// credential chain: the table's pair no longer reaches this session.
    #[serde(default)]
    password: Option<String>,
    /// This airframe's credential environment variable name. `""` removes it.
    #[serde(default)]
    password_env: Option<String>,
    #[serde(default)]
    topic_root: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    /// This airframe's QoS (`0` or `1`), for its session alone.
    #[serde(default)]
    qos: Option<i64>,
    /// This airframe's CONNECT keepalive, seconds.
    #[serde(default)]
    keepalive_s: Option<i64>,
    /// How often this session re-publishes its retained `status`.
    #[serde(default)]
    status_interval_s: Option<i64>,
    /// How often this session publishes `metrics`; `0` is that topic off.
    #[serde(default)]
    metrics_interval_s: Option<i64>,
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
                    "body must be JSON carrying any of \"enabled\", \"url\", \
                         \"username\", \"password\", \"password_env\", \"qos\", \
                         \"keepalive_s\", \"status_interval_s\", \"metrics_interval_s\", \
                         \"plaintext\", or the per-protocol objects \
                         \"meshtastic\"/\"meshcore\": {e}"
                ),
            )
        }
    };

    // Only a body that carries the credential is gated, and the gate is the
    // channel key's: a secret typed into a browser over a cleartext link is
    // readable by anyone on the path, and it runs before anything reads or
    // writes the file. A body with no secret stays ungated — `key_edits` exists
    // to keep a credential off a cleartext link, and a topic root has none.
    // An airframe's own `password` is the same secret as the table's, just
    // aimed at a broker of its own, so it is gated the same way.
    let carries_password = req.password.as_deref().is_some_and(|pw| !pw.is_empty())
        || req
            .meshtastic
            .as_ref()
            .and_then(|a| a.password.as_deref())
            .is_some_and(|pw| !pw.is_empty())
        || req
            .meshcore
            .as_ref()
            .and_then(|a| a.password.as_deref())
            .is_some_and(|pw| !pw.is_empty());
    if carries_password {
        if let Some(refused) =
            channels_api::peer_gate(&api, peer.map(|Extension(ci)| ci), "broker password")
        {
            return refused;
        }
    }

    let Some(path) = api.running.source.clone() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write: [mqtt] belongs in one — start the \
                 daemon from a file, or use POST /api/config/apply",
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
                "the file no longer parses ({e}): fix it by hand, or replace it with \
                     POST /api/config/apply"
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
                restarting: false,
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
    // The file moved, so the run that should be publishing this is the one that
    // has to reload — and for this table that is not a nicety: the broker, the
    // credential and the two cadences are read once, when the publisher thread
    // starts, so a write the run never reloads into leaves every card on the page
    // still saying what the bus used to be. `restart: false` is the opt-out for a
    // caller staging several writes; a fabric parks nothing, because one process
    // serves every board and stopping one drops the others.
    let restarting = config_api::park_reload(&api, true, true, req.restart);
    let note = note_after_write(&api, &cfg);
    finish(
        &api,
        &cfg,
        Finish {
            written: Some((&report.written, &report.backup)),
            restarting,
            changed: true,
            diff: &diff,
            new,
            secrets: &secrets,
            warnings,
            note: config_api::restart_note(restarting, note),
        },
    )
}

/// Everything [`finish`] needs beyond the candidate's parsed config.
struct Finish<'a> {
    /// `(written, backup)` once there is a write; `None` for a no-op.
    written: Option<(&'a str, &'a str)>,
    /// Whether a cooperative reload is parked with this answer: `false` on every
    /// path that wrote nothing, on a staged write, and on a fabric run.
    restarting: bool,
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
        restarting,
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
                "restarting": restarting,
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
    let mut publishing: Vec<(&'static str, Option<String>)> = Vec::new();
    let mut asked: Vec<&'static str> = Vec::new();
    for air in Air::ALL {
        let now = api.shared.bus(air.as_bus_air());
        if !now.configured {
            continue;
        }
        if now.connected {
            publishing.push((air.as_str(), now.broker));
        } else {
            asked.push(air.as_str());
        }
    }
    let mut note = if !publishing.is_empty() {
        // Two airframes may now dial two different brokers, and "publishes X + Y
        // to B" would be a lie about one of them: name each airframe's broker
        // when they are not all the same one.
        let one = publishing
            .iter()
            .all(|(_, b)| *b == publishing[0].1)
            .then(|| publishing[0].1.clone())
            .flatten();
        match one {
            Some(b) => format!(
                "restart to apply — this run publishes {} to {b}",
                publishing
                    .iter()
                    .map(|(air, _)| *air)
                    .collect::<Vec<_>>()
                    .join(" + ")
            ),
            None => format!(
                "restart to apply — this run publishes {}",
                publishing
                    .iter()
                    .map(|(air, b)| match b {
                        Some(b) => format!("{air} to {b}"),
                        None => (*air).to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(" + ")
            ),
        }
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
            "\"format\" is no longer a key: each airframe has one fixed shape. Delete \
                 the `format` line and restart."
                .into(),
        );
    }

    // A broker's keys are the slice's: the daemon opens two connections, so the
    // address, the credential and the four tunables go in the slice of the
    // protocol they describe. A body that names them at the top is an old tab or
    // an old script — refusing by name beats writing them into one slice by
    // guesswork, and beats a silent no-op. `[mqtt] url`/`password`/`qos`/… are
    // still read as the defaults both airframes inherit, so the file that is
    // already deployed keeps working; this route just no longer writes them.
    let mut moved: Vec<&str> = Vec::new();
    for (key, stated) in [
        ("url", req.url.is_some()),
        ("username", req.username.is_some()),
        ("password", req.password.is_some()),
        ("password_env", req.password_env.is_some()),
        ("qos", req.qos.is_some()),
        ("keepalive_s", req.keepalive_s.is_some()),
        ("status_interval_s", req.status_interval_s.is_some()),
        ("metrics_interval_s", req.metrics_interval_s.is_some()),
    ] {
        if stated {
            moved.push(key);
        }
    }
    if !moved.is_empty() {
        return Err(format!(
            "{} {} the broker's own keys, and a broker is per protocol: send {} inside \
             \"meshtastic\" or \"meshcore\" — {{\"meshtastic\": {{\"url\": …}}}} writes \
             [mqtt.meshtastic]. The file still reads [mqtt] {} as the default both protocols \
             inherit, so a one-broker config keeps running; this route no longer writes them.",
            moved
                .iter()
                .map(|k| format!("\"{k}\""))
                .collect::<Vec<_>>()
                .join(", "),
            if moved.len() == 1 { "is" } else { "are" },
            if moved.len() == 1 { "it" } else { "them" },
            if moved.len() == 1 {
                moved[0]
            } else {
                "these keys"
            },
        ));
    }

    if let Some(v) = req.enabled {
        set("enabled", Tv::from(v));
    }
    if let Some(v) = req.plaintext {
        set("plaintext", Tv::from(v));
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
    // rather than left to `validate`'s table-wide sentence. An airframe's own url
    // is a broker url too: a file that names one for MeshCore only is not "enabled
    // with nothing to connect to" — the Meshtastic session then inherits nothing
    // and answers its own row saying so, which `mqtt::start` says out loud.
    let enabled_after = req.enabled.unwrap_or_else(|| file_bool(base, "enabled"));
    // The table's own url, which this route never writes (a body naming `url` at
    // the top is refused above): the shared default a one-broker file already has.
    let url_after = file("url").is_some();
    // A slice's url, read two tables down — `file_value` takes one level.
    let file_slice_url = |air: &str| -> bool {
        base.parse::<DocumentMut>()
            .ok()
            .and_then(|doc| {
                let url = doc
                    .get("mqtt")?
                    .as_table_like()?
                    .get(air)?
                    .as_table_like()?
                    .get("url")?
                    .as_str()?;
                Some(!url.trim().is_empty())
            })
            .unwrap_or(false)
    };
    let slice_url_after = |air: &str, body: &Option<AirBody>| -> Result<bool, String> {
        match body.as_ref().and_then(|b| b.url.as_deref()) {
            // `plan_air` has already normalized and refused this same value,
            // so the error arm is for the shape the refusal above never saw.
            Some(v) => Ok(normalize_url(v)?.is_some()),
            None => Ok(file_slice_url(air)),
        }
    };
    let mt_url = slice_url_after("meshtastic", &req.meshtastic)?;
    let mc_url = slice_url_after("meshcore", &req.meshcore)?;
    if enabled_after && !url_after && !mt_url && !mc_url {
        return Err(
            "the file would be enabled with no broker url: send one inside a protocol \
             (\"meshtastic\": {\"url\": \"mqtt://127.0.0.1:1883\"}) or set \"enabled\": false"
                .into(),
        );
    }

    // The credential's dead-name rule is per broker now, so it lives in
    // `plan_air`: a password written into one protocol's slice while that slice
    // names a variable absent from this environment is a credential the run
    // would never read, and the slice's own write removes it.
    Ok((edits, air_edits, removals, warnings))
}

/// Validate one airframe's slice against the file and queue its edits.
#[allow(clippy::too_many_arguments)] // the two slices' edits, the file's text and
                                     // the warnings are shared accumulators, so
                                     // splitting them apart would split one plan.
fn plan_air(
    api: &Api,
    base: &str,
    name: &'static str,
    air: Air,
    body: &AirBody,
    air_edits: &mut Vec<AirEdit>,
    removals: &mut BTreeSet<&'static str>,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    // `base` is the file's text: the edits go through `air_edits`, but the
    // credential rules below read what the file already holds for *this*
    // airframe, because the merged answer is what an operator needs to hear.
    // (A nested read — `file_value` takes one table level, and the slice's keys
    // are two down from the document root.)
    let file_value_in = |key: &str| -> Option<String> {
        let doc = base.parse::<DocumentMut>().ok()?;
        doc.get("mqtt")?
            .as_table_like()?
            .get(name)?
            .as_table_like()?
            .get(key)?
            .as_str()
            .map(str::to_string)
    };
    let file_pw = file_value_in("password");
    let file_env = file_value_in("password_env");
    let mut set = |key: &'static str, value: Tv| {
        air_edits.push(AirEdit {
            air: name,
            key,
            value,
        });
    };

    // The broker this airframe dials, when it dials one of its own. Same
    // normalization and refusals as the table's `url`: a bare `host` becomes
    // `mqtt://host:1883`, TLS and credentials-in-the-authority are refused,
    // and `""` removes the key so the airframe inherits `[mqtt] url`.
    if let Some(url) = body.url.as_deref() {
        match normalize_url(url)? {
            Some(u) => set("url", Tv::from(u)),
            None => {
                removals_air(removals, name, "url");
            }
        }
    }
    if let Some(username) = body.username.as_deref() {
        let username = username.trim();
        if username.is_empty() {
            removals_air(removals, name, "username");
        } else {
            set("username", Tv::from(username.to_string()));
        }
    }
    if let Some(pw) = body.password.as_deref() {
        if pw.is_empty() {
            removals_air(removals, name, "password");
        } else {
            set("password", Tv::from(pw.to_string()));
        }
    }
    if let Some(env) = body.password_env.as_deref() {
        // A variable *name*, not a secret — the same exemption the table's
        // `password_env` gets, for the same reason (fact 42 prints the name).
        let env = env.trim();
        if env.is_empty() {
            removals_air(removals, name, "password_env");
        } else if !is_env_name(env) {
            return Err(format!(
                "[mqtt.{name}] password_env names an environment variable, so it must be a \
                 shell name: `{env}` is not one"
            ));
        } else {
            set("password_env", Tv::from(env.to_string()));
        }
    }

    // The four tunables of **this** connection. They live in the slice because
    // each airframe is its own socket: QoS is carried by every publish of one
    // session, `keepalive_s` is that CONNECT's field, and the two cadences are
    // that session's timers. A slice that states none of them inherits `[mqtt]`'s
    // — which is what a one-broker file has always meant.
    if let Some(qos) = body.qos {
        if !(0..=1).contains(&qos) {
            return Err(format!(
                "[mqtt.{name}] qos must be 0 or 1; {qos} asks for a receipt this \
                     client cannot act on"
            ));
        }
        set("qos", Tv::from(qos));
    }
    if let Some(v) = body.keepalive_s {
        if !(0..=u16::MAX as i64).contains(&v) {
            return Err(format!(
                "[mqtt.{name}] keepalive_s must be 0…{} (the CONNECT field is 16 bits)",
                u16::MAX
            ));
        }
        set("keepalive_s", Tv::from(v));
    }
    if let Some(v) = body.status_interval_s {
        if v < 1 {
            return Err(format!(
                "[mqtt.{name}] status_interval_s must be > 0: that topic is retained, \
                     so it is refreshed on a timer (30 s default)"
            ));
        }
        set("status_interval_s", Tv::from(v));
    }
    if let Some(v) = body.metrics_interval_s {
        if v < 0 {
            return Err(format!(
                "[mqtt.{name}] metrics_interval_s is seconds and cannot be negative"
            ));
        }
        set("metrics_interval_s", Tv::from(v));
    }

    // This airframe's credential chain, merged with the file's. The one rule
    // it shares with the table's chain is the removal: a password written in
    // this body behind a slice `password_env` whose variable is **not** in this
    // daemon's environment — the name outranks the value at every startup, so
    // leaving it would answer `restart_required` for a credential the run never
    // reads. The route removes the dead name in the same write and says nothing,
    // as the table's does: the card's own state line and the file are the
    // receipt. A body that sets or removes the name itself is the operator's own
    // decision and is not touched here.
    let pw_written = body.password.as_deref().is_some_and(|pw| !pw.is_empty());
    if pw_written && body.password_env.is_none() {
        if let Some(env) = &file_env {
            if std::env::var_os(env).is_none() {
                removals_air(removals, name, "password_env");
            }
        }
    }
    // The one merged shape that is refused rather than written, per airframe:
    // the body names a variable that is not in this daemon's environment and
    // the slice stores no password, so the publisher would refuse at startup
    // rather than connect anonymously. Only when this body is what named the
    // variable, and only when the slice holds a chain of its own — an
    // all-absent slice resolves the table's chain, which `plan` refuses there.
    let env_after = match body.password_env.as_deref() {
        Some(v) if !v.trim().is_empty() => Some(v.trim().to_string()),
        // `""` removes the name — the operator's own decision, so nothing
        // below re-adds or refuses it.
        Some(_) => None,
        None => file_env,
    };
    let pw_after = match body.password.as_deref() {
        Some(v) if !v.is_empty() => Some(v.to_string()),
        Some(_) => None,
        None => file_pw,
    };
    if let Some(env) = &env_after {
        if std::env::var_os(env).is_none()
            && pw_after.is_none()
            && body
                .password_env
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty())
        {
            return Err(format!(
                "[mqtt.{name}] password_env = {env:?} is unset and [mqtt.{name}] holds \
                     no password: export {env} before the restart, or set the broker \
                     password on the config screen."
            ));
        }
    }

    if let Some(root) = body.topic_root.as_deref() {
        let root = root.trim().trim_matches('/');
        if root.is_empty() {
            removals_air(removals, name, "topic_root");
        } else {
            check_root(root)?;
            set("topic_root", Tv::from(root.to_string()));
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
                    "this config has {} radios and `[mqtt.{name}] client_id` is shared \
                         by all: the publisher appends `-{radio}`, because MQTT-3.1.4-2 \
                         makes a broker drop a duplicate identifier",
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
        }
        if let Some(id) = body.gateway_id.as_deref() {
            let Some(node) = node_id_form(id) else {
                return Err(format!(
                    "[mqtt.meshtastic] gateway_id is the node that received these \
                         frames — the last level of every `2/e/` topic. {id:?} is not a \
                         node number (`!f00d1a2b`, `f00d1a2b` or `0xf00d1a2b`)."
                ));
            };
            set("gateway_id", Tv::from(node));
        }
    } else if body.encryption.is_some() || body.gateway_id.is_some() {
        return Err(
            "[mqtt.meshcore] has no `encryption` or `gateway_id`: MeshCore rows are \
                 this project's JSON, and a MeshCore frame has no firmware `2/e/` topic."
                .into(),
        );
    }

    Ok(())
}

/// Removals are keyed by the full dotted path, so two airframes can each drop a
/// `client_id` without one erasing the other's.
fn removals_air(removals: &mut BTreeSet<&'static str>, air: &'static str, key: &'static str) {
    match (air, key) {
        ("meshtastic", "url") => removals.insert("mqtt.meshtastic.url"),
        ("meshtastic", "username") => removals.insert("mqtt.meshtastic.username"),
        ("meshtastic", "password") => removals.insert("mqtt.meshtastic.password"),
        ("meshtastic", "password_env") => removals.insert("mqtt.meshtastic.password_env"),
        ("meshtastic", "topic_root") => removals.insert("mqtt.meshtastic.air.topic_root"),
        ("meshtastic", "client_id") => removals.insert("mqtt.meshtastic.air.client_id"),
        ("meshtastic", "encryption") => removals.insert("mqtt.meshtastic.encryption"),
        ("meshtastic", "gateway_id") => removals.insert("mqtt.meshtastic.gateway_id"),
        ("meshcore", "url") => removals.insert("mqtt.meshcore.url"),
        ("meshcore", "username") => removals.insert("mqtt.meshcore.username"),
        ("meshcore", "password") => removals.insert("mqtt.meshcore.password"),
        ("meshcore", "password_env") => removals.insert("mqtt.meshcore.password_env"),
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
            "a published topic may not contain a wildcard (+ or #): the root is the \
                 first level of every topic this run publishes"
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
                "`{input}` names TLS and this build has none — falling back to \
                     cleartext would put the broker credential on the wire. Use a LAN \
                     broker or an SSH tunnel"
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
                 `password_env` are the keys that hold one, and a url with `user:pw@` ends \
                 up in logs"
                .into(),
        );
    }
    let (host, port) = split_host_port(rest);
    if !legal_host(&host) {
        return Err(format!(
            "`{host}` is not a host this publisher can dial: an IP literal or a \
                 DNS-style name, not a leftover port"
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
/// Two keys are not answered as text — **at the table's level and inside each
/// airframe's slice alike**. `password` is answered as `{set, len}` — the fact
/// that a credential exists and how big it is, never the value — because no
/// endpoint here serves secrets. `url` goes through the same parse (and the
/// same userinfo-stripping helper the run log uses), so neither the table's nor
/// a slice's url can print a password into a browser: a url that cannot be
/// parsed is answered as `{unparseable: true}`, the shape a credential-in-the-
/// authority url lands in.
///
/// The two airframe slices are answered as nested objects, so an editor can
/// render `mqtt_file.meshtastic.topic_root` and `mqtt_file.meshcore.url`
/// without re-deriving where each key lives. A slice's `url` is answered only
/// when the slice **names its own** broker: absent means the airframe inherits
/// `[mqtt] url`, which the editor shows as the shared broker it is.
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
                        let key = key.to_string();
                        // The slice's own credential: presence and length,
                        // never the value — the same rule the table's follows.
                        if key.eq_ignore_ascii_case("password") {
                            continue;
                        }
                        // The slice's own broker, parsed through the same
                        // helper the run dials with. Absent is the answer for
                        // a slice that names none: it inherits `[mqtt] url`.
                        if key.eq_ignore_ascii_case("url") {
                            match mqtt.own_broker(air) {
                                Ok(b) => {
                                    slice.insert(
                                        key,
                                        json!(format!("mqtt://{}:{}", b.host, b.port)),
                                    );
                                }
                                Err(_) => {
                                    slice.insert(key, json!({ "unparseable": true }));
                                }
                            }
                            continue;
                        }
                        let shown = match value {
                            Tv::String(s) => Value::String(s.value().to_string()),
                            Tv::Integer(i) => json!(i.value()),
                            Tv::Float(f) => json!(f.value()),
                            Tv::Boolean(b) => json!(b.value()),
                            other => json!(other.to_string()),
                        };
                        slice.insert(key, shown);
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
                // The stored credential's presence and length, per airframe —
                // `null` for the one the file does not hold, which is also the
                // answer for a slice that inherits the table's.
                slice.insert(
                    "password".into(),
                    match mqtt.air_password(air) {
                        Some(pw) => {
                            let mut m = serde_json::Map::new();
                            m.insert("set".into(), json!(true));
                            m.insert("len".into(), json!(pw.len()));
                            Value::Object(m)
                        }
                        None => Value::Null,
                    },
                );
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
pub(crate) fn bus_effective(cfg: &Config) -> Value {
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
        // This airframe's own four tunables, resolved — the same numbers its
        // session will use, which is what the editor seeds its Advanced row from.
        // `qos` already rides the row from `bus_view_off`.
        obj.insert("keepalive_s".into(), json!(mqtt.keepalive_s_for(air)));
        obj.insert(
            "status_interval_s".into(),
            json!(mqtt.status_interval_s_for(air)),
        );
        obj.insert(
            "metrics_interval_s".into(),
            json!(mqtt.metrics_interval_s_for(air)),
        );
        if air == Air::Meshtastic {
            let gateway = mqtt.gateway_id(cfg);
            obj.insert(
                "gateway".into(),
                gateway.clone().map(Value::String).unwrap_or(Value::Null),
            );
            if let (Some(broker), Some(gw)) = (
                mqtt.broker_for(air)
                    .ok()
                    .map(|b| format!("{}:{}", b.host, b.port)),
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
            if let Ok(b) = mqtt.broker_for(air) {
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
                "this is the file's answer, not this run's: `connected` is false \
                     because a file has no socket; `bus_now` is the row the running \
                     publisher pushed"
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
username = "meshpub"
qos = 1

[mqtt.meshtastic]
password_env = "RR_MQTT_PW_PIN_UNSET"

[mqtt.meshcore]
client_id = "rr-fixture"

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

    /// POST a body to the route with `"restart": false` filled in when the test
    /// did not name it, so it keeps grading the write it was already grading.
    ///
    /// Production defaults `restart` to true — a write that moved the file parks
    /// the daemon's own reload — which would turn every `note` these tests assert
    /// into the single word `restarting` and park a request none of them intends
    /// to take. [`post_now`] sends the body verbatim, and that is how the
    /// production default is graded. A body that is not a JSON object is passed
    /// through untouched: a refusal test is asserting the route's own 400, and
    /// the helper must not answer for it.
    async fn post(
        api: Arc<Api>,
        text: &str,
        peer: Option<SocketAddr>,
    ) -> (StatusCode, Value, String) {
        let staged = serde_json::from_str::<Value>(text)
            .ok()
            .filter(|v| v.is_object())
            .map(|mut v| {
                v.as_object_mut()
                    .unwrap()
                    .entry("restart".to_string())
                    .or_insert_with(|| json!(false));
                v.to_string()
            });
        post_now(api, staged.as_deref().unwrap_or(text), peer).await
    }

    /// POST a body exactly as written. `restart` absent therefore means what it
    /// means for a real caller: the daemon reloads the run with this write. The
    /// third value is the **raw** body: "the password is not in the answer" is a
    /// fact about bytes, not about a parsed `Value`.
    async fn post_now(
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
    // The credential write: one protocol's own, the dead name goes with it,
    // and the value stays out of every answer.
    // ---------------------------------------------------------------------

    /// The pin test for the per-broker credential. The file names a variable the
    /// environment does not carry in **Meshtastic's slice**; the body writes a
    /// password into that same slice. After the write the file holds **the
    /// password and no name** — the combination that would otherwise answer
    /// `restart_required` for a credential the run never reads — and the written
    /// text resolves to exactly the submitted password for that airframe with no
    /// environment set. That last assertion is the one that makes the button
    /// honest. The write says nothing about the removal: the card's own state
    /// line and the file are the receipt.
    #[tokio::test]
    async fn a_password_write_removes_the_dead_password_env() {
        assert!(
            std::env::var_os("RR_MQTT_PW_PIN_UNSET").is_none(),
            "the fixture's variable must not exist for this test to mean anything"
        );
        let run = Run::new(BASE);
        let secret = "brand-new-secret";
        let (status, v, raw) = post(
            run.api(),
            &serde_json::json!({ "meshtastic": { "password": secret } }).to_string(),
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
        assert!(
            written.contains("[mqtt.meshtastic]"),
            "and it must be in the protocol that asked for it: {written}"
        );

        // The answer carries no credential: not the value in `new_toml` or the
        // diff, not in the `mqtt_file` view (a presence and a length), not in a
        // warning. The file on disk is the only place the value appears.
        assert!(
            !raw.contains(secret),
            "the submitted password is in the answer: {raw}"
        );
        assert_eq!(
            v["data"]["mqtt_file"]["meshtastic"]["password"]["set"],
            true
        );
        assert!(v["data"]["mqtt_file"]["meshtastic"]["password_env"].is_null());
        assert!(
            v["data"]["mqtt_file"]["password"].is_null(),
            "the shared table gained no password from a per-protocol write"
        );

        // And the written text resolves to the submitted password for the airframe
        // that was written, and for no other: the run that picks this file up
        // connects with it, with no environment set.
        let cfg: Config = toml::from_str(&written).expect("the written file parses");
        assert_eq!(
            cfg.mqtt
                .resolve_password_for(Air::Meshtastic)
                .unwrap()
                .as_deref(),
            Some(secret)
        );
        assert_eq!(
            cfg.mqtt.resolve_password_for(Air::Meshcore).unwrap(),
            None,
            "MeshCore keeps the shared chain, which stores nothing here"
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
            &serde_json::json!({ "meshcore": { "password": "another-secret" } }).to_string(),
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
    /// file byte-identical afterwards — for a protocol's slice exactly as for the
    /// table it used to live in.
    #[tokio::test]
    async fn a_network_peer_may_not_write_a_broker_password_to_a_loopback_run() {
        let run = Run::new(WIDE);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "meshcore": { "password": "over-the-wire" } }).to_string(),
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
            &serde_json::json!({ "meshtastic": { "qos": 0 } }).to_string(),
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
            &serde_json::json!({ "meshtastic": { "password": "over-the-wire" } }).to_string(),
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

    /// A protocol naming an unset variable **behind a password that protocol
    /// already stores** is honest: the credential resolution falls back to the
    /// stored password, so the write proceeds instead of being refused — and says
    /// nothing about it.
    #[tokio::test]
    async fn naming_an_unset_variable_behind_a_stored_password_writes() {
        const SLICE_PW: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "mqtt-api-slice-pw"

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

[mqtt.meshtastic]
password = "slice-stored"

[web]
listen = "127.0.0.1:0"
"#;
        assert!(
            std::env::var_os("RR_MQTT_PW_FALLBACK_UNSET").is_none(),
            "the fixture's variable must not exist for this test to mean anything"
        );
        let run = Run::new(SLICE_PW);
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "meshtastic": { "password_env": "RR_MQTT_PW_FALLBACK_UNSET" } })
                .to_string(),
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
            !warnings_of(&v)
                .iter()
                .any(|w| w.contains("RR_MQTT_PW_FALLBACK_UNSET")),
            "the write says nothing about the fallback: {:?}",
            warnings_of(&v)
        );
        // And it is the slice's own pair that resolves: the variable is unset, so
        // this airframe dials with the password beside it.
        let cfg: Config = crate::config::load(&run.path).expect("the file loads");
        assert_eq!(
            cfg.mqtt
                .resolve_password_for(Air::Meshtastic)
                .unwrap()
                .as_deref(),
            Some("slice-stored")
        );
    }

    /// The same name in a protocol that stores **no** password of its own is the
    /// refusal: a slice that holds a credential chain of its own does not inherit
    /// the table's, so the publisher would refuse at startup rather than connect
    /// anonymously. The route says so and names both fixes.
    #[tokio::test]
    async fn naming_an_unset_variable_with_no_password_is_refused() {
        let run = Run::new(BASE);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "meshcore": { "password_env": "RR_MQTT_PW_REFUSE_UNSET" } })
                .to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        let err = v["error"].as_str().expect("a reason");
        assert!(err.contains("RR_MQTT_PW_REFUSE_UNSET"), "{err}");
        assert!(err.contains("export"), "the first fix: {err}");
        assert!(err.contains("config screen"), "the second: {err}");
        assert_eq!(run.bytes(), before, "a refusal writes nothing");
    }

    /// `restart_required` is true for a real change and false for a no-op that
    /// says the file already held the value — the same body posted twice.
    #[tokio::test]
    async fn restart_required_tracks_the_write() {
        let run = Run::new(BASE);
        let body = serde_json::json!({ "meshcore": { "url": "mqtt://127.0.0.1:1884" } });
        let (status, v, _) = post(run.api(), &body.to_string(), local()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(v["data"]["restart_required"], true);
        assert!(!v["data"]["written"].is_null());

        let (status, v, _) = post(run.api(), &body.to_string(), local()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false);
        assert_eq!(v["data"]["restart_required"], false, "a no-op arms nothing");
        assert!(v["data"]["written"].is_null());
        assert_eq!(v["data"]["note"], "the file already said this");

        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "meshcore": { "qos": 0 } }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(v["data"]["restart_required"], true);
        assert!(!v["data"]["written"].is_null());
    }

    /// **A broker is per protocol**, and the route holds that line: a body that
    /// names a broker key at the top level is refused with the per-protocol key it
    /// moved to, and the file is not touched. The keys stay readable and honoured
    /// in the file (they are what both protocols inherit), so the refusal is the
    /// only place the rule can be taught.
    #[tokio::test]
    async fn a_top_level_broker_key_is_refused_with_the_protocol_it_moved_to() {
        for (key, moved) in [
            ("url", "meshtastic"),
            ("username", "meshtastic"),
            ("password", "meshcore"),
            ("password_env", "meshcore"),
            ("qos", "meshtastic"),
            ("keepalive_s", "meshcore"),
            ("status_interval_s", "meshtastic"),
            ("metrics_interval_s", "meshcore"),
        ] {
            let run = Run::new(BASE);
            let before = run.bytes();
            let body = serde_json::json!({ key: "anything" });
            let (status, v, _) = post(run.api(), &body.to_string(), local()).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "a top-level `{key}` must not be accepted: {v}"
            );
            let err = v["error"].as_str().expect("a reason");
            assert!(err.contains(key), "the refusal names the key: {err}");
            assert!(
                err.contains(moved) || err.contains("\"meshtastic\""),
                "and where it goes instead: {err}"
            );
            assert_eq!(run.bytes(), before, "a refusal writes nothing");
        }
    }

    /// A protocol's own connection tunables are validated and written into its
    /// slice, and `effective` answers them for **that** protocol only: two
    /// sessions, two QoS levels, two sets of timers.
    #[tokio::test]
    async fn a_protocol_writes_its_own_connection_tunables() {
        let run = Run::new(BASE);
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({
                "meshtastic": { "qos": 0, "keepalive_s": 30, "status_interval_s": 45 },
                "meshcore": { "qos": 1, "metrics_interval_s": 0 }
            })
            .to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        let written = run.text();
        assert!(written.contains("[mqtt.meshtastic]"), "{written}");
        assert!(
            written.contains("qos = 0"),
            "Meshtastic's own QoS: {written}"
        );

        let cfg: Config = crate::config::load(&run.path).expect("the file loads");
        assert_eq!(cfg.mqtt.qos_for(Air::Meshtastic), 0);
        assert_eq!(
            cfg.mqtt.qos_for(Air::Meshcore),
            1,
            "the other session keeps its own"
        );
        assert_eq!(cfg.mqtt.keepalive_s_for(Air::Meshtastic), 30);
        assert_eq!(cfg.mqtt.status_interval_s_for(Air::Meshtastic), 45);
        assert_eq!(cfg.mqtt.metrics_interval_s_for(Air::Meshcore), 0);
        // MeshCore stated no QoS of its own before this write and one now, so
        // both are explicit; the table's `qos = 1` is what an unstated slice
        // still inherits.
        let eff = &v["data"]["effective"];
        assert_eq!(eff["meshtastic"]["qos"], 0);
        assert_eq!(eff["meshtastic"]["keepalive_s"], 30);
        assert_eq!(eff["meshcore"]["metrics_interval_s"], 0);

        // And the refusals, each naming the key where it now lives.
        for (body, needle) in [
            (
                serde_json::json!({ "meshtastic": { "qos": 2 } }),
                "[mqtt.meshtastic] qos",
            ),
            (
                serde_json::json!({ "meshcore": { "keepalive_s": 70000 } }),
                "[mqtt.meshcore] keepalive_s",
            ),
            (
                serde_json::json!({ "meshtastic": { "status_interval_s": 0 } }),
                "[mqtt.meshtastic] status_interval_s",
            ),
        ] {
            let before = run.bytes();
            let (status, v, _) = post(run.api(), &body.to_string(), local()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body} → {v}");
            assert!(
                v["error"].as_str().expect("a reason").contains(needle),
                "the refusal names the slice's key: {}",
                v["error"]
            );
            assert_eq!(run.bytes(), before, "{body} writes nothing");
        }
    }

    // ---------------------------------------------------------------------
    // The per-airframe broker: a slice names its own, and the file's two
    // credential rules (the dead-name removal, the unset refusal) the table's
    // gets, the slice's gets too.
    // ---------------------------------------------------------------------

    /// A slice's own url is written where the slice reads it, answered back
    /// parsed (never raw), and the file's `enabled` is not refused for lacking
    /// a table url when a slice names one. Removing it (`""`) puts the airframe
    /// back on the shared broker.
    #[tokio::test]
    async fn a_slice_names_its_own_broker_and_gives_it_back() {
        let run = Run::new(WITH_PW);
        let (status, v, raw) = post(
            run.api(),
            &serde_json::json!({ "meshcore": { "url": "mc-broker" } }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let written = run.text();
        assert!(
            written.contains("url = \"mqtt://mc-broker:1883\""),
            "the bare host is normalised into the slice's table: {written}"
        );
        // The editor's half answers the slice's own broker, parsed — and the
        // run's two previews answer the broker each session would dial.
        assert_eq!(
            v["data"]["mqtt_file"]["meshcore"]["url"],
            "mqtt://mc-broker:1883"
        );
        assert_eq!(
            v["data"]["effective"]["meshcore"]["broker"],
            "mc-broker:1883"
        );
        assert_eq!(
            v["data"]["effective"]["meshtastic"]["broker"], "127.0.0.1:1883",
            "the table's url still answers for Meshtastic"
        );
        // A url with no credential in it crosses no secret: the stored password
        // is not in the answer, and the slice's own (absent) password is a
        // presence-and-length shape, never a value.
        assert!(
            !raw.contains("already-stored"),
            "the answer carries the file's password: {raw}"
        );
        assert!(v["data"]["mqtt_file"]["meshcore"]["password"].is_null());

        // `""` removes it: the airframe inherits the shared broker again.
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "meshcore": { "url": "" } }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(
            !run.text().contains("mc-broker"),
            "the slice's url is gone: {}",
            run.text()
        );
        assert_eq!(
            v["data"]["effective"]["meshcore"]["broker"], "127.0.0.1:1883",
            "and the airframe falls back to the table's broker"
        );
    }

    /// A slice's credential is gated like the table's, written where the slice
    /// reads it, never answered — and a slice `password_env` nobody exported
    /// goes with the password that outranks it, in the same write.
    #[tokio::test]
    async fn a_slice_password_is_gated_write_only_and_drops_its_dead_env() {
        // The gate first: a network peer may not write a broker password for
        // any airframe, and a refused write leaves the file alone.
        let run = Run::new(BASE);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "meshcore": { "password": "over-the-wire" } }).to_string(),
            remote(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(v["code"], "not_loopback");
        assert_eq!(run.bytes(), before, "a refused peer writes nothing");

        // The write, on a file whose slice names a variable nobody exported.
        const DEAD_ENV: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "mqtt-api-slice-env"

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

[mqtt.meshcore]
url = "mqtt://127.0.0.1:1884"
password_env = "RR_MQTT_SLICE_ENV_UNSET"

[web]
listen = "127.0.0.1:0"
"#;
        assert!(
            std::env::var_os("RR_MQTT_SLICE_ENV_UNSET").is_none(),
            "the fixture's variable must not exist for this test to mean anything"
        );
        let run = Run::new(DEAD_ENV);
        let secret = "slice-secret-value";
        let (status, v, raw) = post(
            run.api(),
            &serde_json::json!({ "meshcore": { "password": secret } }).to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let written = run.text();
        assert!(
            !written.contains("RR_MQTT_SLICE_ENV_UNSET"),
            "the dead slice name must not survive the write: {written}"
        );
        assert!(
            written.contains(&format!("password = \"{secret}\"")),
            "the password is the slice's: {written}"
        );
        assert!(
            !raw.contains(secret),
            "the answer carries no credential: {raw}"
        );
        assert_eq!(v["data"]["mqtt_file"]["meshcore"]["password"]["set"], true);
        // And the written file resolves to it: MeshCore connects with the
        // slice's password, Meshtastic with the table's (anonymous here — the
        // slice's chain does not leak into the other airframe).
        let cfg: Config = toml::from_str(&written).expect("the written file parses");
        assert_eq!(
            cfg.mqtt
                .resolve_password_for(Air::Meshcore)
                .unwrap()
                .as_deref(),
            Some(secret)
        );
        assert_eq!(
            cfg.mqtt.resolve_password_for(Air::Meshtastic).unwrap(),
            None,
            "the table's chain is untouched: anonymous for Meshtastic"
        );
    }

    /// The slice's unset-variable refusal: a body that names a variable this
    /// daemon does not carry, on a slice that stores no password, is refused —
    /// the publisher would refuse at startup rather than connect anonymously,
    /// and the route says so with the slice's key named.
    #[tokio::test]
    async fn a_slice_password_env_with_no_slice_password_is_refused() {
        let run = Run::new(BASE);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &serde_json::json!({ "meshcore": { "password_env": "RR_MQTT_SLICE_REFUSE_UNSET" } })
                .to_string(),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        let err = v["error"].as_str().expect("a reason");
        assert!(
            err.contains("[mqtt.meshcore]") && err.contains("RR_MQTT_SLICE_REFUSE_UNSET"),
            "the refusal names the slice's keys: {err}"
        );
        assert!(err.contains("export"), "the first fix: {err}");
        assert_eq!(run.bytes(), before, "a refusal writes nothing");
    }

    // ---------------------------------------------------------------------
    // A write that moved the file reloads the run.
    //
    // This table needs it more than most: the broker, the credential and the two
    // cadences are read once, when the publisher thread starts, so a write the run
    // never reloads into leaves every card on the page still describing what the
    // bus used to be. The route still touches no thread — it parks the request and
    // the scan loop acts on it at its own exit.
    // ---------------------------------------------------------------------

    /// The default is the point of the change: `restart` absent means reload, and
    /// the answer says it in the field a page watches plus the one word the note
    /// collapses to. The credential itself is not re-asserted here — the tests
    /// above pin what lands in the file — this one pins that the run is told to
    /// come back and read it.
    #[tokio::test]
    async fn a_bus_write_reloads_the_run_without_being_asked() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();

        // The body a current page sends: a broker is a protocol's own, so the url
        // rides its slice. What this test is about is not which key moved — the
        // tests above pin that — but that the write is also the reload.
        let (status, v, _) = post_now(
            api.clone(),
            r#"{"meshcore":{"url":"mqtt://10.0.0.9:1883"}}"#,
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true, "{d}");
        assert_eq!(d["restarting"], true, "{d}");
        assert_eq!(d["note"], "restarting", "{d}");
        assert_eq!(d["restart_required"], true, "still not armed: {d}");
        let written = run.text();
        assert!(written.contains("10.0.0.9"), "the write landed: {written}");
        assert_ne!(written, before);
        assert_eq!(
            api.shared.take_restart(),
            Some(crate::restart::Target::Same),
            "the loop is what reloads, and it was asked"
        );
    }

    /// The opt-out: the same write, the file still moves, and nothing is parked —
    /// the shape a caller staging several writes behind one reload needs. The
    /// route's own clause survives, because with no reload parked it is the whole
    /// answer to "how does this take effect".
    #[tokio::test]
    async fn a_staged_bus_write_writes_the_file_and_leaves_the_run_alone() {
        let run = Run::new(BASE);
        let api = run.api();

        let (status, v, _) = post(
            api.clone(),
            r#"{"meshcore":{"url":"mqtt://10.0.0.9:1883"}}"#,
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true, "{d}");
        assert_eq!(d["restarting"], false, "{d}");
        assert_ne!(
            d["note"], "restarting",
            "the route keeps its own clause when nothing is parked: {d}"
        );
        assert!(run.text().contains("10.0.0.9"), "the write landed");
        assert_eq!(api.shared.take_restart(), None, "staged, not parked");
    }

    /// The no-op costs nothing. The bus is the table where this matters most,
    /// because a publisher restart is a DISCONNECT and a CONNECT on somebody else's
    /// broker — so a button pressed twice must not buy either.
    #[tokio::test]
    async fn a_bus_write_that_changed_nothing_parks_no_restart() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.bytes();

        // `BASE` already says `enabled = true`, so this body restates the file.
        // Graded with the default `restart` in force: a no-op must not reload even
        // by accident, whatever the caller asked for.
        let (status, v, _) = post_now(api.clone(), r#"{"enabled":true}"#, local()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], false, "{d}");
        assert_eq!(d["written"], Value::Null, "{d}");
        assert_eq!(d["restarting"], false, "{d}");
        assert_eq!(run.bytes(), before, "untouched");
        assert_eq!(api.shared.take_restart(), None, "a no-op never reloads");
    }
}
