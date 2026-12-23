//! `POST /api/config/identities` — create, generate, edit, enable/disable and
//! remove the named identity entities a slot can carry.
//!
//! An identity entity is a row of `[[identities]]`: `id`, `kind`
//! (`mc_advertise` | `nodeinfo` | `position`), `enabled`, `interval_s`, `key`,
//! and the kind's own fields. Legacy `[mc_advertise]`/`[nodeinfo]`/`[position]`
//! tables merge in as implicit entities whose id is the kind string, so this
//! route can edit a legacy table in place (set/enable/disable/remove write the
//! singleton block) or append/edit a declared row.
//!
//! `generate` is `add` with a key: it creates or adopts the identity seed
//! through the schedulers' own loaders (`advertise::load_or_create_keys`,
//! `nodeinfo::load_or_create_key` — no second key format, no second directory
//! rule) and answers the public identity (`node_id`, `public_key`, MeshCore's
//! `path_hash`, the key path, whether this call created the file). The key is
//! made **after** the candidate validates and **before** the file moves, so an
//! invalid existing key refuses with the daemon's own reason and neither file
//! moves; the seed itself never crosses any answer.
//!
//! An auto-named row never lands on an orphaned seed: ids whose derived key
//! file already exists are skipped, so remove→generate mints a **fresh**
//! identity instead of re-adopting the removed row's (fadeface, 2026-12-21 —
//! the regenerate answered with the same 0x78-colliding node the remove was
//! meant to escape). And an answer that says `created: false` carries a
//! warning: the identity was reused, not new, with the remedy named.
//!
//! The rules mirror [`super::advert_api`]: the file on disk is the base, the
//! candidate goes through [`super::config_api::check`], the write is the single
//! `write_toml` path, a refusal carries `new_toml` + `diff`, and no secret ever
//! crosses (the `key` is a path, never a key). Removing an entity leaves its
//! carrier **dormant, not invalid** — the same semantics a removed slot has.
//!
//! And a write that moved the file **applies itself**: [`super::config_api::park_reload`]
//! parks the daemon's own cooperative reload, so the operator's one action is
//! write + arm, and the answer says `restarting`. A candidate refused by the
//! validator wrote nothing and parks nothing.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value as TValue};

use super::advert_api::{error, matches_running, restart_required, scrub_base};
use super::channels_api::{scrub, secrets_in};
use super::config_api::{check, park_reload, reload_wanted, restart_note, write_toml};
use super::slots_api::{disk_text, unified_diff};
use super::Api;
use crate::config::Config;

/// The body of `POST /api/config/identities`. `action` defaults to `set`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    action: Option<String>,
    id: Option<String>,
    kind: Option<String>,
    enabled: Option<bool>,
    name: Option<String>,
    adv_type: Option<String>,
    long_name: Option<String>,
    short_name: Option<String>,
    key: Option<String>,
    interval_s: Option<u64>,
    lat: Option<f64>,
    lon: Option<f64>,
    alt_m: Option<i32>,
    precision_bits: Option<u32>,
    /// Absent means: reload the run with what was just written, so the identity
    /// this write armed is actually broadcasting. `false` writes the file and
    /// leaves the run alone, for a caller staging several writes behind one
    /// reload. A `[[radios]]` fabric parks nothing either way — one process
    /// serves every radio — which is what keeps a page offering its own restart.
    #[serde(default = "reload_wanted")]
    restart: bool,
}

const LEGACY: [&str; 3] = ["mc_advertise", "nodeinfo", "position"];

fn is_legacy(kind: &str) -> bool {
    LEGACY.contains(&kind)
}

fn put_str(table: &mut Table, key: &str, v: &str) {
    table.insert(key, Item::Value(TValue::from(v.to_string())));
}
fn put_bool(table: &mut Table, key: &str, v: bool) {
    table.insert(key, Item::Value(TValue::from(v)));
}
fn put_int(table: &mut Table, key: &str, v: i64) {
    table.insert(key, Item::Value(TValue::from(v)));
}
fn put_f64(table: &mut Table, key: &str, v: f64) {
    table.insert(key, Item::Value(TValue::from(v)));
}

