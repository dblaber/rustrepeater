//! The slots endpoints: the scan plan as editable drafts, and what applying a
//! set of them would do to the config file.
//!
//! One rule from [`super::config_api`] carries over unchanged: **this module
//! never writes the file.** A draft is spliced into the config's text, validated
//! and diffed; the answer is the candidate TOML and the diff. Writing belongs to
//! `POST /api/config/apply`, which owns the `.bak`, the file mode and the
//! `restart_required` answer — a second writer would be a second set of those
//! rules to keep in sync.
//!
//! The rewrite is *surgical*, not a re-serialisation. `GET /api/config` explains
//! why a round-trip through serde is a lie (it drops comments, and the redaction
//! drops keys): only the contiguous `[slot]`/`[[slots]]` region is replaced here,
//! and everything above and below it stays byte for byte. Inside the region each
//! block is rebuilt from the canonical key set, but a key whose value did not move
//! keeps the text the file used for it — which is what makes "send the plan back
//! untouched" a no-op instead of a diff full of `906_875_000` becoming
//! `906875000`. A comment between two `[[slots]]` blocks is dropped, honestly, in
//! the diff, among the lines the request asked for.
//!
//! A region that is not contiguous (a `[relay]` between two slot blocks) is
//! refused rather than flattened, because the only alternative is swallowing
//! somebody else's table.
//!
//! **The base is the file on disk, not the config this run armed from.** `apply`
//! writes the file and never reloads the loop, so after an apply the two disagree
//! until someone restarts; reading or rewriting the startup text at that point
//! would show a plan that has already been replaced and then put it back over the
//! new file. Both handlers therefore read the file (`disk_text`), diff against it,
//! and answer `matches_running` the way `GET /api/config` does — `false` means a
//! restart is pending, not that this endpoint is broken. A file that no longer
//! parses falls back to the running plan with a note naming the error, because the
//! run that cannot start is exactly the run someone opens this page for.

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use super::config_api::{check, park_reload, reload_wanted, restart_note, summary, write_toml};
use super::Api;
use crate::config::{identity_label, identity_protocol, Config, Slot, DWELL_FRAME_BYTES};

/// The airframes a slot can speak — the two `Config::validate` accepts.
const PROTOCOLS: [&str; 2] = ["meshtastic", "meshcore"];
/// The LDRO policies the config layer understands. It *tolerates* a typo (an
/// `eprintln` and auto behaviour), so this list is what turns `ldro = "yes"` into
/// an error here instead of a silent auto in someone's file. There is no `never`:
/// `Slot::ldro()` implements exactly these three, and `off` is the way to say it.
const LDRO: [&str; 3] = ["auto", "on", "off"];

/// The identity entities a slot picker may offer, derived from the file so the
/// UI never copies a list the validator enforces separately. Each row carries
/// the entity `id` (what a slot references), its `kind`, a human `label` (the
/// entity's name falling back to the kind label), the airframe that has to
/// carry it, and whether it is enabled.
fn identity_options(cfg: &Config) -> Value {
    Value::Array(
        cfg.identity_entities()
            .iter()
            .map(|e| {
                let label = match e.kind.as_str() {
                    "mc_advertise" => e.name.clone().unwrap_or_else(|| {
                        identity_label("mc_advertise")
                            .unwrap_or("MeshCore advert")
                            .to_string()
                    }),
                    "nodeinfo" => e
                        .long_name
                        .clone()
                        .or_else(|| e.short_name.clone())
                        .unwrap_or_else(|| {
                            identity_label("nodeinfo")
                                .unwrap_or("Meshtastic nodeinfo")
                                .to_string()
                        }),
                    _ => identity_label(&e.kind).unwrap_or(&e.kind).to_string(),
                };
                json!({
                    "id": e.id,
                    "value": e.id,
                    "kind": e.kind,
                    "label": label,
                    "protocol": identity_protocol(&e.kind).unwrap_or(""),
                    "enabled": e.enabled,
                })
            })
            .collect(),
    )
}

/// One slot as the editor holds it: exactly the keys a slot block may carry, so
/// `GET → edit → POST` round-trips. An unset optional key is *absent*, not empty
/// — that is how a derived default (a sync word that follows the protocol, a
/// dwell derived from the airtime) survives an edit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotDraft {
    pub name: String,
    pub protocol: String,
    pub freq_hz: u32,
    pub bw_khz: u32,
    pub sf: u8,
    pub cr: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preamble: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_word: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ldro: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dwell_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duty_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The MeshCore relay switch for this slot's air (operator ask,
    /// 2026-12-20): `None` inherits `[mc_relay] enabled`, `Some(bool)` is the
    /// slot's own answer. Absent, not empty, like every other optional key —
    /// a save that never touched it leaves the file's line alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<bool>,
    /// The identity entity this slot carries. A list because the file's key is
    /// `identities = […]`, but a slot carries **one** entity (2026-12-14): the
    /// picker is a single select, `Config::validate` and the draft check refuse
    /// two, and egress resolves by kind. `None` in an old file means the legacy
    /// table-owned `slot` keys still decide; the slot editor seeds the current
    /// assignment so a save takes ownership of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identities: Option<Vec<String>>,
    /// The named identity entity id this slot carries (`[[identities]]`); the
    /// legacy singular spelling, merged with `identities` when both are present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
}

impl From<&Slot> for SlotDraft {
    fn from(s: &Slot) -> Self {
        Self {
            name: s.name.clone(),
            protocol: s.protocol.clone(),
            freq_hz: s.freq_hz,
            bw_khz: s.bw_khz,
            sf: s.sf,
            cr: s.cr,
            preamble: s.preamble,
            sync_word: s.sync_word,
            ldro: s.ldro.clone(),
            dwell_ms: s.dwell_ms,
            radio: s.radio.clone(),
            duty_pct: s.duty_pct,
            role: s.role.clone(),
            relay: s.relay,
            identities: s.identities.clone(),
            identity: s.identity.clone(),
        }
    }
}

