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
//! **A write does not retune the loop; it asks the loop to leave.** The scan loop
//! armed itself once, from the config it was given, and no HTTP request can retune
//! it without a redesign of the loop — so a changed write parks the same cooperative
//! reload `POST /api/restart` parks (`park_reload`), the loop leaves through its
//! normal exit path, and a fresh process arms the file. That is why `restart_required`
//! stays true in the answer (the run has not changed yet) *beside* `restarting`
//! (this write asked for the change), and why a page may say *applying* but never
//! *applied*. A dashboard that implied otherwise would be lying about the air.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

use super::advert_api;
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
    // A key that *names an environment variable* holds a name, not a value —
    // `[mqtt] password_env = "RR_PW"` is how the broker password reaches the run
    // without ever being in the file, and fact 42's whole point is that this name
    // is safe to show (`/api/status` prints it). Redacting it would hide the one
    // thing an operator needs to read when the publisher says "not in the
    // environment", and would put it on the list `apply` treats as a droppable
    // secret.
    if k.ends_with("_env") {
        return false;
    }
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

/// The same URL with its `user:password@` authority removed, when it has one.
///
/// `[mqtt] url` is the one *non-secret-named* key whose value can be a secret:
/// `mqtt://sue:hunter2@broker:1883` carries the broker credentials in the same
/// string as the host, and the hint list matches key names, not values. Only the
/// authority is rewritten — a scrubbed URL is still the useful fact, so the
/// operator can see which broker is configured.
fn credentials_in(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let (_, host) = authority.rsplit_once('@')?;
    Some(format!("{scheme}://{host}{tail}"))
}

