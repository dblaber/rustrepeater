//! `POST /api/config/identities` — create, edit, enable/disable and remove the
//! named identity entities a slot can carry.
//!
//! An identity entity is a row of `[[identities]]`: `id`, `kind`
//! (`mc_advertise` | `nodeinfo` | `position`), `enabled`, `interval_s`, `key`,
//! and the kind's own fields. Legacy `[mc_advertise]`/`[nodeinfo]`/`[position]`
//! tables merge in as implicit entities whose id is the kind string, so this
//! route can edit a legacy table in place (set/enable/disable/remove write the
//! singleton block) or append/edit a declared row.
//!
//! The rules mirror [`super::advert_api`]: the file on disk is the base, the
//! candidate goes through [`super::config_api::check`], the write is the single
//! `write_toml` path, a refusal carries `new_toml` + `diff`, and no secret ever
//! crosses (the `key` is a path, never a key). Removing an entity leaves its
//! carrier **dormant, not invalid** — the same semantics a removed slot has.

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
use super::config_api::{check, write_toml};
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
                    "body must be JSON with an \"action\" (add|set|enable|disable|remove), \
                     an \"id\", and the entity's fields: {e}"
                ),
            )
        }
    };
    let action = req.action.as_deref().unwrap_or("set");
    if !matches!(action, "add" | "set" | "enable" | "disable" | "remove") {
        return error(
            StatusCode::BAD_REQUEST,
            format!("action {action:?} is not one of add | set | enable | disable | remove"),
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

    if action == "add" {
        let kind = match kind {
            Some(k) if k == "mc_advertise" || k == "nodeinfo" => k,
            Some(k) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    format!("kind {k:?} is not one of mc_advertise | nodeinfo for add"),
                )
            }
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "add needs a \"kind\" (mc_advertise | nodeinfo)",
                )
            }
        };
        if doc
            .get("identities")
            .and_then(|it| it.as_array_of_tables())
            .is_none()
        {
            doc["identities"] = Item::ArrayOfTables(ArrayOfTables::new());
        }
        let arr = doc["identities"]
            .as_array_of_tables_mut()
            .expect("ensured above");
        let id = match id {
            Some(i) => i.to_string(),
            None => format!("{kind}-{}", arr.len() + 1),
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
        put_int(
            &mut row,
            "interval_s",
            req.interval_s.unwrap_or(43200) as i64,
        );
        if let Some(k) = &req.key {
            put_str(&mut row, "key", k);
        }
        if kind == "mc_advertise" {
            if let Some(n) = &req.name {
                put_str(&mut row, "name", n);
            }
            if let Some(t) = &req.adv_type {
                put_str(&mut row, "type", t);
            }
        } else {
            if let Some(n) = &req.long_name {
                put_str(&mut row, "long_name", n);
            }
            if let Some(s) = &req.short_name {
                put_str(&mut row, "short_name", s);
            }
        }
        arr.push(row);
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
                format!("no identity with id {id:?} in this file"),
            );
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

    let note = match action {
        "add" => "identity added — restart to arm it",
        "remove" => "identity removed — its carrier is dormant, not invalid",
        "enable" => "restart to start broadcasting",
        "disable" => "restart to stop broadcasting",
        _ => "restart to apply what changed",
    };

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
                    "matches_running": matches_running(&api, &base),
                    "new_toml": scrub_base(&base),
                    "diff": "",
                    "warnings": [],
                    "note": "no change",
                    "entity": entity_view(&cfg, req.id.as_deref()),
                    "removed": Value::Null,
                }
            })),
        )
            .into_response();
    }

    let previous = (!base.is_empty()).then_some(base.as_str());
    let report = match write_toml(std::path::Path::new(path), &new, previous) {
        Ok(r) => r,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if let Some(w) = report.warning {
        warnings.push(w);
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "written": scrub(&report.written, &secrets),
                "backup": scrub(&report.backup, &secrets),
                "changed": true,
                "restart_required": restart_required(&api, &new, true),
                "matches_running": matches_running(&api, &new),
                "new_toml": scrub(&new, &secrets),
                "diff": scrub(&diff, &secrets),
                "warnings": warnings,
                "note": note,
                "entity": entity_view(&cfg, req.id.as_deref()),
                "removed": if action == "remove" { json!({"id": req.id}) } else { Value::Null },
            }
        })),
    )
        .into_response()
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