/// `POST /api/config/identities` — the CRUD route for named identity entities.
pub async fn post_identities(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    let req: Body = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "body must be JSON with an \"action\" (add|generate|set|enable|disable|remove), an \"id\", and the entity's fields: {e}"
                ),
            )
        }
    };
    let action = req.action.as_deref().unwrap_or("set");
    if !matches!(
        action,
        "add" | "generate" | "set" | "enable" | "disable" | "remove"
    ) {
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "action {action:?} is not one of add | generate | set | enable | disable | remove"
            ),
        );
    }

    let Some(path) = api.running.source.as_deref() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write: identities belong in one — start the \
             daemon from a file, or use POST /api/config/apply",
        );
    };
    let base = match disk_text(&api).or_else(|| api.running_text.clone()) {
        Some(text) => text,
        None => {
            return error(
                StatusCode::CONFLICT,
                "this run has no config file to write: identities belong in a file",
            )
        }
    };
    let mut doc: DocumentMut = match base.parse() {
        Ok(d) => d,
        Err(e) => {
            return error(
                StatusCode::CONFLICT,
                format!(
                    "the file no longer parses ({e}): fix it by hand, or replace it with \
                     POST /api/config/apply"
                ),
            )
        }
    };

    let id = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let kind = req.kind.as_deref().map(str::trim).filter(|s| !s.is_empty());
    // The id an `add` actually wrote: the caller may not have named one, and the
    // answer has to describe the row that exists, not the one that was asked for.
    let mut created: Option<String> = None;

    if action == "add" || action == "generate" {
        let kind = match kind {
            Some(k @ ("mc_advertise" | "nodeinfo" | "position")) => k,
            Some(k) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    format!("kind {k:?} is not one of mc_advertise | nodeinfo | position for add"),
                )
            }
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "add needs a \"kind\" (mc_advertise | nodeinfo | position)",
                )
            }
        };
        // `generate` makes a key, and both refusals come before one exists: a
        // position is a property of the radio with no identity of its own, and
        // a nameless MeshCore advert is refused by every peer — a key made for
        // that row would be an identity no node can display.
        if action == "generate" {
            if kind == "position" {
                return error(
                    StatusCode::BAD_REQUEST,
                    "generate needs an identity key — a position has none",
                );
            }
            if kind == "mc_advertise" && req.name.as_deref().map(str::trim).unwrap_or("").is_empty()
            {
                return error(StatusCode::BAD_REQUEST, "a MeshCore advert needs a name");
            }
        }
        // A position is a property of the radio, not a second voice on the air, so
        // one is allowed and a second is refused here with the remedy — rather than
        // adding a row whose only effect is to shadow the position in use.
        if kind == "position" {
            if req.lat.is_none() || req.lon.is_none() {
                return error(
                    StatusCode::BAD_REQUEST,
                    "a position identity needs \"lat\" and \"lon\" (degrees)",
                );
            }
            let legacy_on = doc
                .get("position")
                .and_then(|i| i.as_table())
                .and_then(|t| t.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let declared = doc
                .get("identities")
                .and_then(|it| it.as_array_of_tables())
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|t| t.get("kind").and_then(|v| v.as_str()) == Some("position"))
                });
            if legacy_on || declared {
                return error(
                    StatusCode::CONFLICT,
                    "this run already has a position: edit it instead of adding a second \
                     (one position per radio)",
                );
            }
        }
        if doc
            .get("identities")
            .and_then(|it| it.as_array_of_tables())
            .is_none()
        {
            doc["identities"] = Item::ArrayOfTables(ArrayOfTables::new());
        }
        // The seed derivation the route must know before the row exists, read
        // from the document being written (`cfg` is parsed after this branch):
        // an auto-named id whose derived key file is already on disk would have
        // `generate` adopt that orphan — handing back the identity the operator
        // just removed (fadeface, 2026-12-21: the regenerate answered with the
        // same 0x78-colliding node the remove was meant to escape).
        let state_path: Option<String> = doc
            .get("state")
            .and_then(|s| s.as_table())
            .and_then(|t| t.get("path"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let arr = doc["identities"]
            .as_array_of_tables_mut()
            .expect("ensured above");
        let id = match id {
            // The three kind names ARE ids in this API: the built-in identity of
            // each kind answers to its kind name (`is_legacy`), so a declared row
            // that took one would be indistinguishable from the table — a picker
            // and a `set` could not tell which of the two they were addressing.
            Some(i) => {
                if crate::config::identity_label(i).is_some() {
                    return error(
                        StatusCode::BAD_REQUEST,
                        format!(
                            "id {i:?} is the built-in identity's name — edit it, or pick \
                             another id"
                        ),
                    );
                }
                i.to_string()
            }
            None => {
                // An auto-named id must not land on a seed that already exists:
                // a removed row leaves its key behind (a key outlives its row),
                // and `generate` adopts an existing seed — which once handed the
                // operator the very identity they removed. Skip ids already in
                // the array and ids whose derived seed file is on disk; an
                // explicit `key` names the seed itself, so there is nothing to
                // skip and the adoption warning below is the honest answer.
                let base = arr.len() + 1;
                let mut n = base;
                loop {
                    let candidate = format!("{kind}-{n}");
                    let row_taken = arr
                        .iter()
                        .any(|t| t.get("id").and_then(|v| v.as_str()) == Some(candidate.as_str()));
                    let seed_taken = req.key.is_none()
                        && crate::config::derived_key_path(kind, &candidate, state_path.as_deref())
                            .is_some_and(|p| p.exists());
                    if !row_taken && !seed_taken {
                        break candidate;
                    }
                    n += 1;
                    if n > base + 63 {
                        // Exhausted: hand back the candidate and let the 409 or
                        // the adoption warning say which door it walked into.
                        break candidate;
                    }
                }
            }
        };
        if arr
            .iter()
            .any(|t| t.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))
        {
            return error(
                StatusCode::CONFLICT,
                format!("an identity with id {id:?} already exists"),
            );
        }
        let mut row = Table::new();
        put_str(&mut row, "id", &id);
        put_str(&mut row, "kind", kind);
        put_bool(&mut row, "enabled", req.enabled.unwrap_or(true));
        // A row the caller did not give a cadence gets **its kind's** default, the
        // same number the built-in table arms (`[mc_advertise]` an hour, `[nodeinfo]`
        // 15 minutes, `[position]` firmware's stationary raise). A number chosen here
        // would be a second schedule for the same identity, and it would disagree
        // with the table the row sits beside.
        let interval = req
            .interval_s
            .unwrap_or_else(|| crate::config::default_interval_for_kind(kind));
        put_int(&mut row, "interval_s", interval as i64);
        if let Some(k) = &req.key {
            put_str(&mut row, "key", k);
        }
        match kind {
            "mc_advertise" => {
                if let Some(n) = &req.name {
                    put_str(&mut row, "name", n);
                }
                if let Some(t) = &req.adv_type {
                    put_str(&mut row, "type", t);
                }
            }
            "nodeinfo" => {
                if let Some(n) = &req.long_name {
                    put_str(&mut row, "long_name", n);
                }
                if let Some(s) = &req.short_name {
                    put_str(&mut row, "short_name", s);
                }
            }
            // A position's whole content is its coordinates: an `add` that dropped
            // them would write an entity that broadcasts nothing.
            _ => {
                if let Some(v) = req.lat {
                    put_f64(&mut row, "lat", v);
                }
                if let Some(v) = req.lon {
                    put_f64(&mut row, "lon", v);
                }
                if let Some(v) = req.alt_m {
                    put_int(&mut row, "alt_m", v as i64);
                }
                if let Some(v) = req.precision_bits {
                    put_int(&mut row, "precision_bits", v as i64);
                }
            }
        }
        arr.push(row);
        created = Some(id);
    } else {
        let id = match id {
            Some(i) => i,
            None => return error(StatusCode::BAD_REQUEST, "this action needs an \"id\""),
        };
        let mut found = false;
        if let Some(arr) = doc
            .get_mut("identities")
            .and_then(|it| it.as_array_of_tables_mut())
        {
            if let Some(row) = arr
                .iter_mut()
                .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(id))
            {
                found = true;
                apply_edit(row, &req, action);
            }
            if action == "remove" && found {
                arr.retain(|t| t.get("id").and_then(|v| v.as_str()) != Some(id));
            }
        }
        if !found && is_legacy(id) {
            if let Some(table) = doc.get_mut(id).and_then(|it| it.as_table_mut()) {
                found = true;
                if action == "remove" {
                    put_bool(table, "enabled", false);
                } else {
                    apply_edit(table, &req, action);
                }
            }
        }
        if !found {
            return error(
                StatusCode::CONFLICT,
                format!("no identity with id {id:?} exists"),
            );
        }
        if action == "remove" {
            detach_slot_identity(&mut doc, id);
        }
    }

    let new = doc.to_string();
    let secrets = secrets_in(&base, &new);
    let (changed, diff) = unified_diff(&base, &new);

    let (cfg, mut warnings) = match check(&new) {
        Ok(ok) => ok,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": scrub(&e, &secrets),
                    "changed": changed,
                    "new_toml": scrub(&new, &secrets),
                    "diff": scrub(&diff, &secrets),
                })),
            )
                .into_response();
        }
    };

    // A write that leaves relaying with no stamp to carry is DORMANT, not
    // broken — the engine drops every unstamped forward, so nothing storms —
    // but this route is where an operator most often causes it: removing,
    // switching off, or generating-but-leaving-unassigned the MeshCore
    // identity `path_hash = "auto"` resolves from. The stamp needs an enabled
    // advert a slot CARRIES (a declared row must not borrow the first slot of
    // its kind), so the answer says so: the radio hears and decodes but does
    // not repeat until one is armed and assigned on a slot.
    let stamp_carried = cfg
        .identity_entities()
        .iter()
        .any(|e| e.kind == "mc_advertise" && e.enabled && cfg.identity_egress_id(&e.id).is_some());
    if cfg.any_mc_slot_relaying() && cfg.mc_relay.path_hash_is_auto() && !stamp_carried {
        warnings.push(
            "MeshCore relay is dormant — no MeshCore advert identity is armed on \
             a slot to stamp with, so frames are heard, not repeated. Add or \
             assign one to arm it."
                .to_string(),
        );
    }

    if !changed {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "data": {
                    "written": Value::Null,
                    "backup": Value::Null,
                    "changed": false,
                    "restart_required": restart_required(&api, &base, false),
                    // Nothing moved, so there is nothing to arm and — the point of
                    // this field — nothing reloading either. A button pressed twice
                    // must not buy a radio gap.
                    "restarting": false,
                    "matches_running": matches_running(&api, &base),
                    "new_toml": scrub_base(&base),
                    "diff": "",
                    "warnings": [],
                    "note": "No changes",
                    "entity": entity_view(&cfg, req.id.as_deref().or(created.as_deref())),
                    "removed": Value::Null,
                    // `generate` always writes a new row, so this arm is unreachable
                    // for it; the field keeps one shape across every action.
                    "identity": Value::Null,
                }
            })),
        )
            .into_response();
    }

    // `generate` is the one action that touches a key file, and it runs through
    // the schedulers' own loaders: an existing key is adopted (`created: false`),
    // a missing one is created 0600 through the same format and directory rule
    // the daemon arms from. It happens **after** the candidate validated and
    // **before** the file moves, so an invalid existing key refuses here with
    // the daemon's own reason and neither file moves.
    let mut identity = Value::Null;
    if action == "generate" {
        let row_id = created
            .as_deref()
            .expect("generate always names the row it wrote");
        let entity = cfg
            .identities
            .iter()
            .find(|e| e.id == row_id)
            .expect("the candidate carries the row just written");
        let path = entity
            .key_path(cfg.state.path.as_deref())
            .expect("advert and nodeinfo entities always resolve a key path");
        identity = match entity.kind.as_str() {
            "mc_advertise" => {
                let (keys, made) = match crate::advertise::load_or_create_keys(&path) {
                    Ok(ok) => ok,
                    Err(e) => return key_refusal(&e, &secrets, changed, &new, &diff),
                };
                json!({
                    "node_id": keys.node_id(),
                    "public_key": super::config_api::hex_bytes(&keys.pubkey()),
                    "path_hash": super::config_api::hex_bytes(&keys.path_hash()),
                    "key_path": path.display().to_string(),
                    "created": made,
                })
            }
            "nodeinfo" => {
                let (ident, made) = match crate::nodeinfo::load_or_create_key(&path) {
                    Ok(ok) => ok,
                    Err(e) => return key_refusal(&e, &secrets, changed, &new, &diff),
                };
                json!({
                    "node_id": ident.node_id(),
                    "public_key": super::config_api::hex_bytes(&ident.public_key()),
                    // The flood-path stamp is MeshCore's; a nodeinfo has none.
                    "path_hash": Value::Null,
                    "key_path": path.display().to_string(),
                    "created": made,
                })
            }
            other => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("generate reached an unexpected kind {other:?}"),
                )
            }
        };
        // A generated row that adopted a seed did not mint a new identity —
        // say so where the operator will read it. The auto-named scan above
        // keeps the common flow off this arm; an explicit `id` or `key`
        // landing on an existing seed is the deliberate case, and the answer
        // must never read as "here is your new identity" while it carries the
        // seed's old node id.
        if identity.get("created").and_then(|v| v.as_bool()) == Some(false) {
            let key_at = identity
                .get("key_path")
                .and_then(|v| v.as_str())
                .unwrap_or("the key file");
            let node = identity
                .get("node_id")
                .and_then(|v| v.as_str())
                .unwrap_or("that node");
            warnings.push(format!(
                "generate reused the existing key at {key_at} — node {node} is the \
                 seed's, not new; delete that file, or name another key, and generate \
                 again to mint a fresh identity"
            ));
        }
    }

    let previous = (!base.is_empty()).then_some(base.as_str());
    let report = match write_toml(std::path::Path::new(path), &new, previous) {
        Ok(r) => r,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if let Some(w) = report.warning {
        warnings.push(w);
    }

    // The file moved, so the run follows it — unless the caller staged the write
    // or this is a fabric, and `park_reload` is the one place that weighs both.
    // It parks the request `POST /api/restart` parks: the route never touches the
    // radio, and the scan loop leaves through its own cooperative exit.
    let restarting = park_reload(&api, true, changed, req.restart);
    // The verbs are the operator's, not the scheduler's: what they touched and
    // whether it is broadcasting. `remove` keeps its sentence even mid-reload —
    // it states what a removed identity IS (dormant, not invalid), not something
    // the operator still has to do, so there is nothing for a reload to replace.
    let note = match action {
        "remove" => "identity removed — it is no longer assigned to a slot".to_string(),
        "add" => restart_note(
            restarting,
            "identity added — restart to start this identity",
        ),
        "generate" => restart_note(
            restarting,
            "identity generated — restart to start this identity",
        ),
        "enable" => restart_note(restarting, "restart to start broadcasting"),
        "disable" => restart_note(restarting, "restart to stop broadcasting"),
        _ => restart_note(restarting, "restart to apply the identity change"),
    };

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "written": scrub(&report.written, &secrets),
                "backup": scrub(&report.backup, &secrets),
                "changed": true,
                "restart_required": restart_required(&api, &new, true),
                // Present in both arms, and true only when THIS write parked the
                // reload: a page watches this field, not `restart_required`, to
                // decide whether to keep asking for a restart.
                "restarting": restarting,
                "matches_running": matches_running(&api, &new),
                "new_toml": scrub(&new, &secrets),
                "diff": scrub(&diff, &secrets),
                "warnings": warnings,
                "note": note,
                "entity": entity_view(&cfg, req.id.as_deref().or(created.as_deref())),
                "removed": if action == "remove" { json!({"id": req.id}) } else { Value::Null },
                // `generate` only: the public identity the key now holds. Null
                // for every other action — they never touch a key file.
                "identity": identity,
            }
        })),
    )
        .into_response()
}