/// Replace secret-looking values in a parsed TOML document, collecting the paths
/// it touched so the client can see what it is *not* being shown.
pub(crate) fn redact(v: &mut toml::Value, path: &str, out: &mut Vec<String>) {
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
                if k.eq_ignore_ascii_case("url") && !empty {
                    if let toml::Value::String(s) = child {
                        if let Some(scrubbed) = credentials_in(s) {
                            out.push(here);
                            let mut marker = toml::map::Map::new();
                            marker.insert(
                                "redacted".into(),
                                toml::Value::String("credentials".into()),
                            );
                            marker.insert("url".into(), toml::Value::String(scrubbed));
                            *child = toml::Value::Table(marker);
                            continue;
                        }
                    }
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
            "effective": {
                "run_mode": api.shared.mode_name(),
                "monitor_only": api.shared.is_monitor(),
            },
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
    // `run_mode`/`monitor_only` are the run's facts, not the file's: this
    // handler is what knows which runs exist, so it states them beside the
    // summary rather than inside `summary(cfg)` — a function that only ever
    // sees a config cannot honestly answer what mode is running.
    let mut effective = summary(cfg);
    effective["run_mode"] = json!(api.shared.mode_name());
    effective["monitor_only"] = json!(api.shared.is_monitor());
    Json(json!({
        "ok": true,
        "data": {
            "source": source,
            "matches_running": api.running_text.as_deref() == Some(text.as_str()),
            "redacted": redacted,
            "config": shown,
            "effective": effective,
        }
    }))
    .into_response()
}

/// One view of `[mc_relay]`. `/api/config` serves it and `POST /api/config/mc_relay`
/// answers it, so the two can never describe the same table differently. It takes
/// the whole `Config` because the table alone cannot answer the question a page
/// actually asks: `enabled` is the key **as written** (three-state), while
/// `active` is what the run does (any MeshCore slot relaying, the engine's own
/// resolver) and `egress` the honest target count. A page reading only `enabled`
/// says "off" over a slot that opted in — the operator's 2026-12-20 report.
pub(crate) fn mc_relay_view(cfg: &crate::config::Config) -> Value {
    let rl = &cfg.mc_relay;
    json!({
        "enabled": rl.enabled,
        "active": cfg.any_mc_slot_relaying(),
        "egress": cfg.mc_forward_targets(),
        "same_slot": rl.same_slot,
        "contention": rl.contention,
        "max_hops": rl.max_hops,
        "path_hash": rl.path_hash.as_deref().map(hex_or_auto),
        // The hash size this node declares when it originates a flood
        // (adverts, /tx texts) — plus the sizes the write route accepts,
        // so the page lists what the daemon takes instead of keeping its
        // own copy of three numbers.
        "path_hash_size": rl.path_hash_size,
        "path_hash_size_choices": super::mc_path_api::PATH_HASH_SIZE_CHOICES
            .iter()
            .map(|(size, note)| json!({"size": size, "note": note}))
            .collect::<Vec<_>>(),
        // Gap 11: the scopes this node will forward. An *empty* list is a
        // real answer (no scoped flood is relayed), so it is served as an
        // empty array rather than hidden — a page that cannot see the table
        // cannot tell "none declared" from "the field does not exist".
        "transport_codes": rl
            .transport_codes
            .iter()
            .map(|[hi, lo]| format!("{hi:#06x}:{lo:#06x}"))
            .collect::<Vec<_>>(),
    })
}

/// The CAD planner's answer for this config's plan, as the effective view and
/// `POST /api/config/relay` both serve it: symbols per slot, the cycle, the
/// shortest preamble, whether the cycle fits, and the report string the banner
/// prints.
pub(crate) fn cad_view(cfg: &Config) -> Value {
    let cad = crate::cad::plan(&cfg.scan_plan());
    json!({
        "symbols": cad.symbols,
        // One decimal, in f64: `cad.cycle_ms` is f32, and rounding *in f32*
        // hands back the nearest f32 to 53.8 — which json! prints as
        // `53.79999923706055` again. The cast is what makes the digit real.
        "cycle_ms": (f64::from(cad.cycle_ms) * 10.0).round() / 10.0,
        "shortest_preamble_ms": (cad.preamble_ms * 10.0).round() / 10.0,
        "fits": cad.fits,
        "report": cad.report(),
    })
}

/// One named identity entity as the editor reads it: the entity's own fields,
/// the served interval range, and the slot that carries it (read-only here —
/// the slot page owns the assignment).
pub(crate) fn identity_entity_json(cfg: &Config, e: &crate::config::IdentityEntity) -> Value {
    let slot = cfg.identity_egress_id_name(&e.id);
    let mut v = json!({
        "id": e.id,
        "kind": e.kind,
        "enabled": e.enabled,
        "interval_s": e.interval(),
        "key": e.key,
        "slot": slot,
        "slot_resolved": slot,
        "interval_max_s": crate::config::MAX_INTERVAL_S,
        // The kind's own default, not one number for all three: this is the value
        // the editor offers when the row is cleared, and a nodeinfo row that offered
        // the advert's two-day cadence would be offering the wrong thing.
        "interval_default_s": crate::config::default_interval_for_kind(&e.kind),
    });
    match e.kind.as_str() {
        "mc_advertise" => {
            v["name"] = json!(e.name);
            v["adv_type"] = json!(e.adv_type);
            v["type"] = json!(e.adv_type);
            let (node_id, public_key) = key_public_facts(cfg, e);
            v["node_id"] = json!(node_id);
            v["public_key"] = json!(public_key);
            v["interval_min_s"] = json!(
                crate::config::BROADCAST_MIN_PICKER_S.max(crate::config::ADVERT_MIN_INTERVAL_S)
            );
            v["interval_route_min_s"] = json!(crate::config::ADVERT_MIN_INTERVAL_S);
        }
        "nodeinfo" => {
            v["long_name"] = json!(e.long_name_for(cfg));
            v["short_name"] = json!(e.short_name_for(cfg));
            v["name_from_device"] = json!(e.long_name.is_none());
            let (node_id, public_key) = key_public_facts(cfg, e);
            v["node_id"] = json!(node_id);
            v["public_key"] = json!(public_key);
            v["interval_min_s"] =
                json!(crate::config::BROADCAST_MIN_PICKER_S
                    .max(crate::config::NODEINFO_MIN_INTERVAL_S));
            v["interval_route_min_s"] = json!(crate::config::NODEINFO_MIN_INTERVAL_S);
        }
        "position" => {
            v["lat"] = json!(e.lat);
            v["lon"] = json!(e.lon);
            v["alt_m"] = json!(e.alt_m);
            v["precision_bits"] = json!(e.precision_bits);
            v["interval_min_s"] =
                json!(crate::config::BROADCAST_MIN_PICKER_S
                    .max(crate::config::POSITION_MIN_INTERVAL_S));
            v["interval_route_min_s"] = json!(crate::config::POSITION_MIN_INTERVAL_S);
            v["interval_floor_s"] = json!(crate::config::POSITION_STATIONARY_FLOOR_S);
            v["effective_interval_s"] =
                json!(e.interval().max(crate::config::POSITION_STATIONARY_FLOOR_S));
        }
        _ => {}
    }
    v
}

/// Lowercase hex — the spelling a public key takes on the wire and in
/// `/api/status`'s identity block.
pub(crate) fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The identity's **public** facts, read from the key file only when it
/// exists: a GET never creates a key (that is the schedulers' and
/// `generate`'s job through the loaders), and the seed itself never leaves —
/// `node_id` and the public key are what every peer already holds. `None`
/// when the entity has no key (position), no key file yet, or one that does
/// not parse: null is the honest answer, and the engine's `/api/status`
/// block stays the authoritative one for an armed run (it is the loader that
/// also checks the file mode, so a key the run would refuse is answered here
/// as the file fact it is and nowhere claimed as the run's).
fn key_public_facts(
    cfg: &Config,
    e: &crate::config::IdentityEntity,
) -> (Option<String>, Option<String>) {
    let Some(path) = e.key_path(cfg.state.path.as_deref()) else {
        return (None, None);
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (None, None);
    };
    let facts = match e.kind.as_str() {
        "mc_advertise" => rustmesh_meshcore::identity::parse_seed_text(&text).map(|seed| {
            let keys = rustmesh_meshcore::identity::Keys::from_seed(seed);
            let pk = keys.pubkey();
            (keys.node_id(), hex_bytes(&pk))
        }),
        "nodeinfo" => rustmesh_meshtastic::identity::parse_secret_text(&text).map(|secret| {
            let ident = rustmesh_meshtastic::identity::Identity::from_secret(secret);
            (ident.node_id(), hex_bytes(&ident.public_key()))
        }),
        _ => None,
    };
    match facts {
        Some((node_id, public_key)) => (Some(node_id), Some(public_key)),
        None => (None, None),
    }
}

/// Every identity entity the file declares (legacy tables included as their
/// implicit ids), in editor order.
fn identity_entities_json(cfg: &Config) -> Vec<Value> {
    cfg.identity_entities()
        .iter()
        .map(|e| identity_entity_json(cfg, e))
        .collect()
}

/// What the config *means* after derivation: dwell, preamble, sync word,
/// coverage, the CAD plan, the duty budget, which channels are armed. The file
/// says `sf = 7`; this says what the radio will be told.
pub fn summary(cfg: &Config) -> Value {
    let plan = cfg.scan_plan();
    let cov = crate::coverage::coverage(&plan, DWELL_FRAME_BYTES);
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
                // The role this air plays and where it came from. A slot can play a
                // different part from `[relay] role`, so a plan-wide value alone
                // would misreport a relay's window on one air; a MeshCore slot
                // answers null because MeshCore has no roles at all.
                "role": match s.role_view(cfg.mt_role()) {
                    Some((name, _)) => Value::from(name),
                    None => Value::Null,
                },
                "role_source": match s.role_view(cfg.mt_role()) {
                    Some((_, from_slot)) => Value::from(if from_slot { "slot" } else { "relay" }),
                    None => Value::Null,
                },
                // The MeshCore switch as the run resolves it: the slot's own
                // `relay` when it names one, else `[mc_relay] enabled`. Null on
                // a Meshtastic slot — its forwarding is `[relay] role`'s.
                "relay": match s.relay_view(cfg) {
                    Some((v, _)) => Value::from(v),
                    None => Value::Null,
                },
                "relay_source": match s.relay_view(cfg) {
                    Some((_, from_slot)) => Value::from(if from_slot { "slot" } else { "mc_relay" }),
                    None => Value::Null,
                },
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
    // header). The key behind one never appears here, and this object is the
    // only thing served about a key: its hash, whether it decodes at all, and
    // how many bytes it is — three facts that leak nothing, because the wire
    // already carries the first and the file already carries the other two.
    //
    // One shape change from before: an unreadable key used to put the sentence
    // into `hash` (`"unreadable: …"`), which made "no such channel" and "broken
    // key" the same field. `hash` is `null` now and `key.error` carries the
    // sentence, because only a decoded key has a hash to show.
    let mut channels: Vec<Value> = Vec::new();
    // `channels` is the **armed** table: every file row (addressable by name
    // and index) plus, when armed, the one built-in `LongFast` TX row marked
    // `builtin: true` and `index: -1`, which no editor can write. The RX-only
    // default key is served beside this array as `default_channel`, where the
    // UI cannot mistake it for a row a write could change. A hash is a public
    // fact about the air (it is in every frame header); a key is not, and no
    // part of this object carries one.
    if let Some(c) = &cfg.channel {
        let (hash, key) = match c.key() {
            Ok(psk) => (
                // Gap 10: the hash a `use_aead` row answers is the CTR one XORed
                // with `0xAE` (`Channels.cpp:57`), and the header byte is the
                // whole reason the flag is not cosmetic — serving the CTR hash
                // for an AEAD row names a hash no frame on this air carries.
                Some(format!(
                    "{:02X}",
                    if c.use_aead {
                        rustmesh_meshtastic::crypto::channel_hash_aead(c.name.as_bytes(), &psk.key)
                    } else {
                        rustmesh_meshtastic::crypto::channel_hash(c.name.as_bytes(), &psk.key)
                    }
                )),
                json!({
                    "ok": true,
                    "error": null,
                    "bytes": psk.key.len(),
                    // `Some(n)` means the file holds a one-byte short PSK, so
                    // the key is firmware's published expansion of #n rather
                    // than a secret this daemon holds.
                    "psk_index": psk.index,
                    "note": psk.note,
                }),
            ),
            Err(e) => (
                None,
                json!({"ok": false, "error": format!("{e:#}"), "bytes": null,
                       "psk_index": null, "note": null}),
            ),
        };
        channels.push(json!({
            "protocol": "meshtastic",
            "name": c.name,
            "index": 0,
            "hash": hash,
            "key": key,
            // `[channel]` is one table and this row is the file's own
            // Meshtastic egress; the built-in `LongFast` row below is the
            // explicit public alternative, not a second file row.
            "is_tx_default": true,
            // Every row in this array used to be file content. The `builtin`
            // flag now marks the one exception (below): firmware's LongFast
            // row is a channel a caller may transmit on, not a file row.
            "builtin": false,
            // Gap 10: the channel's cipher is a fact the editor must show,
            // because the hash it answers (`^0xAE`) and the cipher differ from
            // every CTR row. Only a file row can carry it — the built-in
            // LongFast row below is firmware's published CTR key.
            "use_aead": c.use_aead,
        }));
    }
    // The explicit public egress: firmware's `LongFast` channel with PSK #1.
    // It is not file content, so `builtin` marks it and `index: -1` keeps it
    // out of any table-position arithmetic an editor might do. It is
    // suppressed when the file's own `[channel]` already *is* this channel,
    // and it exists only while `[relay] default_channel` arms it.
    if cfg.relay.default_channel && !cfg.configured_is_public_longfast() {
        let psk = rustmesh_meshtastic::crypto::default_psk(
            rustmesh_meshtastic::crypto::DEFAULT_PSK_INDEX,
        )
        .expect("index #1 is a key, not \"no encryption\"");
        channels.push(json!({
            "protocol": "meshtastic",
            "name": rustmesh_meshtastic::crypto::DEFAULT_PUBLIC_CHANNEL_NAME,
            "index": -1,
            "hash": format!("{:02X}", rustmesh_meshtastic::crypto::default_public_channel_hash()),
            "key": {
                "ok": true,
                "error": null,
                "bytes": psk.len(),
                "psk_index": rustmesh_meshtastic::crypto::DEFAULT_PSK_INDEX,
                "note": "firmware's published default key (PSK #1)",
                "builtin": true,
            },
            // The explicit public row: naming `LongFast` signs with it, but a
            // send with no channel still resolves the configured row first.
            "is_tx_default": false,
            "builtin": true,
        }));
    }
    for (i, c) in cfg.mc_channels.iter().enumerate() {
        let (hash, key) = match c.secret() {
            Ok(s) => (
                Some(format!(
                    "{:02X}",
                    rustmesh_meshcore::channel::channel_hash_variants(&s).0
                )),
                json!({
                    "ok": true,
                    "error": null,
                    "bytes": s.len(),
                    // A `#hashtag` row holds no key: firmware derives it from the
                    // name (`sha256("#name")[..16]`) and the docs publish that
                    // derivation, so saying so discloses nothing and tells the
                    // operator the truth — a hashtag channel is encrypted on air
                    // and public in fact, and anyone who can guess the name can
                    // read it.
                    "derived": match c.is_derived() {
                        true => serde_json::Value::from("hashtag-sha256"),
                        false => serde_json::Value::Null,
                    },
                }),
            ),
            Err(e) => (
                None,
                json!({"ok": false, "error": format!("{e:#}"), "bytes": null, "derived": null}),
            ),
        };
        channels.push(json!({
            "protocol": "meshcore",
            "name": c.name,
            "index": i,
            "hash": hash,
            "key": key,
            // The MeshCore companion send takes `mc_channels.first()`
            // (`engine::mc_send`), so the first entry is the egress — a fact
            // about file order, not a setting.
            "is_tx_default": i == 0,
            "builtin": false,
        }));
    }

    // …and MeshCore's built-in `Public` row, the twin of the `LongFast` row
    // above: firmware's published group secret, listed so a send can name it and
    // the `/tx` form can offer it. `is_tx_default` follows the *file* — the first
    // `[[mc_channels]]` row keeps the egress whenever the file has one
    // (`engine::mc_egress`), so this row becomes the default only for a file with
    // no MeshCore rows of its own. No key is served with it.
    if cfg.relay.default_channel && !cfg.configured_is_public_mc() {
        channels.push(json!({
            "protocol": "meshcore",
            "name": rustmesh_meshcore::channel::PUBLIC_CHANNEL_NAME,
            "index": -1,
            "hash": format!(
                "{:02X}",
                rustmesh_meshcore::channel::channel_hash(&rustmesh_meshcore::channel::PUBLIC_SECRET)
            ),
            "key": {
                "ok": true,
                "error": null,
                "bytes": rustmesh_meshcore::channel::AES_KEY_LEN,
                "derived": serde_json::Value::Null,
                "builtin": true,
                "note": "MeshCore's published group secret",
            },
            "is_tx_default": cfg.mc_channels.is_empty(),
            "builtin": true,
        }));
    }

    let default_channel = default_channel_view(cfg);

    json!({
        "device": {"name": cfg.device.name, "node_id": cfg.node_id().map(|id| format!("{id:08X}"))},
        "radios": cfg.radios().iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
        "fabric": cfg.is_fabric(),
        // The primary radio's LED pulse: the width the file names, and
        // whether the backend has an RXEN to dip. `rx_led_supported` is
        // the toggle's gate — a page that offered the switch on a sim
        // run would write a key `validate` refuses at the next restart.
        "radio": {
            "backend": cfg.radio.backend,
            "rx_led_pulse_ms": cfg.radio.rx_led_pulse_ms,
            "rx_led_supported": cfg.radio.backend == "ch341",
        },
        "scan": cfg.relay.scan,
        // The mechanisms this route accepts, so the page lists what the daemon
        // takes instead of keeping its own copy of two strings.
        "scan_choices": super::relay_api::SCAN_CHOICES
            .iter()
            .map(|(name, note)| json!({"name": name, "note": note}))
            .collect::<Vec<_>>(),
        "role": cfg.relay.role,
        // The picker's rows for a slot's `role`, so the page lists what the daemon
        // accepts instead of keeping its own copy of three strings. `cfg.relay.role`
        // above is the fallback a slot without `role` takes.
        "role_choices": crate::config::ROLE_CHOICES_SHOWN
            .iter()
            .map(|(name, why)| json!({"name": name, "note": why}))
            .collect::<Vec<_>>(),
        "backoff_ms": cfg.relay.backoff_ms,
        "lbt": cfg.relay.lbt,
        "lbt_force_ms": cfg.relay.lbt_force_ms,
        "rx_timeout_s": cfg.relay.rx_timeout_s,
        // Seconds, not the `Duration` Debug shape: `{"secs":3600,"nanos":0}` is a
        // Rust type leaking into a contract, and the page printed it verbatim.
        "duty": {"window_s": window_s.as_secs(), "budget_pct": budget_pct},
        // One decimal: a derived model number printed to 13 decimals reads as a
        // broken field, not a precise one.
        "coverage": {
            "cycle_ms": cov.cycle_ms,
            "frame_bytes": DWELL_FRAME_BYTES,
        },
        "cad": cad_view(cfg),
        "slots": slots,
        "channels": channels,
        "default_channel": default_channel,
        "mc_relay": mc_relay_view(cfg),
        "identities": identity_entities_json(cfg),
        "mc_advertise": {
            "enabled": cfg.mc_advertise.enabled,
            "name": cfg.mc_advertise.name,
            "type": cfg.mc_advertise.adv_type,
            "interval_s": cfg.mc_advertise.interval_s,
            // The picker's range, not the route's: `interval_min_s` is what the
            // dashboard may offer — `BROADCAST_MIN_PICKER_S`, 3 h, the operator's
            // "as soon as 3 hours" — while `interval_route_min_s` is what
            // `POST /api/config/adverts` actually accepts (`ADVERT_MIN_INTERVAL_S`,
            // 60 s) for a hand-written or scripted body. The bench's own 900 s
            // advert cadence is exactly that case, and the editor's typed field has
            // to accept the number the route accepts: a picker rule that refused it
            // would grey out Write on a file that advertises on air in minutes. The
            // `.max(<floor>)` keeps the offered minimum honest if a table's floor is
            // ever raised above the picker's.
            "interval_min_s": crate::config::BROADCAST_MIN_PICKER_S
                .max(crate::config::ADVERT_MIN_INTERVAL_S),
            "interval_route_min_s": crate::config::ADVERT_MIN_INTERVAL_S,
            "interval_max_s": crate::config::MAX_INTERVAL_S,
            "interval_default_s": crate::config::MC_ADVERTISE_DEFAULT_INTERVAL_S,
            // The egress is the slot that carries this identity kind, not the
            // table's legacy `slot` key. `null` means no slot carries it — a
            // dormant identity, not an error.
            "slot": cfg.identity_slot_name("mc_advertise"),
            "slot_resolved": cfg.identity_slot_name("mc_advertise"),
            "key": cfg.mc_advertise.key,
        },
        // The Meshtastic twin: the file's text, plus what the daemon derives from
        // it so the page never shows a value the air will not see. The node id and
        // the public key are NOT here — they come from the key file and are the
        // engine's to report, in `GET /api/status`'s `identity` block.
        "nodeinfo": {
            "enabled": cfg.nodeinfo.enabled,
            "long_name": cfg.nodeinfo.long_name_for(cfg),
            "short_name": cfg.nodeinfo.short_name_for(cfg),
            // Whether the name is the table's own or `[device] name` standing in.
            "name_from_device": cfg.nodeinfo.long_name.is_none(),
            "interval_s": cfg.nodeinfo.interval_s,
            // The same split as `[mc_advertise]`: the picker's 3 h minimum, with
            // the route's own floor (1 h) served beside it so the typed field
            // accepts what the route accepts.
            "interval_min_s": crate::config::BROADCAST_MIN_PICKER_S
                .max(crate::config::NODEINFO_MIN_INTERVAL_S),
            "interval_route_min_s": crate::config::NODEINFO_MIN_INTERVAL_S,
            "interval_max_s": crate::config::MAX_INTERVAL_S,
            "interval_default_s": crate::config::NODEINFO_DEFAULT_INTERVAL_S,
            "slot": cfg.identity_slot_name("nodeinfo"),
            "slot_resolved": cfg.identity_slot_name("nodeinfo"),
            "key": cfg.nodeinfo.key,
            // The claim in the published `User` follows `[relay] role`, so one
            // knob decides when we repeat and what peers are told we are.
            "role": cfg.relay.role,
            "role_number": rustmesh_meshtastic::identity::role_number(cfg.mt_role()),
            // Which hash the frame will carry, when the row's key decodes: the
            // page says "on dmb (0x78)" instead of implying a choice.
            "channel": cfg.channel.as_ref().map(|c| {
                json!({
                    "name": c.name,
                    "hash": c.key().ok()
                        .map(|p| format!("{:02X}", rustmesh_meshtastic::crypto::channel_hash(c.name.as_bytes(), &p.key))),
                })
            }),
        },
        // The fixed position, as the file states it and as the run derives it.
        // `lat`/`lon` are degrees (what a page plots); nothing here carries a
        // secret, so the table is served in full. The two airframes' scales are
        // called out separately because they are different numbers.
        "position": {
            "enabled": cfg.position.enabled,
            "lat": cfg.position.lat,
            "lon": cfg.position.lon,
            "alt_m": cfg.position.alt_m,
            "interval_s": cfg.position.interval_s,
            // The value that actually goes on air after firmware's stationary
            // raise (`PositionModule.cpp:589-598`).
            "effective_interval_s": cfg.position.effective_interval_s(),
            "interval_floor_s": crate::config::POSITION_STATIONARY_FLOOR_S,
            // The picker's minimum, which is **not** the floor above: a position
            // below 21 960 s is legal to write and is lifted to it on air, and
            // the route still accepts from 1 s — but the dashboard offers nothing
            // faster than `BROADCAST_MIN_PICKER_S`. Conflating the picker with
            // either number would refuse the value the daemon handles.
            "interval_min_s": crate::config::BROADCAST_MIN_PICKER_S
                .max(crate::config::POSITION_MIN_INTERVAL_S),
            "interval_route_min_s": crate::config::POSITION_MIN_INTERVAL_S,
            "interval_max_s": crate::config::MAX_INTERVAL_S,
            "interval_default_s": crate::config::POSITION_DEFAULT_INTERVAL_S,
            "precision_bits": cfg.position.precision_bits,
            "precision_min_s": 1u32,
            "slot": cfg.identity_slot_name("position"),
            "slot_resolved": cfg.identity_slot_name("position"),
            "fixed": true,
            "meshcore_note": "a MeshCore advert carries lat/lon inside its signed app_data \
                              and has no altitude field",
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
        // Either credential opens the API, so either one makes this true — a
        // run that guards `/api/*` with `admin_password_hash` and no token was
        // reported as unauthenticated, which is the same token-only rule that
        // produced the `[web] has no token` warning under every write.
        "authenticated": cfg.web.has_credential(),
    })
}

/// The published default channels of both airframes, as this daemon arms them —
/// what each can decode, never the bytes.
///
/// Both keys ship in every firmware binary and both are printed by their own
/// project's documentation, so an index and the hash it produces leak nothing a
/// frame header does not already say. They are still not served: an endpoint
/// that hands out *one* key by name is an endpoint an operator cannot lock down.
/// A caller that wants to transmit picks the built-in **row** in `channels`
/// (`LongFast`, or MeshCore's `Public`) by name and the daemon signs with the
/// key behind it; this object only says what the run can open.
///
/// Derived straight from [`rustmesh_meshtastic::crypto`] and
/// [`rustmesh_meshcore::channel`], not from [`Config::mt_keyring`] or
/// [`crate::engine::mc_channels`]: the built-in rows' own bytes do not depend on
/// the configured channels, so a `[channel]` whose key will not decode cannot
/// make this answer unknowable.
fn default_channel_view(cfg: &Config) -> Value {
    use rustmesh_meshtastic::crypto;
    if !cfg.relay.default_channel {
        // One flag, both airframes — the same opt-out, stated in both halves so
        // a reader never has to know that the other one exists to be sure.
        return json!({
            "armed": false,
            "meshtastic": { "armed": false },
            "meshcore": { "armed": false },
        });
    }
    let psk = crypto::default_psk(crypto::DEFAULT_PSK_INDEX)
        .expect("index #1 is a key, not \"no encryption\"");
    // A `[channel]` whose *expanded* key is these bytes is this same key, whether
    // the file wrote it as `AQ==` or as the full 16 bytes: then the operator has
    // named it, and that row's name is the honest label rather than a second,
    // vaguer row beside it (which is also what the keyring does).
    let mt_configured = cfg
        .channel
        .as_ref()
        .and_then(|c| c.key().ok())
        .is_some_and(|p| p.key == psk);
    // The MeshCore test is on the hash byte rather than the bytes, because that
    // is what the engine compares and because a 32-byte secret whose first 16
    // bytes are these keys the same channel.
    let mc_hash =
        rustmesh_meshcore::channel::channel_hash(&rustmesh_meshcore::channel::PUBLIC_SECRET);
    let mc_owner = cfg
        .mc_channels
        .iter()
        .find(|c| {
            c.secret().is_ok_and(|s| {
                let (a, full) = rustmesh_meshcore::channel::channel_hash_variants(&s);
                a == mc_hash || full == Some(mc_hash)
            })
        })
        .map(|c| c.name.clone());
    let mc_configured = mc_owner.is_some();
    // Whether a MeshCore send signs with *these* bytes is the same question
    // [`crate::engine::mc_egress`] answers, answered the same way: the first
    // `[[mc_channels]]` row when the file has one, the published key when it does
    // not. So a file whose only row *is* the published secret shows `true` here —
    // the run signs with that key either way, and `is_tx_default: false` would
    // claim a transmit path this run does not have.
    let mc_egress_hash = match cfg.mc_channels.first().and_then(|c| c.secret().ok()) {
        Some(s) => rustmesh_meshcore::channel::channel_hash_variants(&s).0,
        None => mc_hash,
    };
    let mc_is_egress = mc_egress_hash == mc_hash;
    json!({
        "armed": true,
        "meshtastic": {
            "armed": true,
            // Not a file row: no editor can add, rename or remove it, and the flag
            // that turns it off is `[relay] default_channel`, not a channel write.
            "builtin": !mt_configured,
            "name": match &cfg.channel {
                Some(c) if mt_configured => c.name.clone(),
                _ => format!("default #{}", crypto::DEFAULT_PSK_INDEX),
            },
            // What this key produces for firmware's *default* channel name (which is
            // empty). A named channel that kept this key stamps a different hash, and
            // that is exactly why it is tried for any hash it does not produce.
            "hash": format!("{:02X}", crypto::default_channel_hash()),
            "psk_index": crypto::DEFAULT_PSK_INDEX,
            "bytes": psk.len(),
            "source": "meshtastic-firmware",
            // The unnamed default channel is RX-only: its hash (`02`) is tried
            // on frames no configured row covers, but it is never offered for
            // transmit. The *named* public channel — `LongFast`, PSK #1, hash
            // `08` — is the explicit TX row, served in `channels` with
            // `builtin: true`; that row, not this object, is what a caller picks.
            "is_tx_default": false,
            // One short line: the table's badges already carry RX-only versus a
            // transmit row, so the note only has to say what the key can open.
            "note": "Tried against any hash not covered by a configured channel. Receive only.".to_string(),
        },
        "meshcore": {
            "armed": true,
            "builtin": mc_owner.is_none(),
            "name": mc_owner.unwrap_or_else(|| rustmesh_meshcore::channel::PUBLIC_CHANNEL_NAME.into()),
            "hash": format!("{mc_hash:02X}"),
            "bytes": rustmesh_meshcore::channel::AES_KEY_LEN,
            "source": "meshcore-firmware",
            // The MeshCore half is *not* RX-only the way the Meshtastic one is.
            // A MeshCore hash is the key alone, so `Public` is one addressable
            // channel, and a MeshCore send signs with these bytes whenever no
            // `[[mc_channels]]` row beat it to the egress (`engine::mc_egress`).
            // The row that does that is served in `channels` with
            // `builtin: true`, which is where a caller picks it; when the file's
            // own row *is* this key, this run still signs with it, just under the
            // operator's name.
            "is_tx_default": mc_egress_hash == mc_hash,
            "note": if cfg.mc_channels.is_empty() {
                "One hash. Used to sign a MeshCore message while the file has no MeshCore channel row.".to_string()
            } else if mc_configured {
                format!(
                    "A file row. {} used to sign MeshCore messages.",
                    if mc_is_egress { "Is" } else { "Is not" }
                )
            } else {
                "One hash. The file's own rows determine which key signs MeshCore messages.".to_string()
            },
        },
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
///
/// `channels` is the *armed* table (what the scan loop holds), including the
/// explicit built-in `LongFast` TX row when `[relay] default_channel` arms it.
/// `channels_file` is read from the file on disk and stays file-only: it is the
/// half the channel editor uses, because a key edit writes the file and answers
/// `restart_required`, so the run's channels are the rows being replaced. A
/// built-in row is deliberately filtered out of that half — no editor can
/// address one. Neither half carries a key.
///
/// `mqtt_file` is that same idea for the bus: the `[mqtt]` table as the file has
/// it, because `POST /api/config/mqtt` writes and answers `restart_required` and
/// never retunes a live publisher. `GET /api/status`'s `mqtt` is the running
/// row; this is the pending one. A broker password appears as `{set, len}`, never
/// as text.
pub async fn effective(State(api): State<Arc<Api>>) -> Json<Value> {
    Json(json!({"ok": true, "data": effective_payload(&api)}))
}

pub(crate) fn effective_payload(api: &Api) -> Value {
    let mut data = summary(&api.running);
    // The file cannot know the mode — a config file is identical whether it is
    // run as `run` or `monitor`. This is the *run's* fact, stated from the one
    // place that knows it, and both forms of it come from the same accessor so
    // they cannot disagree.
    data["run_mode"] = json!(api.shared.mode_name());
    data["monitor_only"] = json!(api.shared.is_monitor());
    // Parse-only on purpose: this only has to name and hash what the file says,
    // so a hand edit that would fail `validate` still shows its rows instead of
    // hiding them behind the run's older table.
    let text = super::slots_api::disk_text(api);
    let file = text
        .as_ref()
        .and_then(|text| toml::from_str::<Config>(text).ok());
    data["channels_file"] = file
        .as_ref()
        .map(|cfg| {
            let mut rows = summary(cfg)["channels"].clone();
            if let Some(a) = rows.as_array_mut() {
                // The editor writes file rows; a built-in row here would be a
                // row it could never address.
                a.retain(|r| !r["builtin"].as_bool().unwrap_or(false));
            }
            rows
        })
        .unwrap_or(Value::Null);
    data["mqtt_file"] = match (text.as_deref(), file.as_ref()) {
        (Some(text), Some(cfg)) => super::mqtt_api::mqtt_view(text, &cfg.mqtt),
        _ => Value::Null,
    };
    // …and the same table **resolved**, per airframe. The two halves disagree
    // whenever a value sits in `[mqtt]` rather than in a slice, and the bus form
    // has to seed each protocol's fields with what that protocol will actually
    // use — a picker showing an empty box for a connection that will run at QoS 1
    // is the dead-field bug again. `mqtt_file` stays the truth about the text.
    data["mqtt_effective"] = match file.as_ref() {
        Some(cfg) => super::mqtt_api::bus_effective(cfg),
        None => Value::Null,
    };
    // The three identity tables get the same second half, for the same reason:
    // `POST /api/config/{adverts,nodeinfo,position}` writes the **file**, and an
    // editor that reads the armed table after writing it shows the operator
    // nothing changed — the interval they just picked still reads the old cadence
    // until the
    // run restarts. So `mc_advertise` / `nodeinfo` / `position` stay *what this
    // run armed* (and the node id and timers beside them are the engine's, on
    // `/api/status`), while `*_file` is what the file will arm at the next start.
    // `None` when the run has no file or it no longer parses, which the page says
    // out loud rather than filling in with the armed values and implying they
    // were just written.
    for key in ["mc_advertise", "nodeinfo", "position"] {
        let name = format!("{key}_file");
        data[&name] = file
            .as_ref()
            .map(|cfg| summary(cfg)[key].clone())
            .unwrap_or(Value::Null);
    }
    // Identity entities are definitions the editor edits, so `identities` is
    // the FILE's list (what a write will arm); the armed run's entities and
    // their live schedules stay on `/api/status`'s `identity.items`.
    data["identities"] = file
        .as_ref()
        .map(|cfg| Value::Array(identity_entities_json(cfg)))
        .unwrap_or(Value::Null);
    data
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
///
/// Every warning here is a property of **this text's scan plan** — a dwell that
/// blinds a slot, a CAD plan that cannot fit the shortest preamble — because
/// that is what the caller is about to change. The listener's credential policy
/// is deliberately not one of them: `Web::open_api_note` says that once, at
/// startup, in the run log where the operator reads it. Repeating it in every
/// write answer put a sentence about `[web]` under a slot edit that never
/// touched `[web]`.
pub(crate) fn check(text: &str) -> Result<(Config, Vec<String>), String> {
    let cfg: Config = toml::from_str(text).map_err(|e| format!("{e}"))?;
    cfg.validate().map_err(|e| format!("{e:#}"))?;
    let mut warnings = Vec::new();
    let plan = cfg.scan_plan();
    let cov = crate::coverage::coverage(&plan, DWELL_FRAME_BYTES);
    for line in &cov.slots {
        if line.window_ms == 0 {
            warnings.push(format!(
                "Slot {:?} receive window ({} ms) is shorter than the {} ms needed for a \
                     {DWELL_FRAME_BYTES}-byte frame: frames cannot complete in this slot regardless of switch order",
                line.name, line.dwell_ms, line.airtime_ms
            ));
        }
    }
    let cad = crate::cad::plan(&plan);
    if cfg.relay.scan == "cad" && !cad.fits {
        warnings.push(cad.report());
    }
    Ok((cfg, warnings))
}

/// The default for the `restart` field every config write takes.
///
/// A write that moved the file is the operator asking the **run** to change, not
/// only the file, so the reload comes as part of the write and the answer says
/// `restarting`. `restart: false` is the opt-out for a caller that is staging
/// several writes and wants the daemon to reload once, at the end — that is what
/// `tools/mqtt-smoke/run.sh` passes, because a phase boundary that restarted the
/// run it was watching would grade the wrong process.
pub(crate) fn reload_wanted() -> bool {
    true
}

/// How long a config write waits before the reload it parked reaches the loop,
/// in milliseconds. **The answer must be delivered first**: the loop acts on a
/// parked request at the top of its next iteration and leaves through the
/// cooperative exit — state flush, then `exec` — and on a CAD-scan plan an
/// iteration is tens of milliseconds, so a park made inside the handler can
/// reach the loop before axum has flushed this very answer. The client then
/// reads a write that landed as a failed request ("Empty reply from server",
/// "Failed to fetch") — the one outcome a confirmation exists to prevent, and
/// one the CAD default made common (found driving `POST /api/config/relay` in
/// a browser: the file moved, the run re-execed, the page was told "Refused").
/// The grace is invisible to the operator — the run reloads a quarter-second
/// later — and it is the write path's half of a race the dashboard already
/// handles on its side (`useDaemonRestart` treats a refused request as a
/// connection attempt and waits for the daemon).
const RELOAD_PARK_GRACE_MS: u64 = 250;

/// Park the cooperative reload after a write that moved the file: the same
/// request `POST /api/restart` parks, so the scan loop leaves through its normal
/// exit (state flush, MQTT good-bye) and re-execs on the file it just got.
///
/// Returns whether a reload is now parked, which is what a route answers as
/// `restarting`. Three cases park nothing, and each is a different fact:
/// nothing was written (a no-op), nothing changed (the file already said it), or
/// the caller asked to stage (`restart: false`). A `[[radios]]` fabric run parks
/// nothing either — one process serves every board, so restarting one member
/// would drop the others' scan state — and the answer's `restarting: false` is
/// what makes a page keep offering its own restart button, where the daemon's
/// own refusal explains it.
pub(crate) fn park_reload(api: &Api, wrote: bool, changed: bool, want: bool) -> bool {
    if !(wrote && changed && want) || api.shared.is_fabric() {
        return false;
    }
    let shared = api.shared.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(RELOAD_PARK_GRACE_MS)).await;
        shared.park_restart(crate::restart::Target::Same);
    });
    true
}

/// `park_reload` **schedules** the park (the answer must be delivered before the
/// loop acts on it), so a test that wants to see what the loop eventually acts
/// on waits past the grace and takes. `None` here is a real fact — nothing was
/// scheduled, the same `None` the loop would find.
#[cfg(test)]
pub(crate) async fn take_parked_restart(
    shared: &crate::server::Shared,
) -> Option<crate::restart::Target> {
    tokio::time::sleep(std::time::Duration::from_millis(RELOAD_PARK_GRACE_MS + 150)).await;
    shared.take_restart()
}

/// The restart clause in a write's answer. When a reload was parked the word is
/// always the same one, because a note reading "restart to apply" under a box
/// that is already restarting contradicts itself; otherwise the route keeps its
/// own clause (`restart to start broadcasting`), which says what that restart is
/// for in that table's terms.
pub(crate) fn restart_note(restarting: bool, otherwise: impl Into<String>) -> String {
    if restarting {
        "restarting".to_string()
    } else {
        otherwise.into()
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ApplyQ {
    /// Write anyway when the candidate drops a secret the running config holds.
    allow_secret_loss: Option<bool>,
    /// `apply` posts raw TOML as its body, so this route's flag is a query
    /// parameter where every other write route has a body field. Absent means
    /// the same as everywhere else: reload the run with what was just written.
    restart: Option<bool>,
}

/// `POST /api/config/apply` — validate, back up, write, and (unless
/// `?restart=false`) park the cooperative reload that arms what was written.
/// `restart_required` still says the run is not armed yet — that is only true
/// again once the loop has actually left — and `restarting` is what distinguishes
/// a write that is on its way from one that is staged.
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
    let (_cfg, mut warnings) = match check(&text) {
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
                    "this config would drop {} secret field(s) the running one has: {} \
                         — they are never served over HTTP, so post your real file (or \
                         ?allow_secret_loss=true)",
                    lost.len(),
                    lost.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                ),
            })),
        )
            .into_response();
    }
    let previous = (!running_text.is_empty()).then_some(running_text.as_str());
    // `changed` is the file's own before-and-after, not the candidate against
    // what this run armed with. Pasting the file back exactly as it stands writes
    // nothing and reloads nothing — the same answer every other write route gives
    // for "the file already said this", and the reason a no-op never costs a
    // radio gap.
    let on_disk = std::fs::read_to_string(&path).ok();
    let changed = on_disk.as_deref() != Some(text.as_str());
    let want = q.restart.unwrap_or_else(reload_wanted);
    if !changed {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "data": {
                    "written": Value::Null,
                    "backup": Value::Null,
                    "changed": false,
                    "restart_required": advert_api::restart_required(&api, &text, false),
                    "matches_running": advert_api::matches_running(&api, &text).unwrap_or(false),
                    "restarting": false,
                    "warnings": warnings,
                    "note": "The saved configuration already matches.",
                }
            })),
        )
            .into_response();
    }
    match write_toml(std::path::Path::new(&path), &text, previous) {
        Ok(report) => {
            if let Some(w) = report.warning {
                warnings.push(w);
            }
            let restarting = park_reload(&api, true, true, want);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "data": {
                        "written": report.written,
                        "backup": report.backup,
                        "changed": true,
                        "restart_required": true,
                        "matches_running": advert_api::matches_running(&api, &text).unwrap_or(false),
                        "restarting": restarting,
                        "warnings": warnings,
                        "note": restart_note(restarting, "restart to apply"),
                    }
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": e})),
        )
            .into_response(),
    }
}