impl From<&SlotDraft> for Slot {
    /// A slot carrying only what the operator typed, which is what
    /// [`Slot::preamble`], [`Slot::sync_word`], [`Slot::ldro`] and [`Slot::dwell_ms`]
    /// then derive — the same path a parsed file takes, so a preview is the
    /// file's behaviour and not this module's opinion.
    fn from(d: &SlotDraft) -> Self {
        Slot {
            name: d.name.clone(),
            protocol: d.protocol.clone(),
            freq_hz: d.freq_hz,
            bw_khz: d.bw_khz,
            sf: d.sf,
            cr: d.cr,
            preamble: d.preamble,
            sync_word: d.sync_word,
            ldro: d.ldro.clone(),
            dwell_ms: d.dwell_ms,
            radio: d.radio.clone(),
            duty_pct: d.duty_pct,
            role: d.role.clone(),
            relay: d.relay,
            identities: d.identities.clone(),
            identity: d.identity.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotsBody {
    /// The whole plan, in scan order. The first slot becomes `[slot]` — the
    /// primary — because that is what a scan plan *is*.
    slots: Vec<SlotDraft>,
    /// The text to rewrite; defaults to the file this run loaded. The UI sends
    /// the editor's buffer, so "edit, read the diff, apply" is one document.
    #[serde(default)]
    base_toml: Option<String>,
    /// Absent means: reload the run with the plan that was just written, so the
    /// scan loop is on this plan rather than merely the file. `false` writes the
    /// plan and leaves the run scanning what it was, for a caller staging a
    /// change behind other writes.
    #[serde(default = "reload_wanted")]
    restart: bool,
    /// Answer the diff without writing anything: the page's Preview pass. The
    /// candidate is validated exactly as a write would validate it — so a
    /// refusal here is the refusal Apply would give — but the file, the `.bak`
    /// and the run are untouched, and `restarting` is false because there is no
    /// write to reload after.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SlotsQ {
    /// Describe this TOML instead of the running file, so a draft can be read
    /// before anything is POSTed.
    base: Option<bool>,
    #[serde(default)]
    toml: Option<String>,
}

/// The text `POST /api/config/apply` would overwrite. **`apply` writes the file,
/// not the run**, so the file — not the config this run armed itself from — is the
/// base every rewrite and every diff must use: after an `apply` that has not been
/// restarted into, the two differ, and rebuilding from the startup text would put
/// the old slot region back over the one the operator just wrote. `None` is the
/// no-file case (a fabric's derived config), which is why `rewritable` exists.
/// The text on disk behind this run's file, when there is a file. `None` is a
/// run that was not started from one; a file that has since gone is `None` too.
pub(crate) fn disk_text(api: &Api) -> Option<String> {
    let path = api.running.source.as_deref()?;
    std::fs::read_to_string(path).ok()
}

/// Whether the file still says what the run is doing. `None` when there is no
/// file to compare with. `Some(false)` means an applied change is waiting on a
/// restart — the same flag `GET /api/config` answers, with the same meaning.
pub(crate) fn matches_running(api: &Api, text: &str) -> Value {
    match api.running_text.as_deref() {
        Some(t) => json!(t == text),
        None => Value::Null,
    }
}

/// A `note` is a sentence, and a TOML diagnostic is a paragraph with ASCII art in
/// it. Keep the words, drop the ruler and the carets, keep it to one line.
pub(crate) fn one_line(text: &str) -> String {
    let kept: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('|') && !l.starts_with('^'))
        .collect();
    let flat = kept.join(" ");
    match flat.char_indices().nth(220) {
        Some((i, _)) => format!("{}…", &flat[..i]),
        None => flat,
    }
}

/// `GET /api/config/slots` — the scan plan as drafts, each with the derived
/// values an editor has to show and a config file cannot state.
pub async fn get_slots(State(api): State<Arc<Api>>, Query(q): Query<SlotsQ>) -> Response {
    let (cfg, source, matches, broken) = if q.base.unwrap_or(false) {
        let Some(text) = q.toml.as_deref() else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": "base=true needs the TOML to describe: ?toml=<text>"})),
            )
                .into_response();
        };
        match check(text) {
            Ok((cfg, _)) => (cfg, Value::Null, Value::Null, None),
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"ok": false, "error": e})),
                )
                    .into_response()
            }
        }
    } else {
        let running = (*api.running).clone();
        // The file wins when it is readable and valid: it is what a POST rewrites
        // and what the next restart arms. A file that no longer parses falls back
        // to the running plan, and says so — an editor that answered nothing here
        // would hide the one run that most needs the numbers.
        match disk_text(&api) {
            Some(text) => match check(&text) {
                Ok((cfg, _)) => {
                    let matches = matches_running(&api, &text);
                    (cfg, json!(api.running.source), matches, None)
                }
                Err(e) => {
                    let src = api.running.source.clone().unwrap_or_default();
                    (
                        running,
                        json!(api.running.source),
                        matches_running(&api, &text),
                        Some(format!(
                            "{src} no longer parses as a config ({}); these drafts are \
                                 the plan this run armed, and a POST answers the file's \
                                 own error",
                            one_line(&e)
                        )),
                    )
                }
            },
            None => (running, json!(api.running.source), Value::Null, None),
        }
    };

    let plan = cfg.scan_plan();
    let radios: Vec<Value> = if cfg.radios.is_empty() {
        vec![json!({"name": cfg.radio.name, "primary": true})]
    } else {
        cfg.radios
            .iter()
            .map(|r| json!({"name": r.name, "primary": r.name == cfg.radio.name}))
            .collect()
    };
    let cycle_ms = crate::coverage::coverage(&plan, DWELL_FRAME_BYTES).cycle_ms;

    let note = match (api.running.source.as_deref(), cfg.is_fabric()) {
        (None, _) => Some(
            "this run has no config file, so there is no slot region to rewrite: use \
                 POST /api/config/apply"
                .to_string(),
        ),
        (Some(_), true) => Some(
            "this is a fabric run: the plan is the whole file's, and a rewrite changes \
                 every radio's slots"
                .to_string(),
        ),
        (Some(_), false) => None,
    }
    .or(broken);

    // Starters are resolved against **this file**, so a click cannot produce a
    // plan `Config::validate` refuses (an MC-required file keeps its MeshCore
    // slot; an MT-identity file keeps its Meshtastic one).
    let (starters, starter_notes) = super::presets_api::starters_for(&cfg);

    Json(json!({"ok": true, "data": {
        "source": source,
        "rewritable": api.running_text.is_some(),
        "matches_running": matches,
        "is_fabric": cfg.is_fabric(),
        "note": note,
        "radios": radios,
        "frame_bytes": DWELL_FRAME_BYTES,
        "cycle_ms": cycle_ms,
        "slots": slot_view(&plan, Some(&cfg)),
        "identity_options": identity_options(&cfg),
        "starters": starters,
        "starter_notes": starter_notes,
        "effective": summary(&cfg),
    }}))
    .into_response()
}