/// Drop every reference to an identity id from the slot tables. A slot that
/// carries an identity would otherwise keep `identities = ["that-id"]` after
/// the entity is removed, and validation refuses the candidate as a dangling
/// reference — the operator reads that as "Remove does nothing".
fn detach_slot_identity(doc: &mut DocumentMut, id: &str) {
    fn strip(table: &mut Table, id: &str) {
        let mut drop_list = false;
        if let Some(item) = table.get_mut("identities") {
            if let Some(list) = item.as_array_mut() {
                list.retain(|value| value.as_str() != Some(id));
                drop_list = list.is_empty();
            }
        }
        if drop_list {
            table.remove("identities");
        }
        if table.get("identity").and_then(|item| item.as_str()) == Some(id) {
            table.remove("identity");
        }
    }

    if let Some(table) = doc.get_mut("slot").and_then(|item| item.as_table_mut()) {
        strip(table, id);
    }
    if let Some(slots) = doc
        .get_mut("slots")
        .and_then(|item| item.as_array_of_tables_mut())
    {
        for table in slots.iter_mut() {
            strip(table, id);
        }
    }
}

/// Apply the body's fields to one entity table (a declared row or a legacy
/// singleton block). `enable`/`disable` move only `enabled`.
fn apply_edit(table: &mut Table, req: &Body, action: &str) {
    if action == "enable" || action == "disable" {
        put_bool(table, "enabled", action == "enable");
        return;
    }
    if let Some(v) = req.enabled {
        put_bool(table, "enabled", v);
    }
    if let Some(v) = req.interval_s {
        put_int(table, "interval_s", v as i64);
    }
    if let Some(v) = &req.key {
        put_str(table, "key", v);
    }
    if let Some(v) = &req.name {
        put_str(table, "name", v);
    }
    if let Some(v) = &req.adv_type {
        put_str(table, "type", v);
    }
    if let Some(v) = &req.long_name {
        put_str(table, "long_name", v);
    }
    if let Some(v) = &req.short_name {
        put_str(table, "short_name", v);
    }
    if let Some(v) = req.lat {
        put_f64(table, "lat", v);
    }
    if let Some(v) = req.lon {
        put_f64(table, "lon", v);
    }
    if let Some(v) = req.alt_m {
        put_int(table, "alt_m", v as i64);
    }
    if let Some(v) = req.precision_bits {
        put_int(table, "precision_bits", v as i64);
    }
}