/// What [`write_toml`] did, in the terms the operator cares about: where the
/// file is, where the previous copy went, and whether the mode moved.
pub(crate) struct WriteReport {
    pub written: String,
    pub backup: String,
    /// The one warning this helper can add on its own: a document that holds a
    /// key no longer keeps group/other permission bits.
    pub warning: Option<String>,
}

/// The API's one write path: back up what is replaced, write a same-directory
/// temp with the target mode, rename. `previous` is the text the file held in
/// this run's hands (`None` when the run did not start from a file).
///
/// Two things this helper exists to make impossible, both older bugs of the
/// same shape — a mode is not a policy the umask gets to choose:
///
/// * **The backup is a copy of the secrets.** `File::create` would give it the
///   umask's `0644`, i.e. a world-readable second copy of every PSK in the
///   config, made by the endpoint whose job is to protect them. It is written
///   `0600` and *forced* to `0600` (the mode argument on open only counts when
///   the file is created, so an existing wider backup is re-tightened).
/// * **A document with keys in it is not left group-readable.** Keeping the
///   file's mode is right for a slot edit — the numbers are not sensitive —
///   but a key edit re-writes a file that holds a key, and `0644` there is a
///   secret published to every local account. Group and other bits are dropped
///   (`mode & !0o077`); a file that had nothing but group/other bits gets
///   `0600`, never `000`.
pub(crate) fn write_toml(
    path: &std::path::Path,
    text: &str,
    previous: Option<&str>,
) -> Result<WriteReport, String> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let (old_mode, mut mode) = match std::fs::metadata(path) {
        Ok(m) => {
            let m = m.permissions().mode() & 0o777;
            (Some(m), m)
        }
        Err(_) => (None, 0o600),
    };
    let mut warning = None;
    let holds_secret = !secret_paths(text).is_empty();
    if holds_secret {
        let tight = {
            let t = mode & !0o077;
            if t & 0o700 == 0 {
                0o600
            } else {
                t
            }
        };
        if Some(tight) != old_mode {
            warning = Some(match old_mode {
                Some(o) => format!(
                    "tightened the file mode {o:03o} -> {tight:03o}: this document \
                         holds a channel key"
                ),
                None => format!(
                    "wrote this config {tight:03o}: it holds a channel key, so it is not \
                     group/other readable"
                ),
            });
        }
        mode = tight;
    }

    let backup = format!("{}.bak", path.display());
    if let Some(prev) = previous {
        debug_assert!(!prev.is_empty());
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&backup)
            .and_then(|mut f| f.write_all(prev.as_bytes()))
            .map_err(|e| format!("writing {backup}: {e}"))?;
        // An existing `.bak` keeps whatever mode it had; the open-mode above
        // only counts on create. Re-tighten explicitly.
        std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("setting the mode on {backup}: {e}"))?;
    }

    let tmp = format!("{}.rr-new", path.display());
    let write = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) =
        write.and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)))
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("writing {tmp}: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("renaming {tmp} onto {}: {e}", path.display()));
    }
    Ok(WriteReport {
        written: path.display().to_string(),
        backup,
        warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    /// The parked reload must not reach the loop before this write's answer is
    /// delivered — the race the CAD default made common, where the run left and
    /// re-execed before axum could flush the very answer that said it was
    /// leaving. Nothing is parked at the moment the route answers; the park
    /// lands one grace later, which is what the `restarting` flag promises.
    #[tokio::test]
    async fn the_parked_reload_waits_for_the_answer_to_be_delivered() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "sim"
[radio.sim]
medium = "m"
[slot]
name = "s"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#,
        )
        .expect("parses");
        let shared = std::sync::Arc::new(crate::server::Shared::new("web", vec![]));
        let api = Api::new(shared.clone(), &cfg);
        assert!(park_reload(&api, true, true, true));
        assert!(
            shared.take_restart().is_none(),
            "the park reached the loop before the answer could be delivered"
        );
        tokio::time::sleep(std::time::Duration::from_millis(RELOAD_PARK_GRACE_MS + 150)).await;
        assert!(
            matches!(shared.take_restart(), Some(crate::restart::Target::Same)),
            "the park never landed"
        );
    }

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
key = "/var/lib/rustrepeater/mc-identity.key"