/// `POST /api/config/slots` — rewrite the slot region, validate the result,
/// answer with the diff. **This is the write**: it goes through the config API's
/// single write path and parks the cooperative reload, unless `restart = false`
/// stages it or `dry_run = true` answers the same document without touching the
/// file (the page's Preview).
pub async fn post_slots(State(api): State<Arc<Api>>, body: Bytes) -> Response {
    let req: SlotsBody = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({"ok": false, "error": format!("body must be {{\"slots\": […]}}: {e}")}),
                ),
            )
                .into_response();
        }
    };
    // Structural answers come before anything needs a file, so a client that
    // cannot even describe a slot hears that and not "no config file".
    if let Some(err) = first_draft_error(&req.slots) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": err})),
        )
            .into_response();
    }
    let mut drafts = req.slots;
    canonicalise(&mut drafts);

    // What would be overwritten, in order of trustworthiness: a buffer the client
    // is editing, else the **file on disk** — which may be ahead of this run,
    // because `apply` writes the file and never reloads — else the text that file
    // had when this run loaded it (it has since been deleted, and a rewrite of the
    // startup text is still a better answer than nothing).
    let disk = disk_text(&api);
    let base = match (req.base_toml.as_deref(), disk.as_deref()) {
        (Some(t), _) => t.to_owned(),
        (None, Some(t)) => t.to_owned(),
        (None, None) => match api.running_text.as_deref() {
            Some(t) => t.to_owned(),
            None => {
                return (
                    StatusCode::CONFLICT,
                    Json(
                        json!({"ok": false, "error": "this run has no config file to \
                                        rewrite: POST a `base_toml` with the text to edit, \
                                        or start the daemon from a file"}),
                    ),
                )
                    .into_response()
            }
        },
    };
    // And the diff is against the file, not the buffer: `apply` overwrites the
    // file, so that is the change being shown even when the posted buffer has gone
    // stale. `matches_running` is the flag that says the run is behind the file.
    let against = disk.as_deref().unwrap_or(&base);
    let matches = match disk.as_deref() {
        Some(t) => matches_running(&api, t),
        None => Value::Null,
    };

    let new_toml = match rewrite_slots(&base, &drafts) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response()
        }
    };
    // A plan that arms MeshCore relaying on a file with no stamp gets the one
    // derivable value — `path_hash = "auto"` — in this same write, and the
    // answer says so in `warnings`. This runs before the diff and the check, so
    // Preview answers exactly what Apply would (the repair included), and a
    // file with no armed MeshCore identity keeps the validation refusal below.
    let (new_toml, mut warnings) = match repair_relay_stamp(&new_toml) {
        Ok(pair) => pair,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response()
        }
    };
    let (changed, diff) = unified_diff(against, &new_toml);

    let (cfg, mut check_warnings) = match check(&new_toml) {
        Ok(ok) => ok,
        Err(e) => {
            // The plan is refused, but the drafts still say what each slot would
            // arm with — that is what an editor is showing while it is invalid.
            let armed: Vec<Slot> = drafts.iter().map(Slot::from).collect();
            let draft_refs: Vec<&Slot> = armed.iter().collect();
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": e,
                    "changed": changed,
                    "restarting": false,
                    "matches_running": matches,
                    "new_toml": new_toml,
                    "diff": diff,
                    "slots": slot_view(&draft_refs, None)
                })),
            )
                .into_response();
        }
    };
    warnings.append(&mut check_warnings);

    let plan = cfg.scan_plan();
    // A plan that arms MeshCore relaying on a slot with no egress is armed but
    // mute: the forward has nowhere to leave. `same_slot = false` over a
    // one-MeshCore-slot plan is the shape that produces it, and the slot's own
    // write never touches the table's key — so the fact belongs in this answer
    // (the mc_relay route states the same for its own writes). The route says
    // it; changing `same_slot` is the operator's direction decision, not this
    // route's to make.
    for (i, s) in plan.iter().enumerate() {
        if s.protocol == "meshcore" && s.mc_relays(&cfg) && cfg.mc_egress_slots(i).is_empty() {
            warnings.push(format!(
                "MeshCore slot {} relays, but same_slot = false leaves no egress: \
                 set [mc_relay] same_slot = true, or add a second MeshCore slot on another frequency",
                s.name
            ));
        }
    }
    let slots = slot_view(&plan, Some(&cfg));
    if req.dry_run {
        // The review pass. The candidate was validated above, so this answers
        // exactly what a write would answer — the diff, the armed view, the
        // warnings — and the file, the `.bak` and the run are untouched. A
        // refusal came out of the `check` arm above carrying the same payload,
        // which is what makes Preview honest: it shows the operator the error
        // Apply would give, before anything moves.
        return (
            StatusCode::OK,
            Json(json!({"ok": true, "data": {
                "changed": changed, "restart_required": false,
                "restarting": false,
                "matches_running": matches,
                "warnings": warnings,
                "new_toml": new_toml, "diff": diff, "slots": slots, "effective": summary(&cfg),
                "note": "Preview only — nothing was saved or applied",
            }})),
        )
            .into_response();
    }
    if !changed {
        // Already what the file says, so there is nothing to write and nothing to
        // restart into: the UI's "apply" is safe to press twice, and `restarting`
        // says so rather than leaving a page to infer it from `changed`.
        return (
            StatusCode::OK,
            Json(json!({"ok": true, "data": {
                "changed": false, "restart_required": false,
                "restarting": false,
                "matches_running": matches,
                "warnings": warnings,
                "new_toml": new_toml, "diff": diff, "slots": slots, "effective": summary(&cfg),
                "note": "No changes",
            }})),
        )
            .into_response();
    }
    // The write, through the same single path `apply` and the channel editor use:
    // one place decides the `.bak` and the file mode. The base is the file on
    // disk — `against` — never the startup text, because the disk is what the
    // operator edited and what the next restart arms.
    let path =
        match api.running.source.as_deref() {
            Some(p) => p,
            // No file, so there is nothing to write: a run started from a `backend`
            // config with no `config_file` (or the file deleted after load) still gets
            // the candidate, and the answer says where it has to be written by hand
            // rather than pretending this endpoint wrote it.
            None => return (
                StatusCode::OK,
                Json(json!({"ok": true, "data": {
                    "changed": true, "restart_required": true,
                    // Nothing was written, so nothing can reload: the plan is only
                    // in `new_toml`. A page keeps its own restart button in this
                    // case because there is nothing for the daemon to have parked.
                    "restarting": false,
                    "matches_running": matches,
                    "written": Value::Null,
                    "backup": Value::Null,
                    "warnings": warnings,
                    "new_toml": new_toml, "diff": diff, "slots": slots,
                    "effective": summary(&cfg),
                    "note": "No configuration file is attached; write the plan shown manually, then restart.",
                }})),
            )
                .into_response(),
        };
    let report = match write_toml(std::path::Path::new(path), &new_toml, Some(against)) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response()
        }
    };
    if let Some(w) = report.warning {
        warnings.push(w);
    }
    // The plan moved, so the run follows it onto the new plan. One park, after the
    // rename succeeded and nowhere earlier: a candidate the validator refused, a
    // plan that already matched the file, and a run with no file all returned
    // above, and a refusal that also re-executed the daemon would be a outage for
    // a typo.
    let restarting = park_reload(&api, true, changed, req.restart);
    (
        StatusCode::OK,
        Json(json!({"ok": true, "data": {
            "changed": true, "restart_required": true,
            "restarting": restarting,
            "matches_running": matches,
            "written": report.written,
            "backup": report.backup,
            "warnings": warnings,
            "new_toml": new_toml, "diff": diff, "slots": slots, "effective": summary(&cfg),
            "note": restart_note(restarting, "restart to apply"),
        }})),
    )
        .into_response()
}