/// The entity as the editor reads it after the write, or null when the id is
/// gone (a remove).
fn entity_view(cfg: &Config, id: Option<&str>) -> Value {
    match id.and_then(|i| cfg.identity_entities().into_iter().find(|e| e.id == i)) {
        Some(e) => super::config_api::identity_entity_json(cfg, &e),
        None => Value::Null,
    }
}

/// A `generate` refusal from the key loaders: the daemon's own reason (an
/// invalid existing key, a key file it cannot write) in the route's standard
/// refusal shape, so the page reads it like every other refusal and the file
/// it would have written stays available to fix by hand. Nothing has moved —
/// the key loaders ran before the write — and the seed never appears in it.
fn key_refusal(
    e: &anyhow::Error,
    secrets: &[String],
    changed: bool,
    new: &str,
    diff: &str,
) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "ok": false,
            "error": scrub(&format!("{e:#}"), secrets),
            "changed": changed,
            "new_toml": scrub(new, secrets),
            "diff": scrub(diff, secrets),
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Shared;
    use http_body_util::BodyExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    /// A two-slot plan with both identity tables **off**, so `enable` is a real
    /// change and `disable`/`remove` have something to act on. `__DIR__` becomes a
    /// directory only this run uses, so the default identity-key path beside
    /// `[state] path` cannot collide with another test or with a real key.
    const BASE: &str = r#"[device]
name = "identities bench"

[radio]
backend = "sim"
[radio.sim]
medium = "identities-api"

[slot]
name = "longfast-us"
protocol = "meshtastic"
freq_hz = 906875000
sf = 11
bw_khz = 250
cr = 5

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5

[state]
path = "__DIR__/state.json"

[nodeinfo]
enabled = false
long_name = "identities bench"
short_name = "IDB"

[mc_advertise]
enabled = true
name = "identities bench"

[web]
listen = "127.0.0.1:0"
"#;

    /// A MeshCore repeater whose advert identity is a **declared** entity rather
    /// than the legacy table, with `[mc_relay] path_hash = "auto"` taking our
    /// flood stamp from it. `validate` used to read only `[mc_advertise].enabled`
    /// here, so this file refused to load at all — and because every identity
    /// write revalidates the whole file, the operator's add and remove both
    /// answered the relay's refusal instead of doing what was asked.
    ///
    /// The slot **carries** the row (`identities = ["mc-main"]`), because that
    /// is what makes the claim true: a declared entity no slot references is
    /// dormant — it "must not borrow the first slot of its kind" — and a
    /// dormant advert provides no stamp for `auto` to read.
    const MC_RELAY: &str = r#"[device]
name = "mc relay bench"

[radio]
backend = "sim"
[radio.sim]
medium = "identities-mc-relay"

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5
identities = ["mc-main"]

[state]
path = "__DIR__/state.json"