[mqtt]
url = "mqtt://broker:1883"
username = "meshdev"
password = "hunter2"
password_env = "RR_MQTT_PW"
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
        assert!(
            !text.contains("hunter2"),
            "the broker password must not appear either: {text}"
        );
        // The broker's *user* stays visible: it identifies the account the run
        // connects as, which is what `/api/status` prints as `client_id`, and it
        // is not the credential. The env-var NAME is visible for the same reason
        // fact 42 prints it — it is a name, not a value.
        assert_eq!(json["mqtt"]["username"], "meshdev");
        assert_eq!(json["mqtt"]["password_env"], "RR_MQTT_PW");
        assert_eq!(json["mqtt"]["url"], "mqtt://broker:1883");
        assert_eq!(json["mqtt"]["password"]["redacted"], true);
        assert_eq!(json["mqtt"]["password"]["len"], 7);
        assert!(redacted.contains(&"mqtt.password".to_string()));
        assert_eq!(json["channel"]["psk_b64"]["redacted"], true);
        assert_eq!(json["channel"]["psk_b64"]["len"], 44);
        assert_eq!(json["mc_channels"][0]["secret_b64"]["redacted"], true);
        // A key *path* is not a secret: hiding it makes the config unusable.
        assert_eq!(
            json["mc_advertise"]["key"],
            "/var/lib/rustrepeater/mc-identity.key"
        );
        assert_eq!(json["channel"]["name"], "dmb", "names stay");
        assert!(
            redacted.contains(&"channel.psk_b64".to_string())
                && redacted.contains(&"mc_channels[0].secret_b64".to_string()),
            "{redacted:?}"
        );
    }

    /// The `[mqtt]` password on its own: the key-name rule redacts it, the env
    /// var's *name* survives (fact 42 prints it), and `secret_paths` counts it —
    /// that is the list `write_toml` tightens the mode for and `apply` refuses to
    /// drop, so a file that gains a broker password through
    /// `POST /api/config/mqtt` is treated as a file that holds a secret.
    #[test]
    fn an_mqtt_password_is_redacted_and_its_env_name_is_not() {
        const MQTT_ONLY: &str = r#"
[mqtt]
enabled = true
url = "mqtt://127.0.0.1:1883"
username = "meshdev"
password = "hunter2"
password_env = "RR_MQTT_PW"
"#;
        let mut doc = MQTT_ONLY.parse::<toml::Value>().unwrap();
        let mut redacted = Vec::new();
        redact(&mut doc, "", &mut redacted);
        let json = serde_json::to_value(&doc).unwrap();
        let text = json.to_string();
        assert!(
            !text.contains("hunter2"),
            "the broker password must not appear: {text}"
        );
        assert_eq!(json["mqtt"]["password"]["redacted"], true);
        assert_eq!(json["mqtt"]["password"]["len"], 7);
        assert_eq!(
            json["mqtt"]["password_env"], "RR_MQTT_PW",
            "the variable's name is not the secret"
        );
        assert_eq!(json["mqtt"]["username"], "meshdev");
        assert!(
            redacted.contains(&"mqtt.password".to_string()),
            "{redacted:?}"
        );
        // The same list drives `write_toml`'s 0600 tightening and `apply`'s
        // secret-loss refusal: a stored broker password is a held secret.
        assert!(secret_paths(MQTT_ONLY).contains("mqtt.password"));
    }

    #[test]
    fn a_url_with_credentials_loses_them_and_keeps_the_host() {
        // `url` is not a secret-looking key name, so this is the one value the
        // name-based rule would miss — and `[mqtt] url` is exactly where an
        // operator might paste `mqtt://user:pw@host`, because every other client
        // takes credentials that way. The host must survive: it is what the
        // operator is troubleshooting.
        // The fixture's own `[mqtt] url` is rewritten rather than a second table
        // appended: TOML refuses a duplicate `[mqtt]` header, and a test that
        // failed to parse would prove nothing about redaction.
        let text = WITH_SECRETS.replace(
            r#"url = "mqtt://broker:1883""#,
            r#"url = "mqtt://sue:hunter2@broker.example:1883""#,
        );
        assert_ne!(text, WITH_SECRETS, "the fixture lost its url");
        let mut doc = text.parse::<toml::Value>().unwrap();
        let mut redacted = Vec::new();
        redact(&mut doc, "", &mut redacted);
        let json = serde_json::to_value(&doc).unwrap();
        let shown = json.to_string();
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(!shown.contains("sue:"), "{shown}");
        assert_eq!(json["mqtt"]["url"]["redacted"], "credentials");
        assert_eq!(
            json["mqtt"]["url"]["url"], "mqtt://broker.example:1883",
            "the host is the useful part"
        );
        assert!(redacted.contains(&"mqtt.url".to_string()), "{redacted:?}");

        // A password-less URL is not redacted at all: hiding nothing would make
        // `redacted` mean "this field was looked at", which is not a fact.
        let plain = WITH_SECRETS.replace(
            r#"url = "mqtt://broker:1883""#,
            r#"url = "mqtt://broker.example:1883""#,
        );
        assert_ne!(plain, WITH_SECRETS, "the fixture lost its url");
        let mut doc = plain.parse::<toml::Value>().unwrap();
        let mut redacted = Vec::new();
        redact(&mut doc, "", &mut redacted);
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(json["mqtt"]["url"], "mqtt://broker.example:1883");
        assert!(
            !redacted.iter().any(|p| p.ends_with(".url")),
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
        // Three, not two: `[mqtt] password` is a secret by name too, and the
        // point of counting them is that a candidate which drops one is a
        // downgrade the operator would only discover at the broker.
        let before = secret_paths(WITH_SECRETS);
        assert_eq!(before.len(), 3, "{before:?}");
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
            warnings
                .iter()
                .any(|w| w.contains("frames cannot complete")),
            "expected a coverage warning, got {warnings:?}"
        );
        // Anything `Config::validate` refuses is a 400 with its message.
        let bad = format!("{WITH_SECRETS}\n[relay]\nscan = \"telepathy\"\n");
        let err = check(&bad).expect_err("an unknown scan mode is refused");
        assert!(err.contains("scan"), "{err}");
    }

    /// The listener's credential policy is not a warning, and not a token-only
    /// claim. Both halves are the same bug: a slot edit answered
    /// `[web] has no token: the API is unauthenticated (loopback only)` — a
    /// sentence about a table the request never touched, on a run that was in
    /// fact guarded by `admin_password_hash` — and `effective.authenticated`
    /// said `false` about that same guarded listener.
    #[test]
    fn a_credential_free_listener_is_not_a_warning_and_a_password_is_authentication() {
        let open = format!("{WITH_SECRETS}\n[web]\nlisten = \"127.0.0.1:8080\"\n");
        let (cfg, warnings) = check(&open).expect("an unauthenticated listener is legal");
        assert!(
            warnings.is_empty(),
            "the scan plan is what `check` warns about: {warnings:?}"
        );
        assert_eq!(summary(&cfg)["authenticated"], false, "nothing is armed");

        // The password alone opens the API, so it alone answers `authenticated`.
        let hash = crate::auth::cheap_hash("panel-open");
        let pw = format!("{open}admin_password_hash = \"{hash}\"\n");
        let (cfg, warnings) = check(&pw).expect("a hashed password is valid");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            summary(&cfg)["authenticated"],
            true,
            "a password-guarded listener is authenticated"
        );

        // And the open listener still gets told, once, where it belongs: the
        // startup note, which is the mechanism `check` no longer duplicates.
        let wide: Config = toml::from_str(
            &pw.replace("listen = \"127.0.0.1:8080\"", "listen = \"0.0.0.0:8080\"")
                .replace(&format!("admin_password_hash = \"{hash}\"\n"), ""),
        )
        .unwrap();
        assert!(
            wide.web.open_api_note().is_some(),
            "the wide bind with no credential is still said out loud at startup"
        );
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
        assert_eq!(v["channels"][1]["name"], "LongFast");
        assert_eq!(v["channels"][1]["builtin"], true);
        assert!(v["channels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["protocol"] == "meshcore"));
        assert_eq!(
            v["mc_advertise"]["key"],
            "/var/lib/rustrepeater/mc-identity.key"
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

    /// Firmware's published defaults as the API serves them. The **RX-only** one
    /// (Meshtastic's unnamed PSK #1, hash `02`) stays *beside* the file's table,
    /// because it answers any unclaimed hash and no caller may pick it. The two
    /// public **TX** rows (`LongFast`, MeshCore's `Public`) are inside `channels`,
    /// marked `builtin: true`, because a send names them — and neither takes the
    /// egress from a file row. The RX defaults switch is
    /// `[relay] default_channel`, not a channel write.
    #[test]
    fn the_rx_defaults_stay_beside_the_file_and_the_tx_row_is_builtin() {
        let cfg = check(WITH_SECRETS).unwrap().0;
        let v = summary(&cfg);
        let d = &v["default_channel"]["meshtastic"];
        assert_eq!(d["armed"], true, "on by default, because the key is free");
        assert_eq!(
            d["builtin"], true,
            "the file's own key is a different one here"
        );
        assert_eq!(d["psk_index"], 1);
        assert_eq!(d["hash"], "02", "unnamed + #1: firmware's own default");
        assert_eq!(d["bytes"], 16);
        assert_eq!(
            d["is_tx_default"], false,
            "we never stamp air a key nobody chose"
        );
        assert_eq!(d["source"], "meshtastic-firmware");
        // MeshCore's built-in group channel, same flag, same standing. Its hash
        // is derived from the secret alone, so unlike Meshtastic's default it
        // answers one byte and the note has to say so rather than "any hash".
        let m = &v["default_channel"]["meshcore"];
        assert_eq!(m["armed"], true);
        assert_eq!(m["builtin"], true);
        assert_eq!(m["name"], "Public");
        assert_eq!(m["hash"], "11");
        assert_eq!(m["bytes"], 16);
        assert_eq!(
            m["is_tx_default"], false,
            "this file has its own `[[mc_channels]]` row, and that row keeps the egress"
        );
        assert_eq!(m["source"], "meshcore-firmware");
        // The two notes must keep the airframes' difference in their wording, in
        // as few words as the card can carry: Meshtastic's published key is tried
        // on *any* hash no row claims, MeshCore's answers *one* hash, and this
        // file's own `[[mc_channels]]` row is what a send signs with. Asserted as
        // the pair, because a note that blurred them would still read fine.
        assert!(
            m["note"].as_str().unwrap().contains("One hash")
                && !m["note"].as_str().unwrap().contains("any hash"),
            "the two airframes differ here, and the page must not blur it: {m}"
        );
        assert!(
            d["note"].as_str().unwrap().contains("any hash"),
            "Meshtastic's default is the one that is tried on any unclaimed hash: {d}"
        );
        assert!(
            m["note"].as_str().unwrap().contains("file's own rows"),
            "a file row owns the egress, and the note says so: {m}"
        );
        // The array a client enumerates is the *armed* table: the file's two rows
        // plus the two built-in public TX rows, which no editor can write. Only
        // the RX-only Meshtastic default stays beside the array as
        // `default_channel`, because it answers any unclaimed hash and no caller
        // may pick it by name.
        let rows = v["channels"].as_array().unwrap();
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert!(
            !rows.iter().any(|c| c["name"] == "default #1"),
            "the RX-only default (hash 02) never becomes a row: {}",
            v["channels"]
        );
        let builtins: Vec<&Value> = rows.iter().filter(|c| c["builtin"] == true).collect();
        assert_eq!(builtins.len(), 2, "{rows:?}");
        let lf = builtins
            .iter()
            .find(|c| c["protocol"] == "meshtastic")
            .expect("the explicit LongFast row");
        assert_eq!(lf["name"], "LongFast");
        assert_eq!(lf["hash"], "08");
        assert_eq!(lf["is_tx_default"], false);
        let pubmc = builtins
            .iter()
            .find(|c| c["protocol"] == "meshcore")
            .expect("the explicit MeshCore Public row");
        assert_eq!(pubmc["name"], "Public");
        assert_eq!(pubmc["hash"], "11");
        assert_eq!(
            pubmc["is_tx_default"], false,
            "mc_channels[0] holds the egress while the file has a row"
        );
        assert_eq!(pubmc["index"], -1, "not a file row, so no file index");
        // And no key is served, published or not. The bytes ship in every
        // firmware binary, which is not the same thing as this endpoint being
        // allowed to print key material: one exception is the hole every other
        // rule here closes, and a UI that shows one key line shows the next.
        let text = v.to_string();
        for form in [
            "1PG7OiApB1nwvP+rz05pAQ==",
            "d4f1bb",
            "1PG7OiAp",
            "izOH6cXN6mrJ5e26oRXNcg==",
            "8b3387e9c5cdea6ac9e5edbaa115cd72",
        ] {
            assert!(!text.contains(form), "no form of a key may appear: {form}");
        }
    }

    /// The explicit public egresses are the only built-in rows in `channels`: a
    /// `builtin: true` Meshtastic row for `LongFast` with firmware's PSK #1 facts
    /// and a MeshCore row for `Public` with the published group secret's facts.
    /// Each is suppressed only when the file's own row already *is* that channel,
    /// and neither ever appears in `channels_file`, the editor's half.
    #[test]
    fn the_public_longfast_tx_row_is_exposed_and_only_suppressed_by_the_same_channel() {
        let cfg = check(WITH_SECRETS).unwrap().0;
        let v = summary(&cfg);
        assert_eq!(
            v["default_channel"]["meshtastic"]["note"],
            "Tried against any hash not covered by a configured channel. Receive only.",
            "the note is one short line — the RX-only fact is `is_tx_default`, and \
             the TX row is its own `channels` entry"
        );
        assert_eq!(v["default_channel"]["meshtastic"]["is_tx_default"], false);
        let rows = v["channels"].as_array().unwrap();
        let lf = rows
            .iter()
            .find(|c| c["builtin"] == true)
            .expect("the explicit LongFast row");
        assert_eq!(lf["protocol"], "meshtastic");
        assert_eq!(lf["name"], "LongFast");
        assert_eq!(lf["index"], -1, "not a table position");
        assert_eq!(lf["hash"], "08");
        assert_eq!(lf["is_tx_default"], false);
        assert_eq!(lf["key"]["ok"], true);
        assert_eq!(lf["key"]["error"], Value::Null);
        assert_eq!(lf["key"]["bytes"], 16);
        assert_eq!(lf["key"]["psk_index"], 1);
        assert_eq!(lf["key"]["builtin"], true);
        assert_eq!(
            lf["key"]["note"],
            "firmware's published default key (PSK #1)"
        );

        // The MeshCore twin: `Public`, whose hash comes from the key alone, so
        // this row is addressable as one channel — and while the file has its own
        // `[[mc_channels]]` entry it is *not* the egress.
        let pubmc = rows
            .iter()
            .find(|c| c["protocol"] == "meshcore" && c["builtin"] == true)
            .expect("the explicit MeshCore Public row");
        assert_eq!(pubmc["name"], "Public");
        assert_eq!(pubmc["index"], -1);
        assert_eq!(pubmc["hash"], "11");
        assert_eq!(pubmc["is_tx_default"], false);
        assert_eq!(pubmc["key"]["ok"], true);
        assert_eq!(pubmc["key"]["error"], Value::Null);
        assert_eq!(pubmc["key"]["bytes"], 16);
        assert_eq!(pubmc["key"]["builtin"], true);
        assert_eq!(pubmc["key"]["psk_index"], Value::Null);
        assert_eq!(
            pubmc["key"]["note"], "MeshCore's published group secret",
            "a MeshCore channel has no PSK index; the note must not imply one"
        );

        // A file row that *is* LongFast + PSK #1 suppresses that duplicate; the
        // MeshCore row is unaffected, because suppression is per airframe.
        let doc = WITH_SECRETS
            .replace(
                "[channel]\nname = \"dmb\"",
                "[channel]\nname = \"LongFast\"",
            )
            .replace(
                "psk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"",
                "psk_b64 = \"AQ==\"",
            );
        let cfg = check(&doc).unwrap().0;
        let v = summary(&cfg);
        let rows = v["channels"].as_array().unwrap();
        let builtins: Vec<&Value> = rows.iter().filter(|c| c["builtin"] == true).collect();
        assert_eq!(builtins.len(), 1, "only MeshCore's row is left: {rows:?}");
        assert_eq!(builtins[0]["protocol"], "meshcore");
        let mt: Vec<_> = rows
            .iter()
            .filter(|c| c["protocol"] == "meshtastic")
            .collect();
        assert_eq!(mt.len(), 1, "{rows:?}");
        assert_eq!(mt[0]["name"], "LongFast");
        assert_eq!(mt[0]["hash"], "08");
        assert_eq!(mt[0]["is_tx_default"], true);
        assert_eq!(mt[0]["builtin"], false);

        // The same rule on the MeshCore side: a `[[mc_channels]]` row whose secret
        // *is* the published group secret is this channel under the operator's own
        // name, so the built-in row is dropped rather than doubled. The hash is
        // the key alone, so no name can make it a different channel.
        let doc = WITH_SECRETS.replace(
            "secret_b64 = \"AAAAAAAAAAAAAAAAAAAAAA==\"",
            "secret_b64 = \"izOH6cXN6mrJ5e26oRXNcg==\"",
        );
        let cfg = check(&doc).unwrap().0;
        let v = summary(&cfg);
        let rows = v["channels"].as_array().unwrap();
        let builtins: Vec<&Value> = rows.iter().filter(|c| c["builtin"] == true).collect();
        assert_eq!(builtins.len(), 1, "only LongFast is left: {rows:?}");
        assert_eq!(builtins[0]["protocol"], "meshtastic");
        let mc: Vec<_> = rows
            .iter()
            .filter(|c| c["protocol"] == "meshcore")
            .collect();
        assert_eq!(mc.len(), 1, "{rows:?}");
        assert_eq!(mc[0]["name"], "dmb", "the operator's label wins");
        assert_eq!(mc[0]["hash"], "11", "the published key, their name");
        assert_eq!(mc[0]["is_tx_default"], true);
        // …and the RX view stops calling it built-in: this file *did* choose it.
        assert_eq!(v["default_channel"]["meshcore"]["builtin"], false);
        assert_eq!(v["default_channel"]["meshcore"]["name"], "dmb");
        assert_eq!(
            v["default_channel"]["meshcore"]["is_tx_default"], true,
            "the row that suppresses the built-in is `mc_channels[0]`"
        );
        // (`channels_file` is the editor's half and is served by
        // `/api/config/effective` only; `effective_carries_the_file_channels_
        // beside_the_armed_ones` pins that a built-in never reaches it.)
    }

    /// Opting out is *said*, not implied by an absent field: the dashboard can
    // then tell the operator the public air will not decode here.
    #[test]
    fn default_channel_off_is_said_as_off() {
        let doc =
            WITH_SECRETS.replace("[channel]", "[relay]\ndefault_channel = false\n\n[channel]");
        let cfg = check(&doc).unwrap().0;
        let v = summary(&cfg);
        assert_eq!(v["default_channel"]["armed"], false);
        // Both halves say it too, so a page that reads one airframe's half cannot
        // render the other as armed by default.
        assert_eq!(v["default_channel"]["meshtastic"]["armed"], false);
        assert_eq!(v["default_channel"]["meshcore"]["armed"], false);
        assert_eq!(
            v["default_channel"].as_object().unwrap().len(),
            3,
            "an off switch has nothing else to report: {}",
            v["default_channel"]
        );
    }

    /// When the operator's `[channel]` *is* PSK #1, this object stops being a
    /// second row and names theirs — otherwise a client would render one key
    /// twice under two different names, and the vaguer label would win.
    #[test]
    fn a_configured_default_key_is_not_duplicated() {
        let doc = WITH_SECRETS.replace(
            "psk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"",
            "psk_b64 = \"AQ==\"",
        );
        let cfg = check(&doc).unwrap().0;
        let v = summary(&cfg);
        assert_eq!(v["default_channel"]["meshtastic"]["builtin"], false);
        assert_eq!(
            v["default_channel"]["meshtastic"]["name"], "dmb",
            "the operator's label wins"
        );
        assert_eq!(
            v["channels"][0]["key"]["psk_index"], 1,
            "a 1-byte psk is an index"
        );
        assert_eq!(
            v["channels"][0]["is_tx_default"], true,
            "and the file row is the egress"
        );
        assert_eq!(
            v["default_channel"]["meshtastic"]["is_tx_default"], false,
            "this one never is"
        );
    }

    /// The MeshCore half has the same suppression, keyed on the hash byte the
    /// engine compares rather than on the bytes: a row that answers `0x11` *is*
    /// this channel, whatever length the operator stored its secret as.
    #[test]
    fn a_configured_meshcore_public_key_is_not_duplicated() {
        let doc = WITH_SECRETS.replace(
            "secret_b64 = \"AAAAAAAAAAAAAAAAAAAAAA==\"",
            "secret_b64 = \"izOH6cXN6mrJ5e26oRXNcg==\"",
        );
        let cfg = check(&doc).unwrap().0;
        let v = summary(&cfg);
        let m = &v["default_channel"]["meshcore"];
        assert_eq!(
            m["builtin"], false,
            "the operator named this key themselves"
        );
        assert_eq!(m["name"], "dmb", "and their label is the honest one");
        assert_eq!(m["hash"], "11");
        let mc = v["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["protocol"] == "meshcore")
            .expect("the file row");
        assert_eq!(mc["hash"], "11", "the file row says the same");
    }

    /// A `#hashtag` row carries no key at all: MeshCore derives it from the name
    /// and publishes the derivation, so the row says where its key came from —
    /// the one case where naming the source tells the operator something they
    /// cannot infer from the table (`#lab` reads like a private name).
    #[test]
    fn a_hashtag_row_names_its_derivation_rather_than_a_secret() {
        let doc = format!("{WITH_SECRETS}\n[[mc_channels]]\nname = \"#lab\"\n");
        let cfg = check(&doc).unwrap().0;
        let v = summary(&cfg);
        let rows = v["channels"].as_array().unwrap();
        let row = rows
            .iter()
            .find(|c| c["name"] == "#lab")
            .expect("the hashtag row");
        assert_eq!(row["name"], "#lab");
        assert_eq!(
            row["key"]["ok"], true,
            "no secret in the file, and still armed"
        );
        assert_eq!(row["key"]["derived"], "hashtag-sha256");
        assert_eq!(row["key"]["bytes"], 16);
        assert_eq!(row["hash"], "80", "sha256(sha256(\"#lab\")[..16])[0]");
        assert_eq!(row["is_tx_default"], false, "it is not the first row");
        let keyed = rows
            .iter()
            .find(|c| c["protocol"] == "meshcore" && c["name"] == "dmb")
            .expect("the keyed MeshCore row");
        assert_eq!(
            keyed["key"]["derived"],
            Value::Null,
            "a row that holds a key does not claim a derivation"
        );
        // A name that is not a hashtag has no published derivation, and the
        // refusal is the sentence that tells the operator why. Like every other
        // unreadable key it is *said* in the row rather than refused by `check`:
        // the config still parses, and the run's own startup is where it becomes
        // a failure — a page that lost the whole table would hide the one line
        // the operator has to fix.
        let bad = format!("{WITH_SECRETS}\n[[mc_channels]]\nname = \"lab\"\n");
        let cfg = check(&bad).unwrap().0;
        let v = summary(&cfg);
        let row = v["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "lab")
            .expect("the bad row");
        assert_eq!(row["name"], "lab");
        assert_eq!(row["hash"], Value::Null, "no key, so no hash to show");
        assert_eq!(row["key"]["ok"], false);
        let err = row["key"]["error"].as_str().unwrap();
        assert!(err.contains("#hashtag"), "{err}");
        assert_eq!(row["key"]["derived"], Value::Null);
    }

    #[test]
    fn path_hash_is_shown_as_the_config_wrote_it() {
        assert_eq!(hex_or_auto("auto"), "auto");
        assert_eq!(hex_or_auto("0x7d"), "0x7D");
        assert_eq!(hex_or_auto("b4"), "0xB4");
        assert_eq!(hex_or_auto("not-a-byte"), "not-a-byte");
    }

    /// Gap 11's read half: the scope table round-trips from the file's own
    /// `transport_codes = [[0x1234, 0x5678]]` into the view as hex pairs, an
    /// empty table is served as `[]` rather than hidden, and the pair the view
    /// names is the pair [`McRelay::transport_allowed`] admits — the view is
    /// the engine's table, not a second opinion about it.
    #[test]
    fn the_transport_scope_view_round_trips_the_file_and_the_gate() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "mc-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[mc_relay]
enabled = true
path_hash = "0x7d1b09"
transport_codes = [[0x1234, 0x5678]]
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");
        let v = summary(&cfg);
        assert_eq!(
            v["mc_relay"]["transport_codes"],
            json!(["0x1234:0x5678"]),
            "the view names the declared scope as a hex pair"
        );
        // The view is the gate's own table: the first code it names is
        // relayable (`findMatch` matches `transport_codes[0]` only), and a
        // scope with another first code is not.
        assert!(cfg.mc_relay.transport_allowed(Some([0x1234, 0x5678])));
        assert!(cfg.mc_relay.transport_allowed(Some([0x1234, 0x9999])));
        assert!(!cfg.mc_relay.transport_allowed(Some([0x9999, 0x5678])));
        // An empty table is a real answer, served as `[]` — never null, never
        // absent, because a page that cannot see the table cannot tell "none
        // declared" from "the field does not exist".
        let bare: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "mc-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
"#,
        )
        .expect("parses");
        let v = summary(&bare);
        assert_eq!(
            v["mc_relay"]["transport_codes"],
            json!([]),
            "an empty table is served as an empty array"
        );
        assert!(
            !bare.mc_relay.transport_allowed(Some([0x1234, 0x5678])),
            "the default admits no specific scope"
        );
        assert!(
            bare.mc_relay.transport_allowed(Some([0x0000, 0x0000])),
            "the wildcard region is flood-allowed"
        );
    }

    /// The view answers the resolved question, not just the table key: `active`
    /// is the engine's own resolver (a slot opt-in survives a table that says
    /// false), and `egress` the honest target count over the *relaying MeshCore*
    /// slots — the pi-directional shape (2026-12-20) where an all-slots sum read
    /// "1 forward target" over a plan that could forward nothing.
    #[test]
    fn the_mc_relay_view_answers_the_resolved_state() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[[slots]]
name = "meshcore-2"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
relay = true

[mc_relay]
enabled = false
same_slot = false
path_hash = "0x7d1b09"
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");
        let v = summary(&cfg);
        assert_eq!(v["mc_relay"]["enabled"], json!(false), "the key as written");
        assert_eq!(
            v["mc_relay"]["active"],
            json!(true),
            "the slot opted in: the run relays whatever the table says"
        );
        assert_eq!(
            v["mc_relay"]["egress"],
            json!(0),
            "same_slot = false over one MeshCore slot: nowhere to leave"
        );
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

    /// The channel list answers three things and no others: the hash every frame
    /// header carries, whether the key decodes, and how long it is. The one
    /// thing it must never carry is the key, in any encoding.
    #[test]
    fn a_channel_is_described_by_hash_key_state_and_default() {
        let cfg = check(WITH_SECRETS).unwrap().0;
        let v = summary(&cfg);
        let ch = &v["channels"][0];
        assert_eq!(ch["protocol"], "meshtastic");
        assert_eq!(ch["name"], "dmb");
        assert_eq!(ch["index"], 0);
        assert_eq!(ch["key"]["ok"], true);
        assert_eq!(ch["key"]["bytes"], 32);
        assert_eq!(ch["key"]["error"], Value::Null);
        assert_eq!(ch["is_tx_default"], true);
        let hash = ch["hash"].as_str().expect("a 2-hex hash");
        assert_eq!(hash.len(), 2);
        let mc = v["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["protocol"] == "meshcore")
            .expect("the MeshCore row");
        assert_eq!(mc["key"]["bytes"], 16);
        assert_eq!(mc["is_tx_default"], true);
        assert!(
            !v.to_string().contains("AAECAwQFBgcICQoLDA0ODx"),
            "no channel key may appear in the summary"
        );
    }

    /// A key that will not decode has *no* hash to show: `hash` is null and the
    /// sentence lives in `key.error`. Keeping the sentence in `hash` (as a
    /// string) made "absent channel" and "broken key" the same field.
    ///
    /// The fixture is 40 bytes — not a *short* key, because firmware pads a short
    /// one and so do we: a 4-byte psk is usable (it decrypts what every other
    /// padded node decrypts), it just says so in `note`.
    #[test]
    fn an_unreadable_key_is_null_hash_plus_a_reason() {
        let broken = WITH_SECRETS.replace(
            r#"psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=""#,
            r#"psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJw==""#,
        );
        assert_ne!(broken, WITH_SECRETS);
        let cfg: Config = toml::from_str(&broken).expect("parses; only the key is wrong");
        let v = summary(&cfg);
        assert_eq!(v["channels"][0]["hash"], Value::Null);
        assert_eq!(v["channels"][0]["key"]["ok"], false);
        assert_eq!(v["channels"][0]["key"]["bytes"], Value::Null);
        let err = v["channels"][0]["key"]["error"].as_str().unwrap();
        assert!(err.contains("16 or 32"), "{err}");
    }

    /// A **short** psk is not an error: firmware pads it (or expands a 1-byte
    /// index) and every peer does the same, so refusing it would make us deaf to
    /// a channel that works. What the API owes the operator is the sentence —
    /// in `note` — and the hash that results, which is *not* the hash of the
    /// bytes they typed.
    #[test]
    fn a_short_psk_is_usable_and_says_what_was_done_to_it() {
        let padded = WITH_SECRETS.replace(
            r#"psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=""#,
            r#"psk_b64 = "AQID""#, // 3 bytes: AES-128 with the tail zeroed
        );
        let cfg: Config = toml::from_str(&padded).expect("parses");
        let v = summary(&cfg);
        assert_eq!(v["channels"][0]["key"]["ok"], true);
        assert_eq!(v["channels"][0]["key"]["bytes"], 16, "padded to AES-128");
        assert!(v["channels"][0]["key"]["note"]
            .as_str()
            .unwrap()
            .contains("padded"));
        assert_ne!(v["channels"][0]["hash"], Value::Null);
    }

    /// A key edit is a file write (`restart_required`), so the run's own table
    /// is the one being replaced. `effective` therefore carries the file's
    /// channels beside the armed ones, and the editor reads the file half; both
    /// halves speak only hash, decodability and length.
    #[test]
    fn effective_carries_the_file_channels_beside_the_armed_ones() {
        let path = scratch("file-channels");
        std::fs::write(&path, WITH_SECRETS).unwrap();
        let cfg = crate::config::load(&path).expect("the fixture loads");
        let api = crate::web::Api::new(Arc::new(crate::server::Shared::new("web", vec![])), &cfg);
        // The armed table is the file's two rows plus **both** built-in public TX
        // rows (`LongFast`, `Public`); the file half is the file's two rows alone.
        let v = effective_payload(&api);
        assert_eq!(v["channels"].as_array().unwrap().len(), 4);
        assert_eq!(v["channels_file"].as_array().unwrap().len(), 2);
        assert!(
            v["channels_file"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["builtin"] == false),
            "the editor's half never carries a built-in row"
        );

        // A third entry that only ever reached the file: the run cannot see it,
        // and neither can a stale reader.
        let text = format!(
            "{WITH_SECRETS}\n[[mc_channels]]\nname = \"late\"\nsecret_b64 = \"VVVVVVVVVVVVVVVVVVVVVQ==\"\n"
        );
        std::fs::write(&path, &text).unwrap();
        let v = effective_payload(&api);
        assert_eq!(
            v["channels"].as_array().unwrap().len(),
            4,
            "the run did not move"
        );
        let file = v["channels_file"].as_array().expect("file half present");
        assert_eq!(file.len(), 3);
        assert!(file.iter().any(|c| c["name"] == "late"));
        assert!(
            file.iter().all(|c| c["builtin"] == false),
            "the file half stays writable rows only"
        );
        assert!(
            !v.to_string().contains("AAECAwQFBgcICQoLDA0ODx"),
            "neither half serves a key"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// The identity half of the same rule as `channels_file`, and the one the
    /// cadence picker depends on: `POST /api/config/{adverts,nodeinfo,position}`
    /// writes the **file**, so an editor that re-read the *armed* table after
    /// writing it would show the operator the same 12 h they started with and
    /// look like a dead button. `*_file` is what the file says; the plain key is
    /// what this run armed. Pinned with the two actually disagreeing, because a
    /// test where they are equal proves nothing.
    #[test]
    fn the_identity_halves_separate_the_file_from_the_armed_run() {
        let path = scratch("identity-file-half");
        std::fs::write(&path, WITH_SECRETS).unwrap();
        let cfg = crate::config::load(&path).expect("the fixture loads");
        let api = crate::web::Api::new(Arc::new(crate::server::Shared::new("web", vec![])), &cfg);

        // Before any write the two halves agree, and both say the cadence MeshCore's
        // own repeater ships with, because this fixture names no interval.
        let before = effective_payload(&api);
        assert_eq!(
            before["mc_advertise"]["interval_s"],
            crate::config::MC_ADVERTISE_DEFAULT_INTERVAL_S,
            "one flood advert every 47 h by default (`simple_repeater/MyMesh.cpp:905`)"
        );
        assert_eq!(
            before["mc_advertise_file"]["interval_s"],
            crate::config::MC_ADVERTISE_DEFAULT_INTERVAL_S
        );

        // A hand edit to the file — the same one `POST /api/config/adverts` makes
        // for `interval_s` — moves only the file half.
        std::fs::write(
            &path,
            format!("{WITH_SECRETS}\n[position]\nenabled = true\nlat = 48.8584\nlon = 2.2945\ninterval_s = 3600\n"),
        )
        .unwrap();
        let after = effective_payload(&api);
        assert_eq!(
            after["mc_advertise"]["interval_s"],
            crate::config::MC_ADVERTISE_DEFAULT_INTERVAL_S,
            "the run did not move: a config write is not a reload"
        );
        // The disagreement the picker exists for: the file says 1 h, this run is
        // still on its own 47 h default, and the number that will actually go on
        // air is neither of those — it is the stationary raise. Three different
        // values on one card, and each one is true of a different thing.
        assert_eq!(
            after["position_file"]["interval_s"], 3600,
            "the editor's half shows what was just written"
        );
        assert_eq!(
            after["position"]["interval_s"],
            crate::config::POSITION_DEFAULT_INTERVAL_S,
            "the armed run"
        );
        assert_eq!(
            after["position_file"]["effective_interval_s"],
            crate::config::POSITION_STATIONARY_FLOOR_S,
            "and the file's own value is lifted to the stationary floor"
        );
        assert_eq!(after["position_file"]["interval_floor_s"], 21960);

        // A file that no longer parses is `null`, not the armed values restated:
        // a page must be able to say "the file does not parse" instead of showing
        // a number that would imply the write landed.
        std::fs::write(&path, "[web\nlisten = ").unwrap();
        let broken = effective_payload(&api);
        for key in ["mc_advertise", "nodeinfo", "position"] {
            assert_eq!(
                broken[&format!("{key}_file")],
                Value::Null,
                "an unparsable file is absent from the editor's half, not filled in"
            );
            assert_eq!(
                broken[key]["interval_s"],
                crate::config::default_interval_for_kind(key),
                "and the armed half still describes the run, on that table's own cadence"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    /// The served range and the routes' floors are **two different numbers**, and
    /// the split is the contract: `summary` serves `interval_min_s` as
    /// `BROADCAST_MIN_PICKER_S` — the fastest cadence the dashboard offers, the
    /// operator's "as soon as 3 hours" — for all three tables, while each route
    /// still accepts its own, lower floor for a hand-written or scripted body.
    /// The bench's own 900 s advert cadence lives below the picker's minimum and
    /// above the route's floor; if the picker rule ever became a validation rule,
    /// a working daemon would refuse to start. Both halves are pinned here: the
    /// served minimum, and a file faster than it still loading. The route-level
    /// writes (3600 s / 900 s accepted, below-floor refused naming the floor) are
    /// pinned by `advert_api::tests::an_interval_outside_its_range_is_refused_and_says_the_floor`.
    #[test]
    fn every_table_publishes_the_picker_range_while_the_routes_keep_their_floors() {
        let cfg = check(WITH_SECRETS).unwrap().0;
        let v = summary(&cfg);
        let max = crate::config::MAX_INTERVAL_S;
        assert_eq!(v["mc_advertise"]["interval_max_s"], max);
        assert_eq!(v["nodeinfo"]["interval_max_s"], max);
        assert_eq!(v["position"]["interval_max_s"], max);
        for key in ["mc_advertise", "nodeinfo", "position"] {
            assert_eq!(
                v[key]["interval_min_s"],
                crate::config::BROADCAST_MIN_PICKER_S,
                "{key} offers the dashboard's 3 h floor, not the route's own"
            );
            // And the route's floor beside it, because the editor's typed field
            // validates against **that**: a file the menu would not offer is still
            // a file the operator can write back from the same box.
            assert_eq!(
                v[key]["interval_route_min_s"],
                match key {
                    "mc_advertise" => crate::config::ADVERT_MIN_INTERVAL_S,
                    "nodeinfo" => crate::config::NODEINFO_MIN_INTERVAL_S,
                    _ => crate::config::POSITION_MIN_INTERVAL_S,
                },
                "{key} serves the floor its own route refuses under"
            );
            assert!(
                v[key]["interval_route_min_s"].as_u64().unwrap()
                    <= v[key]["interval_min_s"].as_u64().unwrap(),
                "{key}: the picker can never offer something the route refuses"
            );
            assert_eq!(
                v[key]["interval_default_s"],
                crate::config::default_interval_for_kind(key),
                "{key} names the cadence its own table arms, not a shared number"
            );
            // And that cadence sits **inside** the range the menu offers. A default
            // the picker could not express would show a fresh install with nothing
            // lit and a warning about its own default state; the three defaults were
            // chosen from the protocols, and this is what keeps them reachable from
            // the same three buttons.
            let dflt = v[key]["interval_default_s"].as_u64().unwrap();
            assert!(
                v[key]["interval_min_s"].as_u64().unwrap() <= dflt && dflt <= max,
                "{key}: a fresh file's cadence is a preset the menu can light up"
            );
        }
        // `[position]` serves the stationary raise beside the picker minimum: a
        // written value below it is lifted on air, and the route still accepts
        // from 1 s. The picker is never below a route's floor — that is what the
        // `.max(<floor>)` in `summary` is for.
        assert_eq!(
            v["position"]["interval_floor_s"],
            crate::config::POSITION_STATIONARY_FLOOR_S,
            "the floor is still served, as the value a smaller interval rises to"
        );
        // The other half of the split: a cadence faster than the picker's minimum
        // is still a legal file. 900 s is the bench's own advert interval — if
        // `check` ever refuses it, the deployed daemon does not start.
        let fast = WITH_SECRETS.replace(
            "[mc_advertise]\nenabled = true\n",
            "[mc_advertise]\nenabled = true\ninterval_s = 900\n",
        );
        let (fast_cfg, _) = check(&fast).expect("a 900 s advert cadence is still legal");
        assert_eq!(fast_cfg.mc_advertise.interval_s, 900);
        let fast_v = summary(&fast_cfg);
        assert_eq!(
            fast_v["mc_advertise"]["interval_s"], 900,
            "the file's own value is served as the armed interval"
        );
        assert_eq!(
            fast_v["mc_advertise"]["interval_min_s"],
            crate::config::BROADCAST_MIN_PICKER_S,
            "and the offered minimum does not move because the file holds less"
        );
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir();
        dir.join(format!(
            "rr-mode-{}-{tag}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// A backup of a config that holds a key is a copy of that key. It must not
    /// be world-readable just because the umask says `0644`, and the config
    /// itself must not stay group-readable once it holds one.
    #[test]
    fn a_key_bearing_config_and_its_backup_are_0600() {
        use std::os::unix::fs::PermissionsExt as _;
        let path = scratch("tighten");
        std::fs::write(&path, WITH_SECRETS).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let report = write_toml(&path, WITH_SECRETS, Some(WITH_SECRETS)).expect("write");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(&path),
            0o600,
            "a config with a key is not group-readable"
        );
        assert_eq!(
            mode(std::path::Path::new(&report.backup)),
            0o600,
            "the backup is a copy of the key and must be private too"
        );
        let w = report.warning.expect("the mode change is reported");
        assert!(w.contains("644 -> 600"), "{w}");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&report.backup);
    }

    /// The other half of the rule: a config with no keys in it keeps the mode it
    /// had, because a slot edit has no business narrowing a file.
    #[test]
    fn a_slot_only_config_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let text = WITH_SECRETS.split("[channel]").next().unwrap().to_owned();
        let path = scratch("keep");
        std::fs::write(&path, &text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let report = write_toml(&path, &text, None).expect("write");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
        assert!(report.warning.is_none());
        let _ = std::fs::remove_file(&path);
    }
    /// Gap 10's read half: an AEAD row's served hash is the one the run armed,
    /// not the CTR hash. The flag changes the header byte, so a page that showed
    /// `6B` for a channel on the air as `C5` would name a hash no frame carries.
    #[test]
    fn an_aead_channels_served_hash_is_the_one_it_answers() {
        let cfg: Config = toml::from_str(
            r#"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[channel]
name = "dmb"
psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="
use_aead = true
"#,
        )
        .expect("parses");
        cfg.validate().expect("validates");
        let v = summary(&cfg);
        let row = v["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "dmb")
            .expect("the configured row");
        assert_eq!(row["use_aead"], true);
        let psk = cfg
            .channel
            .as_ref()
            .expect("a channel")
            .psk()
            .expect("the key decodes");
        assert_eq!(
            row["hash"].as_str().unwrap(),
            format!(
                "{:02X}",
                rustmesh_meshtastic::crypto::channel_hash_aead(b"dmb", &psk)
            ),
            "the served hash is the AEAD one"
        );
        assert_ne!(
            row["hash"].as_str().unwrap(),
            format!(
                "{:02X}",
                rustmesh_meshtastic::crypto::channel_hash(b"dmb", &psk)
            ),
            "and it differs from the CTR hash — that is the point of the flag"
        );
    }

    /// The paste-a-candidate route goes the same way as every structured write:
    /// the file moves and the run reloads itself, because "Apply" on a page that
    /// staged the change for a later manual restart is the dance this field
    /// exists to remove.
    #[tokio::test]
    async fn an_apply_reloads_the_run_without_being_asked() {
        let path = scratch("apply-reload");
        std::fs::write(&path, WITH_SECRETS).unwrap();
        let cfg = crate::config::load(&path).expect("the fixture loads");
        let api = Arc::new(crate::web::Api::new(
            Arc::new(crate::server::Shared::new("web", vec![])),
            &cfg,
        ));
        let candidate = WITH_SECRETS.replace(r#"username = "meshdev""#, r#"username = "meshop""#);
        assert_ne!(candidate, WITH_SECRETS, "the candidate must move a key");

        let res = crate::web::router(api.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/config/apply")
                    .header("content-type", "application/toml")
                    .body(Body::from(candidate))
                    .expect("the request"),
            )
            .await
            .expect("the router");
        let (parts, body) = res.into_parts();
        let bytes = http_body_util::BodyExt::collect(body)
            .await
            .expect("the body collects")
            .to_bytes();
        let v: Value = serde_json::from_slice(&bytes).expect("a JSON answer");
        assert_eq!(parts.status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true, "{d}");
        assert_eq!(d["restarting"], true, "{d}");
        assert_eq!(d["note"], "restarting", "{d}");
        assert_eq!(
            d["restart_required"], true,
            "the loop has not left yet: {d}"
        );
        assert!(
            d["backup"] != Value::Null,
            "the file it replaced is kept: {d}"
        );
        let written = std::fs::read_to_string(&path).expect("read the file back");
        assert!(
            written.contains("meshop"),
            "the candidate is the file: {written}"
        );
        assert_eq!(
            take_parked_restart(&api.shared).await,
            Some(crate::restart::Target::Same),
            "the loop is what reloads, and this write asked it"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}.bak", path.display()));
    }

    /// `?restart=false` is what a script staging several applies behind one reload
    /// sends — the body here is raw TOML, so the flag cannot be a body field — and
    /// the answer keeps the route's own clause because with nothing parked that
    /// clause is the whole answer to "when does this take effect".
    #[tokio::test]
    async fn a_staged_apply_writes_the_file_and_parks_nothing() {
        let path = scratch("apply-staged");
        std::fs::write(&path, WITH_SECRETS).unwrap();
        let cfg = crate::config::load(&path).expect("the fixture loads");
        let api = Arc::new(crate::web::Api::new(
            Arc::new(crate::server::Shared::new("web", vec![])),
            &cfg,
        ));
        let candidate = WITH_SECRETS.replace(r#"username = "meshdev""#, r#"username = "meshop""#);

        let res = crate::web::router(api.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/config/apply?restart=false")
                    .header("content-type", "application/toml")
                    .body(Body::from(candidate))
                    .expect("the request"),
            )
            .await
            .expect("the router");
        let (parts, body) = res.into_parts();
        let bytes = http_body_util::BodyExt::collect(body)
            .await
            .expect("the body collects")
            .to_bytes();
        let v: Value = serde_json::from_slice(&bytes).expect("a JSON answer");
        assert_eq!(parts.status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(v["data"]["note"], "restart to apply", "{v}");
        assert_eq!(v["data"]["restart_required"], true, "{v}");
        assert_eq!(api.shared.take_restart(), None, "staged, not parked");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}.bak", path.display()));
    }

    /// Pasting back what the file already says is the no-op, and it is the case
    /// that must not cost a radio gap even with the default in force: nothing
    /// moved, so nothing needs arming, and no backup is made either.
    #[tokio::test]
    async fn an_apply_that_changed_nothing_parks_nothing() {
        let path = scratch("apply-noop");
        std::fs::write(&path, WITH_SECRETS).unwrap();
        let cfg = crate::config::load(&path).expect("the fixture loads");
        let api = Arc::new(crate::web::Api::new(
            Arc::new(crate::server::Shared::new("web", vec![])),
            &cfg,
        ));

        let res = crate::web::router(api.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/config/apply")
                    .header("content-type", "application/toml")
                    .body(Body::from(WITH_SECRETS))
                    .expect("the request"),
            )
            .await
            .expect("the router");
        let (parts, body) = res.into_parts();
        let bytes = http_body_util::BodyExt::collect(body)
            .await
            .expect("the body collects")
            .to_bytes();
        let v: Value = serde_json::from_slice(&bytes).expect("a JSON answer");
        assert_eq!(parts.status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false, "{v}");
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(v["data"]["written"], Value::Null, "{v}");
        assert_eq!(v["data"]["restart_required"], false, "{v}");
        assert_eq!(api.shared.take_restart(), None, "a no-op never reloads");
        assert!(
            !std::path::Path::new(&format!("{}.bak", path.display())).exists(),
            "and a no-op backs up nothing it did not replace"
        );
        let _ = std::fs::remove_file(&path);
    }
}