/// Shape a slot must have to be worth assembling at all. Everything here is
/// structural, so the config layer never sees a draft it could not parse and a
/// typo never reaches a file. The *values* stay `Config::validate`'s decision —
/// it is the one place that knows which sync word receives which airframe.
pub(crate) fn first_draft_error(slots: &[SlotDraft]) -> Option<String> {
    if slots.is_empty() {
        return Some(
            "a scan plan needs at least one slot: an empty `slots` array would leave the \
             daemon scanning nothing"
                .to_string(),
        );
    }
    let mut seen: Vec<&str> = Vec::new();
    // One carrier per identity kind across the whole plan: the scheduler has
    // one timer per kind, so two slots carrying it is an ambiguity the editor
    // prevents by moving the identity, not an error the operator can fix after
    // a 400.
    let mut carried_kinds: Vec<(&str, &str)> = Vec::new();
    for d in slots {
        if d.name.trim().is_empty() {
            return Some("a slot needs a name".into());
        }
        if seen.contains(&d.name.as_str()) {
            return Some(format!("slot name {:?} is used twice", d.name));
        }
        seen.push(d.name.as_str());
        if !PROTOCOLS.contains(&d.protocol.as_str()) {
            return Some(format!(
                "slot {:?}: protocol must be one of {}",
                d.name,
                PROTOCOLS.join(" | ")
            ));
        }
        if let Some(l) = d.ldro.as_deref() {
            // Case is accepted here and normalised in `post_slots`: `GET` hands
            // back whatever the file spelled, and a 400 for a value the endpoint
            // just served would be an editor that cannot save its own read.
            if !LDRO.iter().any(|k| k.eq_ignore_ascii_case(l)) {
                return Some(format!(
                    "slot {:?}: ldro must be one of {} (omit it for auto)",
                    d.name,
                    LDRO.join(" | ")
                ));
            }
        }
        if let Some(r) = d.role.as_deref() {
            // Same list as `[relay] role` and `Config::validate`, so a picker's
            // value cannot be a 400 here and a startup failure there.
            if rustmesh_meshtastic::role::Role::parse(r).is_none() {
                return Some(format!(
                    "slot {:?}: role must be one of {} (omit it for [relay] role)",
                    d.name,
                    crate::config::ROLE_CHOICES.join(" | ")
                ));
            }
        }
        // Identity values (entity ids, or legacy kinds) are resolved and
        // airframe-checked by `Config::validate`; this draft pass keeps the
        // one-carrier-per-entity rule the picker enforces, and the one-identity-
        // per-slot rule (2026-12-14) so the refusal names the slot before a
        // candidate is even built.
        let mut values: Vec<&str> = Vec::new();
        if let Some(list) = &d.identities {
            values.extend(list.iter().map(|s| s.as_str()));
        }
        if let Some(one) = &d.identity {
            values.push(one.as_str());
        }
        let mut distinct: Vec<&str> = Vec::new();
        for v in &values {
            if !distinct.contains(v) {
                distinct.push(v);
            }
        }
        if distinct.len() > 1 {
            return Some(format!(
                "slot {:?} carries {} identities ({}): a slot carries one — \
                 keep one and move or remove the rest",
                d.name,
                distinct.len(),
                distinct.join(", ")
            ));
        }
        for value in values.clone() {
            // A bare kind must match the slot's air; a declared entity id is
            // resolved (and airframe-checked) by `Config::validate`.
            if let Some(proto) = identity_protocol(value) {
                if proto != d.protocol {
                    return Some(format!(
                        "slot {:?} is a {} slot, but the {} identity is {}",
                        d.name,
                        d.protocol,
                        identity_label(value).unwrap_or(value),
                        proto
                    ));
                }
            }
            if values.iter().filter(|v| **v == value).count() > 1 {
                return Some(format!(
                    "slot {:?}: identity {value:?} is listed twice",
                    d.name
                ));
            }
            if let Some((prev, _)) = carried_kinds.iter().find(|(k, _)| *k == value) {
                return Some(format!(
                    "identity {value:?} is carried by slot {prev:?} and slot {:?}: one \
                     identity leaves from one slot",
                    d.name
                ));
            }
            carried_kinds.push((value, d.name.as_str()));
        }
        if d.freq_hz == 0 {
            return Some(format!("slot {:?}: freq_hz must not be 0", d.name));
        }
        if !(10..=900).contains(&d.bw_khz) {
            return Some(format!(
                "slot {:?}: bw_khz must be between 10 and 900",
                d.name
            ));
        }
        if !(5..=12).contains(&d.sf) {
            return Some(format!("slot {:?}: sf must be between 5 and 12", d.name));
        }
        if !(5..=8).contains(&d.cr) {
            return Some(format!("slot {:?}: cr must be between 5 and 8", d.name));
        }
        if let Some(p) = d.preamble {
            if p < 8 {
                return Some(format!("slot {:?}: preamble must be at least 8", d.name));
            }
        }
    }
    None
}