[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"

[[identities]]
id = "mc-main"
kind = "mc_advertise"
name = "bench one"

[web]
listen = "127.0.0.1:0"
"#;

    /// The deployed bench's shape: the identity is the **legacy table** and
    /// `[mc_relay] path_hash = "auto"` stamps repeats with its key prefix. This is
    /// the file the operator was editing when adding an identity answered a relay
    /// refusal — and the file where an added row must not become the run's own
    /// identity.
    const LEGACY_RELAY: &str = r#"[device]
name = "legacy relay bench"

[radio]
backend = "sim"
[radio.sim]
medium = "identities-legacy-relay"

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5

[state]
path = "__DIR__/state.json"

[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"

[mc_advertise]
enabled = true
name = "bench legacy"

[nodeinfo]
enabled = false

[web]
listen = "127.0.0.1:0"
"#;

    /// A run that really was started from a file: these routes write it, and
    /// `Api::new` reads the armed text back from `Config::source`, so both halves
    /// can only be graded by having one.
    struct Run {
        path: PathBuf,
        dir: PathBuf,
    }

    impl Run {
        fn new(text: &str) -> Self {
            let root = std::env::temp_dir();
            let dir = root.join(format!(
                "rr-identities-{}-{}",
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
            let cfg = crate::config::load(&self.path).expect("the file loads and validates");
            let shared = Arc::new(Shared::new("web", vec![]));
            shared.set_monitor(false);
            Arc::new(Api::new(shared, &cfg))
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

    async fn post_now(api: &Arc<Api>, body: &str) -> (StatusCode, Value) {
        let resp = post_identities(
            State(api.clone()),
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

    /// Post with `"restart": false` filled in when the test did not name it, so a
    /// test grading the file's text or a refusal never parks a reload it does not
    /// intend to take. [`post_now`] sends the body verbatim, which is how the
    /// production default (reload) is graded.
    async fn post(api: &Arc<Api>, body: &str) -> (StatusCode, Value) {
        let staged = serde_json::from_str::<Value>(body)
            .ok()
            .filter(|v| v.is_object())
            .map(|mut v| {
                v.as_object_mut()
                    .unwrap()
                    .entry("restart".to_string())
                    .or_insert_with(|| json!(false));
                v.to_string()
            });
        post_now(api, staged.as_deref().unwrap_or(body)).await
    }

    /// The default is the feature: enabling a broadcast is not something the
    /// operator still has to make happen. The route wrote the table and parked the
    /// same cooperative reload `POST /api/restart` parks; the loop is what leaves.
    #[tokio::test]
    async fn an_identity_write_reloads_the_run_without_being_asked() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();

        let (status, v) = post_now(
            &api,
            r#"{"action":"enable","id":"nodeinfo","kind":"nodeinfo"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true, "{d}");
        assert_eq!(d["restarting"], true, "{d}");
        assert_eq!(d["note"], "restarting", "{d}");
        assert_eq!(d["restart_required"], true, "not armed yet: {d}");
        assert_eq!(d["entity"]["enabled"], true, "the entity is the new one");
        let written = run.text();
        assert!(
            written.contains("enabled = true"),
            "the table moved: {written}"
        );
        assert_ne!(written, before);
        assert_eq!(
            crate::web::config_api::take_parked_restart(&api.shared).await,
            Some(crate::restart::Target::Same),
            "the loop is what reloads, and it was asked"
        );
    }

    /// The opt-out keeps the route's own clause, because with nothing parked that
    /// clause is the whole answer to "when does this start broadcasting".
    #[tokio::test]
    async fn a_staged_identity_write_writes_the_file_and_parks_nothing() {
        let run = Run::new(BASE);
        let api = run.api();

        let (status, v) = post(&api, r#"{"action":"enable","id":"nodeinfo"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true, "{d}");
        assert_eq!(d["restarting"], false, "{d}");
        assert_eq!(d["note"], "restart to start broadcasting", "{d}");
        assert!(run.text().contains("enabled = true"), "the file moved");
        assert_eq!(api.shared.take_restart(), None, "staged, not parked");
    }

    /// A button pressed twice is not a radio gap. The no-op arm parks nothing even
    /// with `restart` left at its default — which is the case this field exists to
    /// make visible, because `restart_required` is about the file and `restarting`
    /// is about what this write did.
    #[tokio::test]
    async fn an_identity_write_that_changed_nothing_parks_no_reload() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();

        let (status, v) = post_now(&api, r#"{"action":"disable","id":"nodeinfo"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false, "{v}");
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(v["data"]["written"], Value::Null, "{v}");
        assert!(
            v["data"]["note"].as_str().unwrap().contains("No changes"),
            "{v}"
        );
        assert_eq!(run.text(), before, "the file must not move");
        assert_eq!(api.shared.take_restart(), None, "a no-op never reloads");
    }

    /// `remove` is the documented exception to the collapsed note: its sentence
    /// states what a removed identity **is** (its carrier is dormant, not invalid),
    /// which a reload does not replace. So the field says the run is reloading while
    /// the note keeps the fact.
    #[tokio::test]
    async fn a_removed_identity_keeps_its_sentence_while_the_run_reloads() {
        let run = Run::new(BASE);
        let api = run.api();

        let (status, v) = post_now(
            &api,
            r#"{"action":"remove","id":"mc_advertise","restart":true}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true, "{d}");
        assert_eq!(d["restarting"], true, "{d}");
        assert_eq!(
            d["note"], "identity removed — it is no longer assigned to a slot",
            "{d}"
        );
        let written = run.text();
        let adv = written
            .split("[mc_advertise]")
            .nth(1)
            .expect("the table is still there");
        assert!(
            adv.contains("enabled = false"),
            "a remove disables the legacy table: {written}"
        );
        assert_eq!(
            crate::web::config_api::take_parked_restart(&api.shared).await,
            Some(crate::restart::Target::Same)
        );
    }

    /// A refusal is the one answer that must never park a reload: the candidate
    /// never reached the file, so there is nothing new to arm, and a run that
    /// restarted on a rejected edit would be a radio gap for a typo.
    #[tokio::test]
    async fn a_refused_identity_edit_parks_nothing() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();

        // `kind` is what the validator gets to refuse: a declared row's kind is
        // fixed, and a name the MeshCore rules reject never reaches the file.
        let (status, v) = post_now(&api, r#"{"action":"add","kind":"not_a_kind"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(api.shared.take_restart(), None, "a refusal writes nothing");
        assert_eq!(run.text(), before);
    }

    /// The one run that never reloads itself: a `[[radios]]` fabric is one process
    /// serving every board, so a re-exec on one member's write would drop the
    /// others' scan state. The file still moves and `restart_required` still says
    /// so — and `restarting: false` is what makes a page keep its own restart
    /// control instead of waiting for a reload that will never come.
    #[tokio::test]
    async fn a_fabric_write_stages_because_no_single_member_owns_the_process() {
        let run = Run::new(BASE);
        let api = run.api();
        api.shared.set_fabric(true);

        let (status, v) = post_now(&api, r#"{"action":"enable","id":"nodeinfo"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true, "{d}");
        assert_eq!(d["restarting"], false, "a fabric never re-execs: {d}");
        assert_eq!(d["restart_required"], true, "{d}");
        assert_eq!(
            d["note"], "restart to start broadcasting",
            "the clause is the whole answer here: {d}"
        );
        assert!(run.text().contains("enabled = true"));
        assert_eq!(api.shared.take_restart(), None);
    }

    /// Editing the declared advert that carries the relay's stamp is a normal
    /// edit, and so is adding a second one. Both were refused before, because the
    /// candidate was checked against `[mc_advertise].enabled` — a table this file
    /// does not even have.
    #[tokio::test]
    async fn a_declared_advert_that_carries_the_relay_stamp_stays_editable() {
        let run = Run::new(MC_RELAY);
        let api = run.api(); // the regression: this file loads and validates

        let (status, v) = post(
            &api,
            r#"{"action":"set","id":"mc-main","name":"bench two"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert!(run.text().contains("bench two"), "{}", run.text());

        let (status, v) = post(
            &api,
            r#"{"action":"add","kind":"mc_advertise","id":"mc-two","name":"bench three"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "adding a second advert: {v}");
        assert_eq!(v["data"]["entity"]["kind"], "mc_advertise", "{v}");
        assert!(run.text().contains("mc-two"), "{}", run.text());
    }

    /// Switching off the only armed advert is allowed and leaves the relay
    /// **dormant** — it used to be the one write the relay refused, and that
    /// refusal bricked the remove→replace flow an operator must be able to
    /// finish. `path_hash = "auto"` has nothing left to read, the engine drops
    /// every unstamped forward, the file still loads and validates, and the
    /// answer carries a warning saying the relay went dormant.
    #[tokio::test]
    async fn disabling_the_last_advert_goes_dormant_not_refused() {
        let run = Run::new(MC_RELAY);
        let api = run.api();

        let (status, v) = post(&api, r#"{"action":"disable","id":"mc-main"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        let warnings = v["data"]["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("dormant")),
            "the answer says the relay went dormant: {v}"
        );
        assert!(run.text().contains("enabled = false"), "the file moved");

        // Dormancy is a state, not an error: the file still loads and validates,
        // the slot still asks to relay, and no advert is armed to stamp with.
        let cfg = crate::config::load(&run.path).expect("a dormant relay still loads");
        assert!(!cfg.mc_advert_armed(), "no advert is armed now");
        assert!(cfg.any_mc_slot_relaying(), "the slot still asks to relay");
    }

    /// The operator's own round-trip, on the file whose relay stamp resolves from
    /// the very identity being replaced: **remove** the MeshCore advert, then
    /// **generate** its replacement. Both writes must answer — this is the flow
    /// the old refusal bricked. Remove leaves the relay dormant (safe: the engine
    /// drops every unstamped forward, and the answer says so); generate arms the
    /// new identity and the file loads with `mc_advert_armed()` true again, so
    /// `path_hash = "auto"` has a stamp to read on the next restart.
    #[tokio::test]
    async fn removing_and_regenerating_the_relay_stamp_identity_round_trips() {
        let run = Run::new(MC_RELAY);
        let api = run.api();

        // Remove the identity the relay's `path_hash = "auto"` resolves from.
        let (status, v) = post(&api, r#"{"action":"remove","id":"mc-main"}"#).await;
        assert_eq!(status, StatusCode::OK, "remove must not be refused: {v}");
        let warnings = v["data"]["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("dormant")),
            "the answer says the relay went dormant: {v}"
        );
        let cfg = crate::config::load(&run.path).expect("the file still loads");
        assert!(!cfg.mc_advert_armed(), "nothing is armed to stamp with");

        // Generate its replacement: a new key, a new node id, armed and enabled.
        let (status, v) = post(
            &api,
            r#"{"action":"generate","kind":"mc_advertise","name":"bench replaced"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "generate must answer: {v}");
        assert_eq!(v["data"]["entity"]["enabled"], true, "generated on: {v}");
        // The generated row is enabled but NOT carried by a slot yet, so the
        // relay is still dormant — the answer says so, and the /slots
        // assignment (the wizard's next click) is what arms it.
        let warnings = v["data"]["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("dormant")),
            "generated but unassigned is still dormant: {v}"
        );
        let cfg = crate::config::load(&run.path).expect("the file still loads");
        assert!(cfg.mc_advert_armed(), "the new identity is armed");
        assert!(
            cfg.mc_relay.path_hash_is_auto(),
            "the file still asks for the identity stamp"
        );
    }

    /// The operator's own click, on the deployed bench's file: **Add an identity**
    /// (which sends `enabled: false`, because a nameless MeshCore advert is refused
    /// by every peer). Four things had to be true and were not: the write had to
    /// answer, the added row had not to silence the identity the run broadcasts
    /// with, the answer had to name the row it created, and the relay's stamp had
    /// to stay where it was.
    #[tokio::test]
    async fn adding_an_identity_off_adds_it_and_changes_nothing_else() {
        let run = Run::new(LEGACY_RELAY);
        let api = run.api();
        let before = run.text();

        let (status, v) = post(
            &api,
            r#"{"action":"add","kind":"mc_advertise","enabled":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "the add itself: {v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        let id = v["data"]["entity"]["id"].as_str().unwrap_or_default();
        assert_eq!(
            id, "mc_advertise-1",
            "the answer names what it created: {v}"
        );
        assert_eq!(v["data"]["entity"]["enabled"], false, "added off: {v}");

        let cfg = crate::config::load(&run.path).expect("the file still validates");
        assert!(
            cfg.mc_advert_armed(),
            "the identity the run already had is still armed"
        );
        assert_eq!(
            cfg.first_identity_entity("mc_advertise").unwrap().id,
            "mc_advertise",
            "and it is still the one the relay stamps with"
        );
        assert!(
            cfg.identity_entities().iter().any(|e| e.id == id),
            "the new row is there too"
        );
        assert!(
            !before.contains("[[identities]]") && run.text().contains("[[identities]]"),
            "the row was written"
        );

        // Naming it, then turning it on: both are ordinary writes.
        let (status, v) = post(
            &api,
            r#"{"action":"set","id":"mc_advertise-1","name":"bench second"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "naming it: {v}");
        let (status, v) = post(&api, r#"{"action":"enable","id":"mc_advertise-1"}"#).await;
        assert_eq!(status, StatusCode::OK, "turning it on: {v}");
        let cfg = crate::config::load(&run.path).expect("still valid");
        let armed = cfg.identity_entities();
        let adverts: Vec<&str> = armed
            .iter()
            .filter(|e| e.kind == "mc_advertise" && e.enabled)
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(
            adverts,
            ["mc_advertise", "mc_advertise-1"],
            "both broadcast"
        );
    }

    /// The legacy table stamps while it is on, and adding a declared row beside
    /// it warns nothing. Switching the built-in table off leaves the declared
    /// row enabled but **unassigned** — a declared row must be carried by a slot
    /// to stamp, and must not borrow the first slot of its kind — so the relay
    /// goes dormant and the answer says so. Removing that row too keeps it
    /// dormant. Neither is a refusal: that is the remove→replace flow the old
    /// bail bricked.
    #[tokio::test]
    async fn removing_the_last_stamping_advert_goes_dormant() {
        let run = Run::new(LEGACY_RELAY);
        let api = run.api();

        let (status, v) = post(
            &api,
            r#"{"action":"add","kind":"mc_advertise","id":"mc-two","name":"bench two"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let warnings = v["data"]["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            !warnings
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("dormant")),
            "the built-in table still stamps, so an additive write warns nothing: {v}"
        );

        // Disabling the built-in table leaves mc-two enabled but unassigned, so
        // the relay loses its stamp: dormant, and the answer says so. The
        // /slots assignment is what arms it.
        let (status, v) = post(&api, r#"{"action":"disable","id":"mc_advertise"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let warnings = v["data"]["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("dormant")),
            "mc-two is unassigned, so the relay is dormant: {v}"
        );

        // Removing mc-two now leaves nothing enabled at all: dormant, not refused.
        let (status, v) = post(&api, r#"{"action":"remove","id":"mc-two"}"#).await;
        assert_eq!(status, StatusCode::OK, "dormant, not refused: {v}");
        let warnings = v["data"]["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("dormant")),
            "the answer says the relay went dormant: {v}"
        );
        assert!(!run.text().contains("mc-two"), "removed: {}", run.text());

        // Still a valid config: dormancy loads and validates.
        let cfg = crate::config::load(&run.path).expect("a dormant relay still loads");
        assert!(!cfg.mc_advert_armed(), "no advert is armed now");
    }

    /// A MeshCore name is what a peer displays. `AdvertDataHelpers::isValidName`
    /// forbids `[ ] \ : , ? *` and `advert_data` **strips** them, so a name that
    /// trips the rule would make the file and the air disagree about who we are:
    /// refused, with the file untouched.
    #[tokio::test]
    async fn a_name_the_air_would_change_is_refused() {
        let run = Run::new(LEGACY_RELAY);
        let api = run.api();
        let before = run.text();

        for body in [
            r#"{"action":"add","kind":"mc_advertise","id":"mc-bad","name":"a[b]c"}"#,
            r#"{"action":"add","kind":"mc_advertise","id":"mc-bad","name":"a,b"}"#,
        ] {
            let (status, v) = post(&api, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {v}");
            assert!(
                v["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("isValidName"),
                "says which rule: {v}"
            );
        }
        assert_eq!(run.text(), before, "a refusal leaves the file alone");
    }

    /// One position per radio: `[position]` counts, and so does an added row. A
    /// second one would have this node advertise two different places.
    #[tokio::test]
    async fn a_second_position_is_refused_and_a_lone_one_is_written() {
        let run = Run::new(LEGACY_RELAY);
        let api = run.api();

        let (status, v) = post(
            &api,
            r#"{"action":"add","kind":"position","id":"home","lat":48.8584,"lon":2.2945}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "the first position: {v}");
        assert_eq!(v["data"]["entity"]["kind"], "position", "{v}");

        let (status, v) = post(
            &api,
            r#"{"action":"add","kind":"position","id":"work","lat":45.0,"lon":1.0}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "one per radio: {v}");

        // An `add` that would broadcast nothing is refused before the row exists.
        let (status, v) = post(&api, r#"{"action":"add","kind":"position","id":"nowhere"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "needs coordinates: {v}");
    }

    /// The three kind names are the built-in identities' ids in every view and in
    /// this route, so a row that took one could not be told apart from the table.
    #[tokio::test]
    async fn an_id_that_names_a_built_in_identity_is_refused() {
        let run = Run::new(LEGACY_RELAY);
        let api = run.api();
        let before = run.text();

        let (status, v) = post(
            &api,
            r#"{"action":"add","kind":"nodeinfo","id":"nodeinfo"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(run.text(), before, "nothing was written");

        // …and a hand-written file that does it is refused at startup, naming the row.
        let mut doc = before;
        doc.push_str("\n[[identities]]\nid = \"nodeinfo\"\nkind = \"nodeinfo\"\nlong_name = \"x\"\nshort_name = \"X\"\n");
        let path = run.path.with_extension("collision.toml");
        std::fs::write(&path, doc).expect("write the hand-edited file");
        let err = crate::config::load(&path)
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("built-in identity's name"), "{err}");
        let _ = std::fs::remove_file(&path);
    }

    /// The seed line of a key file — the last non-comment, non-empty line, the
    /// shape [`rustmesh_meshcore::identity::format_seed_file`] and
    /// [`rustmesh_meshtastic::identity::format_secret_file`] both write. What a test
    /// asserts never appears in an answer.
    fn seed_line(path: &std::path::Path) -> String {
        let text = std::fs::read_to_string(path).expect("the key file");
        text.lines()
            .rev()
            .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .expect("a seed line")
            .trim()
            .to_string()
    }

    /// `generate` is the one identity action that makes a key: the row lands
    /// enabled with the default path beside `[state]`, the key file is created
    /// 0600, and the answer carries the public identity — never the seed.
    #[tokio::test]
    async fn generate_writes_the_row_and_the_key_and_answers_the_public_identity() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();

        let (status, v) = post(
            &api,
            r#"{"action":"generate","kind":"mc_advertise","name":"gen bench"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true, "{d}");
        assert_eq!(d["entity"]["id"], "mc_advertise-1", "{d}");
        assert_eq!(d["entity"]["enabled"], true, "generated on: {d}");
        assert_eq!(d["entity"]["name"], "gen bench", "{d}");

        let id = d["identity"]["node_id"].as_str().unwrap_or_default();
        assert_eq!(id.len(), 6, "a MeshCore node id is three bytes: {d}");
        assert!(
            id.chars().all(|c| c.is_ascii_hexdigit()),
            "hex, the form /api/status uses: {d}"
        );
        let pk = d["identity"]["public_key"].as_str().unwrap_or_default();
        assert_eq!(pk.len(), 64, "{d}");
        assert_eq!(
            d["identity"]["path_hash"].as_str().unwrap_or_default(),
            id,
            "the stamp is the id's own bytes"
        );
        assert_eq!(d["identity"]["created"], true, "{d}");

        // The row is in the file, and the default key path is derived, not pinned.
        let written = run.text();
        assert!(written.contains("[[identities]]"), "{written}");
        assert!(written.contains(r#"id = "mc_advertise-1""#), "{written}");
        assert!(written.contains(r#"name = "gen bench""#), "{written}");
        assert!(
            !written.contains("key ="),
            "the default path stays derived: {written}"
        );

        // The key file exists beside `[state] path`, private, and the answer
        // never carried the seed.
        let key_path = run.dir.join("mc-identity-mc_advertise-1.key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&key_path)
                .expect("the key was created")
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "a private key stays 0600");
        }
        assert_eq!(
            d["identity"]["key_path"].as_str().unwrap_or_default(),
            key_path.display().to_string()
        );
        let served = v.to_string();
        assert!(
            !served.contains(&seed_line(&key_path)),
            "the seed never crosses: {served}"
        );
        assert_ne!(written, before);
        assert_eq!(api.shared.take_restart(), None, "staged, not parked");
    }

    /// A nodeinfo needs no name: the row broadcasts the `[device] name` (and
    /// its first four bytes) the config already derives, and the answer
    /// carries the `!xxxxxxxx` id and the Curve25519 public key — no path
    /// hash, which is MeshCore's. An unstaged generate also parks the reload
    /// like every other write here.
    #[tokio::test]
    async fn generate_makes_a_nodeinfo_with_the_device_name_and_no_path_hash() {
        let run = Run::new(BASE);
        let api = run.api();

        let (status, v) = post_now(&api, r#"{"action":"generate","kind":"nodeinfo"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["entity"]["id"], "nodeinfo-1", "{d}");
        assert_eq!(
            d["entity"]["long_name"].as_str().unwrap_or_default(),
            "identities bench",
            "the [device] name stands in: {d}"
        );
        let id = d["identity"]["node_id"].as_str().unwrap_or_default();
        assert!(
            id.starts_with('!') && id.len() == 9,
            "the !xxxxxxxx form: {d}"
        );
        assert_eq!(
            d["identity"]["public_key"]
                .as_str()
                .unwrap_or_default()
                .len(),
            64,
            "{d}"
        );
        assert_eq!(
            d["identity"]["path_hash"],
            Value::Null,
            "MeshCore only: {d}"
        );
        assert_eq!(d["identity"]["created"], true, "{d}");

        let key_path = run.dir.join("mt-identity-nodeinfo-1.key");
        assert!(key_path.exists(), "the key was created beside [state]");
        assert_eq!(
            d["identity"]["key_path"].as_str().unwrap_or_default(),
            key_path.display().to_string()
        );
        assert!(
            !v.to_string().contains(&seed_line(&key_path)),
            "the secret never crosses"
        );

        // The same restarting rules as every other write: unstaged, it parked.
        assert_eq!(d["restarting"], true, "{d}");
        assert_eq!(d["note"], "restarting", "{d}");
        assert_eq!(
            crate::web::config_api::take_parked_restart(&api.shared).await,
            Some(crate::restart::Target::Same)
        );
    }

    /// Generating twice over one key file adopts it: the second answer says
    /// `created: false` and carries the same node id — the key is the identity,
    /// not the row.
    #[tokio::test]
    async fn generate_reuses_an_existing_key_and_says_so() {
        let run = Run::new(BASE);
        let api = run.api();
        let key = run.dir.join("shared.key");
        let body = |id: &str| {
            format!(
                r#"{{"action":"generate","kind":"mc_advertise","id":"{id}","name":"gen bench","key":"{}"}}"#,
                key.display()
            )
        };

        let (status, v) = post(&api, &body("mc-a")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["identity"]["created"], true, "{v}");
        let first_id = v["data"]["identity"]["node_id"]
            .as_str()
            .unwrap()
            .to_string();
        let first_pk = v["data"]["identity"]["public_key"]
            .as_str()
            .unwrap()
            .to_string();

        let (status, v) = post(&api, &body("mc-b")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["identity"]["created"], false, "the key existed: {v}");
        assert_eq!(
            d["identity"]["node_id"].as_str().unwrap(),
            first_id,
            "same key, same node"
        );
        assert_eq!(d["identity"]["public_key"].as_str().unwrap(), first_pk);
        assert_eq!(
            d["identity"]["key_path"].as_str().unwrap(),
            key.display().to_string()
        );
        assert!(
            !run.dir.join("mc-identity-mc-a.key").exists()
                && !run.dir.join("mc-identity-mc-b.key").exists(),
            "the named key is the one used, not a default beside it"
        );
        let warns = d["warnings"].as_array().expect("warnings");
        assert!(
            warns
                .iter()
                .any(|w| w.as_str().unwrap().contains("reused the existing key")),
            "adoption must be said out loud, not only `created: false`: {v}"
        );
    }

    /// Remove→generate mints a **fresh** identity, not the seed the removed
    /// row left behind (fadeface, 2026-12-21): the row goes and its key file
    /// stays (a key outlives its row), so the auto-named id scan must skip the
    /// orphaned seed — otherwise the regenerate adopts the very node the
    /// operator removed, same id, same colliding first byte.
    #[tokio::test]
    async fn generate_after_remove_mints_a_fresh_identity_over_an_orphaned_seed() {
        let run = Run::new(BASE);
        let api = run.api();

        let (status, v) = post(
            &api,
            r#"{"action":"generate","kind":"mc_advertise","name":"gen bench"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["identity"]["created"], true, "{v}");
        assert_eq!(d["entity"]["id"], "mc_advertise-1", "{v}");
        let first_node = d["identity"]["node_id"].as_str().unwrap().to_string();
        let first_key = d["identity"]["key_path"].as_str().unwrap().to_string();

        // Remove: the row goes, the seed stays behind.
        let (status, v) = post(&api, r#"{"action":"remove","id":"mc_advertise-1"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(
            std::path::Path::new(&first_key).exists(),
            "remove must not delete the seed: {v}"
        );

        // Generate again: the orphaned `mc_advertise-1` seed must be skipped.
        let (status, v) = post(
            &api,
            r#"{"action":"generate","kind":"mc_advertise","name":"gen bench two"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(
            d["identity"]["created"], true,
            "a fresh seed, not the adopted orphan: {v}"
        );
        assert_ne!(
            d["identity"]["node_id"].as_str().unwrap(),
            first_node,
            "a regenerated identity is a different node"
        );
        assert_ne!(
            d["identity"]["key_path"].as_str().unwrap(),
            first_key,
            "the new row gets its own seed file"
        );
        assert_eq!(d["entity"]["id"], "mc_advertise-2", "{v}");
        let warns = d["warnings"].as_array().expect("warnings");
        assert!(
            !warns.iter().any(|w| w.as_str().unwrap().contains("reused")),
            "nothing was reused, so nothing warns of reuse: {v}"
        );
    }

    /// A key file that exists but does not parse is refused with the daemon's
    /// own reason — and neither file moves: the config stays as it was and the
    /// broken key is not overwritten.
    #[tokio::test]
    async fn generate_refuses_an_invalid_key_and_leaves_both_files_alone() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();
        let bad_mc = run.dir.join("bad-mc.key");
        let bad_mt = run.dir.join("bad-mt.key");
        std::fs::write(&bad_mc, "this is not a seed\n").unwrap();
        std::fs::write(&bad_mt, "this is not a Meshtastic key\n").unwrap();
        #[cfg(unix)]
        {
            // The nodeinfo loader checks the mode before the bytes, so a
            // private-but-broken file is the case that reaches the parse.
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::OpenOptions::new()
                .write(true)
                .open(&bad_mt)
                .unwrap()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }

        let (status, v) = post(
            &api,
            &format!(
                r#"{{"action":"generate","kind":"mc_advertise","id":"mc-x","name":"gen bench","key":"{}"}}"#,
                bad_mc.display()
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        let err = v["error"].as_str().unwrap_or_default();
        assert!(
            err.contains("not a base64 or hex"),
            "the daemon's own reason: {err}"
        );

        let (status, v) = post(
            &api,
            &format!(
                r#"{{"action":"generate","kind":"nodeinfo","id":"mt-x","key":"{}"}}"#,
                bad_mt.display()
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        let err = v["error"].as_str().unwrap_or_default();
        assert!(
            err.contains("Meshtastic identity key"),
            "the daemon's own reason: {err}"
        );

        assert_eq!(run.text(), before, "the config never moved");
        assert_eq!(
            std::fs::read_to_string(&bad_mc).unwrap(),
            "this is not a seed\n",
            "the broken key was not overwritten"
        );
        assert_eq!(
            std::fs::read_to_string(&bad_mt).unwrap(),
            "this is not a Meshtastic key\n"
        );
        assert_eq!(api.shared.take_restart(), None, "a refusal parks nothing");
    }

    /// `generate` makes a key, so its refusals come before one exists: a
    /// nameless MeshCore advert is refused by every peer (the key would be an
    /// identity no node can display), and a position has no identity at all.
    #[tokio::test]
    async fn generate_refuses_a_nameless_advert_and_a_position() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();

        let (status, v) = post(&api, r#"{"action":"generate","kind":"mc_advertise"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap_or_default()
                .contains("needs a name"),
            "{v}"
        );

        let (status, v) = post(
            &api,
            r#"{"action":"generate","kind":"position","lat":48.8,"lon":2.3}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");

        assert_eq!(run.text(), before, "nothing was written");
        assert!(
            !run.dir.join("mc-identity-mc_advertise-1.key").exists(),
            "no key was made"
        );
        assert_eq!(api.shared.take_restart(), None);
    }

    /// Removing an identity that a slot carries must also detach it from that
    /// slot. Otherwise the candidate still says `identities = ["ni-main"]`,
    /// validation refuses the dangling reference, and the UI's Remove looks
    /// like it did nothing.
    #[tokio::test]
    async fn removing_a_slot_carried_identity_detaches_it_from_the_slot() {
        let doc = r#"[device]
name = "detach bench"

[radio]
backend = "sim"
[radio.sim]
medium = "identities-detach"

[slot]
name = "longfast-us"
protocol = "meshtastic"
freq_hz = 906875000
sf = 11
bw_khz = 250
cr = 5
identities = ["ni-main"]

[state]
path = "__DIR__/state.json"

[[identities]]
id = "ni-main"
kind = "nodeinfo"
long_name = "detach bench"
short_name = "DTB"

[web]
listen = "127.0.0.1:0"
"#;
        let run = Run::new(doc);
        let api = run.api();

        let (status, v) = post(
            &api,
            r#"{"action":"remove","id":"ni-main","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let written = run.text();
        assert!(!written.contains("ni-main"), "row removed: {written}");
        assert!(
            !written.contains("identities ="),
            "the slot reference went with it: {written}"
        );
        assert_eq!(v["data"]["removed"]["id"], "ni-main", "{v}");
    }
}
