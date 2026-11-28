//! The OpenAPI 3.1 contract, served at `/openapi.json`.
//!
//! Hand-written rather than derived from the handlers, and *checked* against
//! them: `web::tests` asserts this document's path/method set equals
//! [`super::ROUTES`], and that every entry answers on the live router instead of
//! 404ing. That is the whole reason to keep a contract "from day one" — a doc
//! nobody verifies is a doc that quietly stops being true.

use serde_json::{json, Value};

/// `token_required` only changes what the document *claims*: with a token
/// configured, every `/api/*` operation carries the bearer security
/// requirement, so a client learns it must authenticate before it gets a 401
/// and starts guessing.
pub fn doc(token_required: bool) -> Value {
    let error = json!({
        "type": "object",
        "properties": {
            "ok": {"type": "boolean", "examples": [false]},
            "error": {"type": "string"},
            "code": {
                "type": "string",
                "description": "Machine-readable reason: `monitor` (TX refused in RX-only mode) or `secret_loss` (an apply would drop keys).",
                "enum": ["monitor", "secret_loss"]
            }
        },
        "required": ["ok", "error"]
    });
    let ok = |data: Value| {
        json!({
            "type": "object",
            "properties": {"ok": {"type": "boolean", "examples": [true]}, "data": data},
            "required": ["ok", "data"]
        })
    };
    let mut paths = serde_json::Map::new();
    for (path, ops) in [
        (
            "/",
            json!({"get": {"summary": "The dashboard (serves the React SPA) for a browser; otherwise the machine-readable index",
                           "responses": ok(json!({"type": "object"}))}}),
        ),
        (
            "/openapi.json",
            json!({"get": {"summary": "This contract",
                           "responses": ok(json!({"type": "object"}))}}),
        ),
        (
            "/api/status",
            json!({"get": {
            "summary": "Run status: version, radio, mode, per-slot counters, duty, stats",
            "description": "The same payload as the companion socket's `status` command, so `rr-cli ctl status` and this endpoint cannot disagree.",
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "version": {"type": "string"},
                    "radio": {"type": "string"},
                    "monitor": {"type": "boolean", "description": "True when this run is RX-only."},
                    "events": {"type": "integer", "description": "Events ever recorded: the live cursor's starting point."},
                    "stats": {"type": "object"},
                    "slots": {"type": "array", "items": {"$ref": "#/components/schemas/SlotRow"}},
                    "duty": {"type": "object", "properties": {
                        "used_ms": {"type": "integer"}, "budget_ms": {"type": "integer"}}}
                }
            }))}}),
        ),
        (
            "/api/packets",
            json!({"get": {
            "summary": "The event ring: newest-first, or from a cursor",
            "parameters": [
                {"name": "n", "in": "query", "schema": {"type": "integer", "default": 50}},
                {"name": "kind", "in": "query", "schema": {"type": "string"},
                 "description": "Filter by event kind (`rx-mt`, `rx-mc`, `tx`, `tx-err`, `tx-refused`, …)"},
                {"name": "since", "in": "query", "schema": {"type": "integer"},
                 "description": "Return events with `seq` greater than this, oldest first"}
            ],
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "events": {"type": "array", "items": {"$ref": "#/components/schemas/LogEvent"}},
                    "cursor": {"type": "integer", "description": "Highest `seq` in this reply; pass it back as `since`."},
                    "truncated": {"type": "boolean", "description": "True when the ring had already evicted events after `since`."}
                }
            }))}}),
        ),
        (
            "/api/nodes",
            json!({"get": {
            "summary": "Neighbours heard (MeshCore adverts, Meshtastic headers)",
            "parameters": [{"name": "n", "in": "query", "schema": {"type": "integer", "default": 50}}],
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "count": {"type": "integer"},
                    "nodes": {"type": "array", "items": {"$ref": "#/components/schemas/Neighbour"}}
                }
            }))}}),
        ),
        (
            "/api/send",
            json!({"post": {
            "summary": "Queue a one-shot transmit (the scan loop sends it between dwells)",
            "description": "Refused with 409 while the run is in monitor mode. The radio is never touched by this request itself.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"], "default": "meshtastic"}
                },
                "required": ["text"]
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {"queued": {"type": "boolean"}}})),
                "400": {"description": "Missing text, or an unknown protocol", "content": {"application/json": {"schema": error}}},
                "409": {"description": "Monitor run: TX refused", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/shutdown",
            json!({"post": {
                "summary": "Cooperative stop (the run still flushes its state; Ctrl-C does not)",
                "responses": ok(json!({"type": "object", "properties": {"stopping": {"type": "boolean"}}}))}}),
        ),
        (
            "/api/events",
            json!({"get": {
            "summary": "Live event stream (websocket)",
            "description": "Frames: `hello`, optional `backlog`/`truncated`, then one `LogEvent` per message, and `lag` when this connection fell behind the fan-out (resync from `/api/packets?since=`). A websocket cannot set headers, so `?token=` is accepted here.",
            "parameters": [
                {"name": "kind", "in": "query", "schema": {"type": "string"}, "description": "Comma-separated kinds to keep; omit for all"},
                {"name": "since", "in": "query", "schema": {"type": "integer"}, "description": "Replay from this cursor before going live"},
                {"name": "n", "in": "query", "schema": {"type": "integer", "default": 100}, "description": "Backlog cap (max 500)"}
            ],
            "responses": {
                "101": {"description": "Switching protocols; the message frames are the payload"},
                "400": {"description": "A plain GET: this route only answers a websocket upgrade"},
                "401": {"$ref": "#/components/responses/Unauthorized"}
            }}}),
        ),
        (
            "/api/config",
            json!({"get": {
            "summary": "The running config file, with secrets redacted, plus what it derives to",
            "description": "`redacted` lists the dotted paths that were replaced. `[mc_advertise] key` is a path and stays visible; the key file itself is never read. `matches_running` is false after an apply that has not been restarted into.",
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "source": {"type": ["string", "null"]},
                    "matches_running": {"type": "boolean"},
                    "redacted": {"type": "array", "items": {"type": "string"}},
                    "config": {"type": "object"},
                    "effective": {"$ref": "#/components/schemas/Effective"}
                }
            }))}}),
        ),
        (
            "/api/config/effective",
            json!({"get": {
                "summary": "What the config means after derivation: dwell, preamble, sync word, coverage, CAD plan, duty",
                "responses": ok(json!({"$ref": "#/components/schemas/Effective"}))}}),
        ),
        (
            "/api/config/validate",
            json!({"post": {
            "summary": "Parse and cross-check a candidate config; writes nothing",
            "description": "Body is either raw TOML (`--data-binary @file.toml`) or `{\"text\": \"…\"}`. `warnings` are settings that are legal and still hurt, like a dwell shorter than the frame it expects.",
            "parameters": [{"name": "plan", "in": "query", "schema": {"type": "boolean", "default": true}}],
            "requestBody": {"required": true, "content": {
                "application/toml": {"schema": {"type": "string"}},
                "application/json": {"schema": {"type": "object", "properties": {"text": {"type": "string"}}}}
            }},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "valid": {"type": "boolean"},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "effective": {"$ref": "#/components/schemas/Effective"}}})),
                "400": {"description": "Invalid config; `error` is the validator's message", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/apply",
            json!({"post": {
            "summary": "Validate, back up and write the config file — then say `restart_required`",
            "description": "The scan loop keeps the config it armed with: applying does not retune a live run. Refused with 409 `secret_loss` when the candidate drops a secret the running config holds, because the redacted config this API serves cannot be round-tripped.",
            "parameters": [{"name": "allow_secret_loss", "in": "query", "schema": {"type": "boolean", "default": false}}],
            "requestBody": {"required": true, "content": {
                "application/toml": {"schema": {"type": "string"}},
                "application/json": {"schema": {"type": "object", "properties": {"text": {"type": "string"}}}}
            }},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "written": {"type": "string"},
                    "backup": {"type": "string"},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "warnings": {"type": "array", "items": {"type": "string"}}}})),
                "400": {"description": "Invalid config", "content": {"application/json": {"schema": error}}},
                "409": {"description": "No config file to write, or the candidate would drop secrets",
                        "content": {"application/json": {"schema": error}}}
            }}}),
        ),
    ] {
        for (verb, op) in ops.as_object().expect("operations") {
            let mut entry = paths
                .get(path)
                .cloned()
                .unwrap_or_else(|| json!({"x-summary-hidden": true}));
            entry.as_object_mut().unwrap().remove("x-summary-hidden");
            entry
                .as_object_mut()
                .unwrap()
                .insert(verb.clone(), op.clone());
            paths.insert(path.to_string(), entry);
        }
    }

    let mut doc = json!({
        "openapi": "3.1.0",
        "info": {
            "title": "rustrepeater API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "One repeater run: its slots, what it has heard, and the two things it will do on request (transmit, stop). The scan loop owns the radio, so nothing here touches the chip directly."
        },
        "paths": paths,
        "components": {
            "schemas": {
                "LogEvent": {
                    "type": "object",
                    "properties": {
                        "seq": {"type": "integer", "description": "Monotonic cursor, 1-based"},
                        "ts": {"type": "integer", "description": "Unix seconds"},
                        "kind": {"type": "string", "examples": ["rx-mt", "rx-mc", "tx", "tx-err"]},
                        "line": {"type": "string", "description": "The same text the daemon prints"}
                    },
                    "required": ["seq", "ts", "kind", "line"]
                },
                "SlotRow": {
                    "type": "object",
                    "description": "One slot's plan and counters. `sync_word` is on every row because a slot on a foreign sync word reports rx=0 with no error at all.",
                    "properties": {
                        "name": {"type": "string"},
                        "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                        "freq_hz": {"type": "integer"},
                        "sf": {"type": "integer"},
                        "bw_khz": {"type": "integer"},
                        "cr": {"type": "integer"},
                        "ldro": {"type": "string", "enum": ["on", "off", "auto"]},
                        "sync_word": {"type": "integer"},
                        "preamble": {"type": "integer"},
                        "dwell_ms": {"type": "integer"},
                        "rx": {"type": "integer"},
                        "tx": {"type": "integer"},
                        "tx_ms": {"type": "integer"},
                        "active": {"type": "boolean", "description": "The slot being dwelled in right now"},
                        "duty_used_ms": {"type": "integer"},
                        "duty_budget_ms": {"type": "integer"},
                        "signal": {"$ref": "#/components/schemas/SignalView"}
                    }
                },
                "SignalView": {
                    "type": "object",
                    "description": "What arriving frames measured — not a noise sweep. A failed packet-status read is skipped, never recorded as 0 dBm.",
                    "properties": {
                        "samples": {"type": "integer"},
                        "rssi_last": {"type": ["integer", "null"], "description": "dBm"},
                        "rssi_min": {"type": ["integer", "null"]},
                        "rssi_max": {"type": ["integer", "null"]},
                        "snr_last": {"type": ["number", "null"], "description": "dB"},
                        "snr_min": {"type": ["number", "null"]},
                        "snr_max": {"type": ["number", "null"]},
                        "rssi_hist": {
                            "type": "array",
                            "items": {"type": "integer"},
                            "description": "16 buckets of 4 dB from −124 dBm"
                        }
                    }
                },
                "Neighbour": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "proto": {"type": "string"},
                        "name": {"type": ["string", "null"], "description": "From an advert: a claim, not a verified identity"},
                        "kind": {"type": ["string", "null"]},
                        "heard": {"type": "integer"},
                        "last_seen": {"type": "integer"},
                        "rssi": {"type": ["integer", "null"]},
                        "snr4": {"type": ["integer", "null"], "description": "Quarter-dB"},
                        "lat": {"type": ["number", "null"]},
                        "lon": {"type": ["number", "null"]}
                    }
                },
                "Effective": {
                    "type": "object",
                    "description": "The derived plan: what the radio will be told, not what the file happened to spell.",
                    "properties": {
                        "scan": {"type": "string", "enum": ["dwell", "cad"]},
                        "role": {"type": "string"},
                        "slots": {"type": "array", "items": {"type": "object"}},
                        "coverage": {"type": "object"},
                        "cad": {"type": "object"},
                        "channels": {"type": "array", "items": {"type": "object"}}
                    }
                }
            },
            "responses": {
                "Unauthorized": {
                    "description": "Missing or incorrect bearer token",
                    "content": {"application/json": {"schema": error}}
                }
            },
            "securitySchemes": {
                "bearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "description": "The `[web] token` (or the variable named by `token_env`). Websocket clients may pass it as `?token=`."
                }
            }
        }
    });
    if token_required {
        doc["security"] = json!([{"bearerAuth": []}]);
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_document_is_well_formed_json_and_names_every_schema_it_refs() {
        let doc = doc(true);
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["security"][0]["bearerAuth"], json!([]));
        let text = doc.to_string();
        // Every $ref points at something this document defines.
        let mut stack = vec![doc.clone()];
        let mut refs = Vec::new();
        while let Some(v) = stack.pop() {
            match v {
                Value::Object(map) => {
                    for (k, child) in map {
                        if k == "$ref" {
                            refs.push(child.as_str().unwrap().to_string());
                        }
                        stack.push(child);
                    }
                }
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        assert!(!refs.is_empty());
        for r in refs {
            let path = r.trim_start_matches("#/");
            let mut node = &doc;
            for part in path.split('/') {
                node = &node[part];
                assert!(!node.is_null(), "{r} does not resolve");
            }
        }
        assert!(text.contains("restart_required"));
    }

    #[test]
    fn security_is_only_claimed_when_a_token_is_configured() {
        assert!(doc(false).get("security").is_none());
        assert!(doc(true)["security"].is_array());
    }
}