/// The per-slot array both endpoints answer with, in scan order.
///
/// `cfg` is `None` when the drafts could not be assembled into a runnable
/// config: each slot still describes itself — preamble, sync word, dwell and the
/// coverage of the plan they would form — but two plan-level facts need the
/// file, so they are null instead of invented: the duty budget a slot falls back
/// to is `[duty] budget_pct`, and the radio an unlabelled slot belongs to is
/// `[radio] name`. `preamble` is a string so a derived `32` cannot be mistaken
/// for an absent one.
/// The role row for one slot: the effective Meshtastic role and whether the slot
/// names it itself. `None` — and a `null` in the API — in the two cases where
/// there is nothing true to say: a MeshCore slot (MeshCore has no roles), and a
/// Meshtastic slot that names none while `[relay] role` is unknown because no
/// file could be read.
fn role_row(
    s: &Slot,
    plan_role: Option<rustmesh_meshtastic::role::Role>,
) -> Option<(String, bool)> {
    if s.protocol == "meshcore" {
        return None;
    }
    match (s.role.as_deref(), plan_role) {
        (Some(_), Some(fallback)) => s.role_view(fallback),
        // The slot names its own: the plan's fallback cannot change it, so the
        // file is not needed to state it.
        (Some(name), None) => {
            rustmesh_meshtastic::role::Role::parse(name).map(|r| (r.name().to_string(), true))
        }
        (None, Some(fallback)) => Some((fallback.name().to_string(), false)),
        (None, None) => None,
    }
}

/// The resolved MeshCore relay row for one slot: `(forwards, from_slot)`, or
/// `None` in the two cases where there is nothing true to say — a Meshtastic
/// slot (its forwarding is `[relay] role`'s business), and a MeshCore slot with
/// no config to resolve the `[mc_relay]` default against (the file's own
/// `relay` key still states itself).
fn relay_row(s: &Slot, cfg: Option<&Config>) -> Option<(bool, bool)> {
    match (cfg, s.protocol.as_str()) {
        (Some(c), "meshcore") => s.relay_view(c),
        (None, "meshcore") => s.relay.map(|v| (v, true)),
        _ => None,
    }
}

pub(crate) fn slot_view(slots: &[&Slot], cfg: Option<&Config>) -> Vec<Value> {
    let cov = crate::coverage::coverage(slots, DWELL_FRAME_BYTES);
    // `[relay] role` is a file fact, so with no file a slot that does not name
    // its own role answers `role: null` rather than firmware's default: the
    // effective plan is genuinely unknown here, and so is the fallback.
    let plan_role = cfg.map(|c| c.mt_role());
    slots
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let line = &cov.slots[i];
            // Legacy files still show the assignment their old `slot` keys
            // implied; explicit slot lists are authoritative. Seeding the
            // draft means the editor can take ownership of a legacy binding.
            let identities = match cfg {
                Some(c) => c.slot_identity_kinds(s),
                // A refused/preview plan has no file to resolve legacy keys
                // against, so show the draft's own list rather than pretending
                // the slot carries nothing.
                None => s.identities.clone().unwrap_or_default(),
            };
            // The view carries the inherited legacy assignment, but the draft
            // stays `None` so posting the plan back unchanged is still a no-op.
            // The editor seeds its picker from `identities` and only writes
            // `draft.identities` once the operator moves it.
            let draft = SlotDraft::from(*s);
            json!({
                "index": i,
                "primary": i == 0,
                "name": s.name,
                "protocol": s.protocol,
                "identities": identities,
                // The entity id this slot carries: the explicit `identity` when
                // the file sets one, else the first inherited kind (which is the
                // implicit entity's id for a legacy table). Null when none.
                "identity": s
                    .identity
                    .clone()
                    .or_else(|| identities.first().cloned())
                    .map(Value::from)
                    .unwrap_or(Value::Null),
                "draft": draft,
                "freq_hz": s.freq_hz,
                "sf": s.sf,
                "bw_khz": s.bw_khz,
                "cr": s.cr,
                "radio": match cfg {
                    Some(c) => s.radio.clone().or(Some(c.radio.name.clone())).map(Value::from).unwrap_or(Value::Null),
                    None => s.radio.clone().map(Value::from).unwrap_or(Value::Null),
                },
                "duty_pct": match cfg {
                    Some(c) => Value::from(c.duty_pct_for(s) as u64),
                    None => s.duty_pct.map(|p| Value::from(p as u64)).unwrap_or(Value::Null),
                },
                "role": role_row(s, plan_role).map(|(n, _)| n).map(Value::from).unwrap_or(Value::Null),
                "role_source": role_row(s, plan_role)
                    .map(|(_, from_slot)| if from_slot { "slot" } else { "relay" })
                    .map(Value::from)
                    .unwrap_or(Value::Null),
                // The MeshCore switch: resolved (slot's own key when it names
                // one, else `[mc_relay] enabled`) and where it came from.
                "relay": relay_row(s, cfg)
                    .map(|(v, _)| Value::from(v))
                    .unwrap_or(Value::Null),
                "relay_source": relay_row(s, cfg)
                    .map(|(_, from_slot)| if from_slot { "slot" } else { "mc_relay" })
                    .map(Value::from)
                    .unwrap_or(Value::Null),
                "effective": {
                    "preamble": match s.preamble {
                        Some(p) => Value::from(p.to_string()),
                        None => Value::Null,
                    },
                    "derived_preamble": s.preamble(),
                    "sync_word": match s.sync_word {
                        Some(w) => Value::from(format!("{w:#06X}")),
                        None => Value::Null,
                    },
                    "derived_sync_word": format!("{:#06X}", s.sync_word()),
                    "ldro": match s.ldro.as_deref() {
                        Some(l) => Value::from(l.to_owned()),
                        None => Value::Null,
                    },
                    "derived_ldro": match s.ldro() {
                        Some(true) => "on",
                        Some(false) => "off",
                        None => "auto",
                    },
                    "dwell_ms": s.dwell_ms(),
                    "airtime_128b_ms": line.airtime_ms,
                    "airtime_preamble_ms": s.frame_airtime_ms(1),
                    "rx_window_ms": line.window_ms,
                    "coverage_pct": (line.coverage_pct * 10.0).round() / 10.0,
                    "blind": line.window_ms == 0,
                },
            })
        })
        .collect()
}

/// A unified diff of the file, or of the running text when the base came from a
/// request buffer.
pub(crate) fn unified_diff(base: &str, new: &str) -> (bool, String) {
    let changed = base != new;
    let text = similar::TextDiff::from_lines(base, new);
    let mut d = text.unified_diff();
    d.context_radius(3);
    d.header("running", "proposed");
    (changed, d.to_string())
}

// ---------------------------------------------------------------------------
// The rewrite: locate the slot region, rebuild it, splice it back.
// ---------------------------------------------------------------------------

/// True for `[slot]` and `[[slots]]` only — `[relay.slot]` and `[slots.x]` are
/// other tables, and `[slots]` is not a slot block.
fn is_slot_header(line: &str) -> bool {
    let t = line.trim();
    t == "[slot]" || t == "[[slots]]"
}

fn is_header(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('[') || t.starts_with('{')
}

/// A `key = value` line. The `=` is the first one outside quotes and before any
/// comment, and what precedes it must be a non-empty key without whitespace —
/// which is exactly what makes `this is not toml` not a key.
fn is_key_value(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return false;
    }
    let mut quote = None;
    let mut eq = None;
    for (i, c) in t.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' => break,
            None if c == '=' => {
                eq = Some(i);
                break;
            }
            None => {}
        }
    }
    let Some(eq) = eq else { return false };
    let key = t[..eq].trim();
    !key.is_empty() && !key.chars().any(char::is_whitespace)
}

fn slot_region(text: &str) -> Result<Option<Range<usize>>, String> {
    region_of(text, is_slot_header, "the slot plan")
}

/// The lines of one replaceable region of the file: the first block header
/// through the last line that still belongs to it. Blank and comment lines
/// *between* blocks are inside the region, so it ends at the first table header
/// that is not one of the region's own.
///
/// `None` is a file with no such region at all; an error is a region that cannot
/// be replaced without taking someone else's table with it. `what` names the
/// region in both messages, because a refusal that says "the slot plan" while
/// refusing to rewrite a group tells the operator the wrong story.
pub(crate) fn region_of(
    text: &str,
    is_block: fn(&str) -> bool,
    what: &str,
) -> Result<Option<Range<usize>>, String> {
    let lines: Vec<&str> = text.split('\n').collect();
    let Some(first) = lines.iter().position(|l| is_block(l)) else {
        return Ok(None);
    };
    let mut last = first;
    let mut stop = None;
    for (i, &line) in lines.iter().enumerate().skip(first) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || is_block(line) {
            continue;
        }
        if is_header(line) {
            stop = Some(i);
            break;
        }
        if !is_key_value(line) {
            return Err(format!(
                "line {} of the config is neither a key nor a table header ({trimmed:?}): \
                 {what} is rewritten block by block, so every line in it must be one",
                i + 1
            ));
        }
        last = i;
    }

    // A block *after* the region is the one shape that must never be rewritten:
    // TOML reads another `[[slots]]` after some other table as more of the same
    // array, so replacing only the first run would leave the later one behind as
    // something nobody edited — a plan the operator never sent.
    if let Some(at) = stop {
        if lines[at..].iter().any(|l| is_block(l)) {
            let blocker = lines[at..]
                .iter()
                .find(|l| is_header(l) && !is_block(l))
                .map(|l| l.trim().to_string())
                .unwrap_or_default();
            return Err(format!(
                "{what} is not contiguous: {blocker} sits between its blocks, and rewriting \
                 only the first run would leave a block nobody edited. Move them together, or \
                 use POST /api/config/apply"
            ));
        }
    }
    Ok(Some(first..last + 1))
}

/// Replace the file's slot region with a canonical block per draft. Everything
/// before the region and after it is kept byte for byte; the region is rebuilt,
/// because an editor that preserved per-block formatting could not reorder or
/// delete slots.
/// Spell the two enum-valued keys the way the config layer and the banner print
/// them, so a plan that arrived from a picker (or a file that said `Router-Late`)
/// is written once, canonically.
///
/// `Slot::ldro()` matches the lowercase names exactly — `"Auto"` prints a warning
/// and behaves as auto — and `Role::parse` accepts several spellings of one role.
/// Normalising here rather than answering a 400 for a value `GET` just handed
/// back means a file that was written by hand shows one normalising diff line
/// instead of two spellings living side by side forever, and instead of a warning
/// in someone's run log on every start.
pub(crate) fn canonicalise(drafts: &mut [SlotDraft]) {
    for d in drafts {
        if let Some(l) = d.ldro.as_mut() {
            *l = l.to_ascii_lowercase();
        }
        if let Some(r) = d.role.as_deref() {
            if let Some(parsed) = rustmesh_meshtastic::role::Role::parse(r) {
                d.role = Some(parsed.name().to_string());
            }
        }
    }
}

pub(crate) fn rewrite_slots(text: &str, drafts: &[SlotDraft]) -> Result<String, String> {
    let mut drafts = drafts.to_vec();
    canonicalise(&mut drafts);
    let drafts = &drafts[..];
    let region = slot_region(text)?;
    let Some(region) = region else {
        return Err(
            "this config has no `[slot]` block to rewrite — the primary slot is a required \
             key, so add one and try again"
                .to_string(),
        );
    };

    let lines: Vec<&str> = text.split('\n').collect();
    // The old plan, read from the very text whose region is being replaced, plus
    // the raw value text of each key in it: together they let a key whose value
    // did not move keep the spelling the file already used.
    //
    // `.ok()`, not `?` — a base that does not parse must still produce a candidate
    // file, because `check` is what tells the operator their config is broken, and
    // a canonical render is the best answer when there is no old plan to match.
    let old: Option<Config> = toml::from_str(text).ok();
    let raws = block_key_text(&lines[region.clone()], is_slot_header);

    let mut out: Vec<String> = lines[..region.start]
        .iter()
        .map(|l| l.to_string())
        .collect();
    // `render_slots` ends its last block with a newline, and the join supplies the
    // one between the region and the tail: leaving both in puts a blank line in the
    // file that was not there, and makes applying the same plan twice not a no-op.
    out.push(
        render_slots(drafts, old.as_ref(), &raws)
            .trim_end_matches('\n')
            .to_string(),
    );
    out.extend(lines[region.end..].iter().map(|l| l.to_string()));
    let joined = out.join("\n");

    // Cheap insurance, and it belongs here rather than in `check`: a splice that no
    // longer parses would otherwise reach the operator as a candidate file they can
    // neither apply nor read the cause of.
    if joined.parse::<toml_edit::DocumentMut>().is_err() {
        return Err(
            "rewriting the slot region produced a file TOML cannot parse — edit the file by \
             hand and use POST /api/config/apply"
                .to_string(),
        );
    }
    Ok(joined)
}

/// The `path_hash = "auto"` repair for a plan that arms MeshCore relaying —
/// the slots half of the repair `POST /api/config/mc_relay` has always
/// performed when it turned the table's bit on.
///
/// It exists because there is no `path_hash` editor anywhere on the dashboard:
/// without it, the one click that turns relaying on (the per-slot select on
/// /slots) answers a wall of validation prose with no way to act on it from
/// the UI — the dead-button failure this repo's rules forbid. The repair gives
/// the plan the one stamp the engine can derive, **in this same write**, and
/// the answer says so in `warnings`; Preview shows the same repair, because it
/// shows what Apply would do.
///
/// The conditions are narrow on purpose, mirroring `mc_relay_api::rewrite`:
/// the key must be **absent** (or blank) — a value someone typed is kept even
/// when it is malformed, because overwriting an operator's bytes is worse than
/// the refusal. There must be an armed MeshCore identity to derive from
/// ([`Config::mc_advert_armed`] — `[mc_advertise]` or an enabled
/// `[[identities]]` row); with none, the text goes back unchanged and
/// `Config::validate`'s refusal — which names both fixes — stands. A key that
/// already parses (or says `auto`) means nothing to do.
pub(crate) fn repair_relay_stamp(text: &str) -> Result<(String, Vec<String>), String> {
    let cfg: Config =
        toml::from_str(text).map_err(|e| format!("the candidate config does not parse: {e}"))?;
    if !cfg.any_mc_slot_relaying()
        || cfg.mc_relay.path_hash_is_auto()
        || cfg.mc_relay.parsed_path_hash().is_some()
        || !cfg.mc_advert_armed()
    {
        return Ok((text.to_owned(), Vec::new()));
    }
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e| format!("the candidate config does not parse: {e}"))?;
    // A typed value keeps its bytes even when malformed: the repair is for the
    // absent key, never for an overwrite.
    if let Some(toml_edit::Item::Value(v)) = doc
        .as_table()
        .get("mc_relay")
        .and_then(toml_edit::Item::as_table)
        .and_then(|t| t.get("path_hash"))
    {
        if v.as_str().is_some_and(|s| !s.trim().is_empty()) {
            return Ok((text.to_owned(), Vec::new()));
        }
    }
    if doc.as_table().get("mc_relay").is_none() {
        let mut t = toml_edit::Table::new();
        t.set_implicit(false);
        doc["mc_relay"] = toml_edit::Item::Table(t);
    }
    let table = doc["mc_relay"]
        .as_table_mut()
        .ok_or_else(|| "[mc_relay] in the candidate is not a table".to_string())?;
    super::advert_api::put(table, "path_hash", &toml_edit::Value::from("auto"));
    Ok((
        doc.to_string(),
        vec![
            "also wrote path_hash = \"auto\" — the relay stamp comes from the MeshCore \
             identity"
                .to_string(),
        ],
    ))
}

/// The value text of every `key = value` line in the region, grouped per slot
/// block in file order: the file's own spelling of its own numbers, which the
/// renderer hands back for any value that did not move.
pub(crate) fn block_key_text(
    region: &[&str],
    is_block: fn(&str) -> bool,
) -> Vec<BTreeMap<String, String>> {
    let mut blocks: Vec<BTreeMap<String, String>> = Vec::new();
    for line in region {
        let trimmed = line.trim();
        if is_block(trimmed) {
            blocks.push(BTreeMap::new());
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim();
            if key.is_empty() || key.chars().any(char::is_whitespace) {
                continue;
            }
            if let Some(block) = blocks.last_mut() {
                block.insert(key.to_string(), value.trim().to_string());
            }
        }
    }
    blocks
}

/// The canonical slot region: `[slot]` for the first slot, `[[slots]]` for the
/// rest, one key per line in the order the config declares them. Unset optional
/// keys are left out entirely — an omitted `sync_word` is what keeps a slot
/// tracking its protocol instead of freezing today's answer into the file.
///
/// A key whose value `old` already carried keeps the text the file used for it.
/// That is not decoration: this project's configs are written `906_875_000` and
/// `0x1424`, and a renderer that quietly decimalised them would make every first
/// apply claim changes that were never made — and would break the rule that
/// sending a plan back untouched changes nothing.
fn render_slots(
    drafts: &[SlotDraft],
    old: Option<&Config>,
    raws: &[BTreeMap<String, String>],
) -> String {
    let mut out = String::new();
    // The file's plan in scan order: `[slot]` first, then `[[slots]]` — the order
    // the region is written in, and not the same as `Config::slots`, which holds
    // only the `[[slots]]` part.
    let plan: Vec<&Slot> = old.into_iter().flat_map(|c| c.scan_plan()).collect();
    for (i, d) in drafts.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(if i == 0 { "[slot]\n" } else { "[[slots]]\n" });
        // The slot this draft replaces — matched by name as well as position, so a
        // rewritten middle slot is treated as the new slot it is, not as the old one
        // with new contents.
        let prev = plan.get(i).filter(|s| s.name == d.name);
        // The file's own text is only usable for the slot it came from: once the
        // draft at this position is a different slot, every key in it is new
        // information and gets canonical text, whatever the old block happened to
        // spell.
        let raw = if prev.is_some() { raws.get(i) } else { None };
        render_slot_keys(&mut out, d, prev.copied(), raw);
    }
    out
}

/// One slot block's keys, in the order the config declares them, with the file's
/// own spelling kept for any value that did not move.
///
/// Shared by the live plan and by a stored group, because a group's slots are the
/// same thirteen keys: a second renderer would be a second rule about which keys a
/// slot has, and the two would drift the day a fourteenth is added.
pub(crate) fn render_slot_keys(
    out: &mut String,
    d: &SlotDraft,
    prev: Option<&Slot>,
    raw: Option<&BTreeMap<String, String>>,
) {
    let kept = |key: &str, same: bool, canonical: String| match raw.and_then(|m| m.get(key)) {
        Some(text) if same => format!("{key} = {text}\n"),
        _ => format!("{key} = {canonical}\n"),
    };

    out.push_str(&format!("name = {}\n", quoted(&d.name)));
    out.push_str(&kept(
        "protocol",
        prev.is_some_and(|s| s.protocol == d.protocol),
        quoted(&d.protocol),
    ));
    out.push_str(&kept(
        "freq_hz",
        prev.is_some_and(|s| s.freq_hz == d.freq_hz),
        d.freq_hz.to_string(),
    ));
    out.push_str(&kept(
        "bw_khz",
        prev.is_some_and(|s| s.bw_khz == d.bw_khz),
        d.bw_khz.to_string(),
    ));
    out.push_str(&kept(
        "sf",
        prev.is_some_and(|s| s.sf == d.sf),
        d.sf.to_string(),
    ));
    out.push_str(&kept(
        "cr",
        prev.is_some_and(|s| s.cr == d.cr),
        d.cr.to_string(),
    ));
    if let Some(v) = d.preamble {
        out.push_str(&kept(
            "preamble",
            prev.is_some_and(|s| s.preamble == Some(v)),
            v.to_string(),
        ));
    }
    if let Some(v) = d.sync_word {
        out.push_str(&kept(
            "sync_word",
            prev.is_some_and(|s| s.sync_word == Some(v)),
            v.to_string(),
        ));
    }
    if let Some(v) = &d.ldro {
        // Exact compare, and `v` is already lowercase (`post_slots`
        // normalises it): a file that wrote `"Auto"` is a spelling the driver
        // warns about, so normalising it is a change worth one diff line.
        out.push_str(&kept(
            "ldro",
            prev.is_some_and(|s| s.ldro.as_deref() == Some(v.as_str())),
            quoted(v),
        ));
    }
    if let Some(v) = d.dwell_ms {
        out.push_str(&kept(
            "dwell_ms",
            prev.is_some_and(|s| s.dwell_ms == Some(v)),
            v.to_string(),
        ));
    }
    if let Some(v) = &d.radio {
        out.push_str(&kept(
            "radio",
            prev.is_some_and(|s| s.radio.as_deref() == Some(v.as_str())),
            quoted(v),
        ));
    }
    if let Some(v) = d.duty_pct {
        out.push_str(&kept(
            "duty_pct",
            prev.is_some_and(|s| s.duty_pct == Some(v)),
            v.to_string(),
        ));
    }
    if let Some(v) = &d.role {
        // Lowercased on the way in with the rest of the plan (`post_slots`
        // normalises `ldro`), so the file holds the spelling the config
        // layer and the banner print.
        out.push_str(&kept(
            "role",
            prev.and_then(|s| s.role.as_deref()) == Some(v.as_str()),
            quoted(v),
        ));
    }
    if let Some(v) = d.relay {
        // The slot's own MeshCore switch. `None` omits the key — the slot then
        // inherits `[mc_relay] enabled`, which is how "back to the default" is
        // written — and `Some(bool)` is the explicit choice, so the absent-vs-
        // empty discipline every other optional key follows holds here too.
        out.push_str(&kept(
            "relay",
            prev.is_some_and(|s| s.relay == Some(v)),
            v.to_string(),
        ));
    }
    if let Some(v) = &d.identities {
        // `None` omits the key (legacy files stay byte-identical when the plan
        // is posted back). `Some(vec![])` is deliberate: it takes ownership and
        // says this slot carries no identity, which is what lets a slot remove
        // an assignment instead of falling back to the old table key.
        let canonical = format!(
            "[{}]",
            v.iter().map(|k| quoted(k)).collect::<Vec<_>>().join(", ")
        );
        let same = prev
            .and_then(|s| s.identities.as_ref())
            .is_some_and(|old| old == v);
        out.push_str(&kept("identities", same, canonical));
    }
    if let Some(v) = &d.identity {
        out.push_str(&kept(
            "identity",
            prev.and_then(|s| s.identity.as_deref()) == Some(v.as_str()),
            quoted(v),
        ));
    }
}

/// A TOML basic string, escapes and all — written through the parser's own idea
/// of quoting rather than `{:?}`, which Rust and TOML do not agree on.
pub(crate) fn quoted(s: &str) -> String {
    toml::to_string(s).unwrap_or_else(|_| format!("{s:?}"))
}

#[cfg(test)]
mod tests;
