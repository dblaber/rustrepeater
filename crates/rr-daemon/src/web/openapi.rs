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
                "description": "Machine-readable refusal: `monitor` (TX refused in RX-only mode), `secret_loss` (an apply would drop keys), `not_loopback` / `bad_key` / `name_mismatch` / `ambiguous_channel` (channel key writes)."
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
                        "used_ms": {"type": "integer"}, "budget_ms": {"type": "integer"}}},
                    "now": {"type": "integer", "description": "This run's Unix clock. Every `next_epoch` on this payload counts down against **it**, not the reader's clock."},
                    "identity": {"$ref": "#/components/schemas/Identity"},
                    "mqtt": {"$ref": "#/components/schemas/BusState"}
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
            "/api/snoop",
            json!({"get": {
            "summary": "Every frame the receiver heard, as fields (the snoop ring)",
            "description": "Separate from `/api/packets`: a larger ring with its own cursor, and structured rows instead of prose. `text` appears only for frames an armed channel decrypted — there is no option that decrypts more, because there is no key here the operator did not put there. A frame nobody can open is still a row (`decoded: false`), which is a different fact from hearing nothing.",
            "parameters": [
                {"name": "n", "in": "query", "schema": {"type": "integer", "default": 200, "maximum": 5000}},
                {"name": "since", "in": "query", "schema": {"type": "integer"}, "description": "Rows with `seq` greater than this, oldest first"},
                {"name": "protocol", "in": "query", "schema": {"type": "string", "enum": ["meshtastic", "meshcore", "mt", "mc"]}},
                {"name": "kind", "in": "query", "schema": {"type": "string", "enum": ["text", "advert", "frame"]}},
                {"name": "decoded", "in": "query", "schema": {"type": "string"}, "description": "`1`/`true`/`yes`: only rows a channel opened"}
            ],
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "events": {"type": "array", "items": {"$ref": "#/components/schemas/SnoopEntry"}},
                    "cursor": {"type": "integer", "description": "Highest `seq` seen by the scan; pass it back as `since`."},
                    "count": {"type": "integer"},
                    "truncated": {"type": "boolean", "description": "True when the ring had already evicted rows after `since`."},
                    "retained": {"type": "integer", "description": "Rows the ring holds now"},
                    "capacity": {"type": "integer"},
                    "heard": {"type": "integer", "description": "Rows ever recorded, including evicted ones"}
                }
            }))}}),
        ),
        (
            "/api/snoop/events",
            json!({"get": {
            "summary": "The snoop ring as a stream (websocket)",
            "description": "Same contract as `/api/events`: subscribe before the backlog is read, follow by cursor, `lag` when this connection fell behind. With `since` it replays first; without it, live rows only. Filters apply to the stream as well as the backlog.",
            "parameters": [
                {"name": "since", "in": "query", "schema": {"type": "integer"}},
                {"name": "n", "in": "query", "schema": {"type": "integer", "default": 200}},
                {"name": "protocol", "in": "query", "schema": {"type": "string"}},
                {"name": "kind", "in": "query", "schema": {"type": "string"}},
                {"name": "decoded", "in": "query", "schema": {"type": "string"}}
            ],
            "responses": {
                "101": {"description": "Switching protocols; each message is a `SnoopEntry`, or a `hello`/`backlog`/`truncated`/`lag` frame"},
                "400": {"description": "A plain GET: this route only answers a websocket upgrade"},
                "401": {"$ref": "#/components/responses/Unauthorized"}
            }}}),
        ),
        (
            "/api/metrics",
            json!({"get": {
            "summary": "Engine counters aggregated into one-minute buckets",
            "description": "Every value except `decoded` (counted where the decrypt happens) and `neighbours` (a gauge) is a delta of a counter `/api/status` also serves, so the chart and `ctl status` cannot disagree. Buckets are zero-filled for quiet minutes and are not persisted across a restart, because the counters they are differenced from are since-start.",
            "parameters": [
                {"name": "minutes", "in": "query", "schema": {"type": "integer", "default": 60, "maximum": 720}, "description": "Window length; clamped to the ring"}
            ],
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "window": {"type": "object", "properties": {
                        "minutes": {"type": "integer"}, "from": {"type": "integer"}, "to": {"type": "integer"},
                        "retained_minutes": {"type": "integer"}, "capacity_minutes": {"type": "integer"}}},
                    "series": {"type": "array", "items": {"$ref": "#/components/schemas/MetricBucket"}},
                    "summary": {"type": "object", "description": "Sums over the window, plus `peak_frames_per_minute` and `active_minutes`"},
                    "slots": {"type": "array", "items": {"$ref": "#/components/schemas/SlotRow"}},
                    "totals": {"type": "object", "description": "The since-start counters"},
                    "duty": {"type": "object"},
                    "slot_order": {"type": "array", "items": {"type": "string"}, "description": "Plan order, so a stacked chart's series cannot shuffle"}
                }
            }))}}),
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
        (
            "/api/config/presets",
            json!({"get": {
            "summary": "The curated radio presets a slot can start from, Meshtastic and MeshCore",
            "description": "Static data compiled into the daemon, cited to the firmware and MeshCore references. A preset carries only the physical radio parameters: `applies` names the keys an editor copies (`protocol`, `freq_hz`, `bw_khz`, `sf`, `cr`), and `preamble`, `sync_word` and `LDRO` are deliberately absent — the daemon derives them from the protocol and the SF, and freezing them has already been a real bug (a MeshCore slot on Meshtastic's sync word is deaf in both directions). `bw_khz` is integer kHz like the config file, so MeshCore's 62.5 kHz is carried as 62 and the entry's `note` says so in words.",
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "meshtastic": {"type": "array", "items": {"$ref": "#/components/schemas/Preset"}},
                    "meshcore": {"type": "array", "items": {"$ref": "#/components/schemas/Preset"}},
                    "applies": {"type": "array", "items": {"type": "string"},
                                "description": "The slot keys a preset sets; everything else on an entry is display metadata."},
                    "note": {"type": "string", "description": "Why the derived keys are missing, for the UI to repeat."},
                    "caveats": {"type": "object",
                        "description": "Per airframe, what that table does not cover and why guessing is not free.",
                        "properties": {"meshtastic": {"type": "string"}, "meshcore": {"type": "string"}}}
                }
            }))}}),
        ),
        (
            "/api/config/slots",
            json!({"get": {
            "summary": "The scan plan as editable slot drafts, with what each one derives to",
            "description": "`GET /api/config` answers the file's text; this answers the same plan as one object per slot, so an editor can show it without parsing TOML. It reads the **file on disk** — the same text `POST /api/config/apply` would overwrite — so after an apply that has not been restarted into you get the plan the next run will arm, and `matches_running: false` says the current run is behind it. A file that no longer parses falls back to the plan this run armed with and explains itself in `note`. A draft carries only the keys that were actually set: an absent `sync_word` is what keeps a slot tracking its protocol (a MeshCore slot on Meshtastic's sync word hears nothing at all), and an absent `dwell_ms` is what keeps a dwell following the slot's own airtime. Posting a plan back therefore changes nothing about the slots it did not touch. Per-slot `effective` is the derived answer; inside it, `preamble`/`sync_word`/`ldro` are what the file said (null when it said nothing) and `derived_*` is what the radio is told. The plan-wide `effective` is the same view `GET /api/config/effective` gives.",
            "parameters": [
                {"name": "base", "in": "query", "schema": {"type": "boolean", "default": false},
                 "description": "Describe the TOML in `toml` instead of the file on disk."},
                {"name": "toml", "in": "query", "schema": {"type": "string"},
                 "description": "Text to describe; required with `base=true`, and it must validate."}
            ],
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "source": {"type": ["string", "null"], "description": "The file this run loaded, null when it did not come from one."},
                    "rewritable": {"type": "boolean", "description": "Whether POST has a region to rewrite."},
                    "matches_running": {"type": ["boolean", "null"], "description": "Whether the file still says what this run armed with. `false` is a pending restart, not an error; `null` when there is no file."},
                    "is_fabric": {"type": "boolean", "description": "True when `[[radios]]` is configured: the plan is the whole file's, shared by every radio's API."},
                    "radios": {"type": "array", "items": {"type": "object"}},
                    "frame_bytes": {"type": "integer", "description": "The frame size airtime and coverage are modelled at."},
                    "cycle_ms": {"type": "integer", "description": "One round of the plan: dwells plus switch overhead."},
                    "note": {"type": ["string", "null"]},
                    "slots": {"type": "array", "items": {"$ref": "#/components/schemas/SlotView"}},
                    "effective": {"$ref": "#/components/schemas/Effective"}}})),
                "400": {"description": "`base=true` with no `toml`, or text that does not validate",
                        "content": {"application/json": {"schema": error}}}
            }},
            "post": {
            "summary": "Rewrite the slot region from a full plan and answer the diff — writes nothing",
            "description": "`slots` replaces the whole plan, in scan order: the first slot becomes `[slot]` (the primary) and the rest `[[slots]]`. The text it rewrites is the **file on disk** unless `base_toml` is posted, and the diff is against that file too, because that is what `apply` will overwrite — `matches_running: false` says the run itself is behind the file. Only the `[slot]`/`[[slots]]` region is touched — every other table keeps its bytes, comments included — and inside it a key whose value did not move keeps the text the file used for it, so `freq_hz = 906_875_000` and `sync_word = 0x1424` survive the round trip and the diff contains only what was actually changed. The blocks themselves are rebuilt from the canonical key set, so a comment sitting between two slot blocks leaves with them; the diff shows it going. A region interleaved with other tables is refused rather than flattened. The result goes through the same checks as `POST /api/config/validate`, and a refusal still answers with the candidate file and the diff, because that is the text the operator has to fix. Writing is `POST /api/config/apply`'s job: this endpoint has no write path at all, and `changed: false` means the file already says exactly this.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "slots": {"type": "array", "minItems": 1, "items": {"$ref": "#/components/schemas/SlotDraft"}},
                    "base_toml": {"type": "string", "description": "The text to rewrite; defaults to the file on disk, which may be ahead of this run."}
                },
                "required": ["slots"]
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "description": "The plan is valid; nothing was written.", "properties": {
                    "changed": {"type": "boolean", "description": "False when the file already says exactly this plan."},
                    "restart_required": {"type": "boolean", "description": "A new plan is a new run: the scan loop keeps the config it armed with."},
                    "matches_running": {"type": ["boolean", "null"], "description": "Whether the file this candidate is based on still says what the live run is doing."},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "new_toml": {"type": "string", "description": "The candidate file: hand it to POST /api/config/apply."},
                    "diff": {"type": "string", "description": "Unified diff, `running` against `proposed` — the file on disk against the candidate, even when `base_toml` was posted."},
                    "note": {"type": ["string", "null"]},
                    "slots": {"type": "array", "items": {"$ref": "#/components/schemas/SlotView"}},
                    "effective": {"$ref": "#/components/schemas/Effective"}}})),
                "400": {"description": "A draft that cannot be a slot, a file whose slot region cannot be replaced safely, or a plan `Config::validate` refuses. Once the file was reached the refusal is the flat error envelope with the preview beside the reason: the text to fix travels with the complaint.",
                        "content": {"application/json": {"schema": {
                            "type": "object",
                            "properties": {
                                "ok": {"type": "boolean", "examples": [false]},
                                "error": {"type": "string", "description": "Why the plan was refused; `Config::validate`'s own words when the rewrite got that far."},
                                "changed": {"type": "boolean", "description": "Whether the candidate differs from the file on disk — true even for a refused plan."},
                                "matches_running": {"type": ["boolean", "null"], "description": "Whether that file still says what the live run is doing."},
                                "new_toml": {"type": "string", "description": "The candidate that was refused, so the fix is an edit and not a guess."},
                                "diff": {"type": "string"},
                                "slots": {"type": "array", "items": {"$ref": "#/components/schemas/SlotView"}}
                            },
                            "required": ["ok", "error"]
                        }}}},
                "409": {"description": "This run has no config file to rewrite and no `base_toml` was posted",
                        "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/channels",
            json!({"post": {
            "summary": "Edit the channel table — key, rename, remove",
            "description": "One route, three `action`s. `set` (the default) writes a key — pasted `secret_b64` or `generate: true` — and **creates the entry when `name` is absent**, which is the only add. `rename` moves the name and leaves the key alone. `remove` deletes the entry. Every action writes the file itself and answers `restart_required`. **No endpoint ever serves a key**: the answer carries the channel hash (public — it is in every frame header), whether the key decodes, and its byte length; never the value. A generated key is never handed back at all, which is why this route writes the file instead of returning text for `POST /api/config/apply`.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["set", "rename", "remove"], "default": "set", "description": "Absent means `set`, so a set-only body written before this field existed still works."},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "name": {"type": "string", "description": "The channel the action names. For `set` on an existing Meshtastic `[channel]` it must match that name: name ⊕ key is the on-air channel hash, so a silent change moves the air — use `rename`."},
                    "new_name": {"type": "string", "description": "`rename` only: the replacement name, trimmed, non-empty, ≤ 64 characters, no control characters. Must not already name another entry of the same protocol."},
                    "secret_b64": {"type": "string", "description": "`set` only: standard base64 decoding to 16 or 32 bytes. Sent once, never read back."},
                    "generate": {"type": "boolean", "description": "`set` only: ask the daemon for a fresh key from the OS CSPRNG."},
                    "bytes": {"type": "integer", "enum": [16, 32], "default": 32, "description": "`set`+`generate` only: length of the minted key; 16-byte Meshtastic PSKs speak AES-128."}
                },
                "required": ["protocol", "name"]
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["set", "rename", "remove"], "description": "Echoed, so a client that sent no action can see what ran."},
                    "written": {"type": "string"},
                    "backup": {"type": "string"},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "changed": {"type": "boolean", "description": "False only for a `set` whose candidate equals the file byte-for-byte."},
                    "channel": {"anyOf": [{"$ref": "#/components/schemas/ChannelRow"}, {"type": "null"}], "description": "The row as written; null for `remove`."},
                    "removed": {"anyOf": [{"type": "object", "properties": {
                        "protocol": {"type": "string"},
                        "name": {"type": "string"},
                        "index": {"type": "integer", "description": "Position it held before deletion"}
                    }}, {"type": "null"}], "description": "`remove` only: what left the file."},
                    "tx_default_changed": {"type": "boolean", "description": "True when the removed row was the one a send signs with (`[channel]`, or `mc_channels[0]`) and the next row took over, or no row is left."},
                    "bytes": {"type": ["integer", "null"], "description": "Length of the key just written — never the key. Null for rename/remove."},
                    "generated": {"type": "boolean", "description": "True only for `set`+`generate`."},
                    "new_toml": {"type": "string", "description": "The file as written, so the diff can be read without this run's disk."},
                    "diff": {"type": "string", "description": "Unified diff of the file, key line included: an operator who must not see the value still sees that one line moved."},
                    "matches_running": {"type": "boolean", "description": "False: this writes the file, it does not arm the change."},
                    "warnings": {"type": "array", "items": {"type": "string"}, "description": "Includes the mode tightening this endpoint performs on its own (a document holding a key loses group/other read bits, `0600`), the Meshtastic hash move on rename, and the consequence of removing a default egress or the last row of a protocol."},
                    "note": {"type": "string"}}})),
                "400": {"description": "`bad_key`, both or neither of `secret_b64` and `generate`, `bytes` without `generate`, an unknown `action`, a `new_name` that is empty or equal to `name`, or a config whose candidate will not validate (that 400 still carries `new_toml` and `diff`, because that is the text to fix)", "content": {"application/json": {"schema": error}}},
                "403": {"description": "`not_loopback`: a `[web] key_edits = \"loopback\"` run (the default) only accepts channel writes from a loopback peer — forward the port over SSH, or opt in to `key_edits = \"any\"`", "content": {"application/json": {"schema": error}}},
                "409": {"description": "No config file to write; `name_mismatch` (Meshtastic `set` under a different name); `ambiguous_channel` (the name appears twice); `no_such_channel` (rename/remove of a name the file does not have); `name_taken` (rename onto an existing name)", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/adverts",
            json!({"post": {
            "summary": "Switch MeshCore adverts on or off — the identity this radio advertises",
            "description": "`[mc_advertise]` puts a **signed** MeshCore advert on air on a timer: the only MeshCore transmission a peer can attribute to this node (an un-advertised relayer is invisible by name). `enable` and `disable` write `enabled` and nothing else; `set` (the default when `action` is omitted) writes whichever of `interval_s`, `name`, `slot` and `key` the body carried. The table's `key` is a **path** to the ed25519 seed, not a key — which is why this route may serve it back while no endpoint serves a PSK. Nothing is scheduled by this call: it writes the file and answers `restart_required`, because a schedule started mid-run would reset `last_ts`, and MeshCore drops an advert that is not strictly newer than the last one it heard from us.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["enable", "disable", "set"], "default": "set", "description": "Absent means `set`. `enable`/`disable` refuse any other field in the body rather than ignoring it. There is no `remove`: an absent block already means off, and deleting it would lose the name and interval with the schedule state still beside it."},
                    "enabled": {"type": "boolean", "description": "`set` only: the same thing `enable`/`disable` write."},
                    "interval_s": {"type": "integer", "minimum": 60, "description": "Seconds between adverts. At least 60 (an advert more often than that is channel filler) and at most 2592000. Default 7200."},
                    "name": {"type": "string", "description": "The advertised node name. MeshCore's `isValidName` forbids `[ ] \\ : , ? *` and truncates at 31 bytes, so a name either of those would change is refused here rather than written and silently rewritten on air."},
                    "slot": {"type": "string", "description": "Which slot the advert leaves from. Must be a MeshCore slot; a `[[radios]]` fabric must name one, because one identity must not be advertised N times."},
                    "key": {"type": "string", "description": "Path to the ed25519 seed file (created 0600 if missing). Served back — it is a path. Changing it changes the **node id**, which is the public key's first byte, so peers will see a second node."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "table": {"type": "string", "examples": ["mc_advertise"]},
                    "action": {"type": "string", "enum": ["enable", "disable", "set"], "description": "Echoed, so a client that sent no action can see what ran."},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The config path, or null when nothing moved."},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The `.bak` `write_toml` kept; null with no write."},
                    "changed": {"type": "boolean", "description": "False when the file already said this: no `.bak`, no write, no line of diff."},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "matches_running": {"type": ["boolean", "null"], "description": "Whether the file still says what the live run armed with. False is a pending restart."},
                    "new_toml": {"type": "string", "description": "The candidate, with every secret the document holds redacted: an appended block lands next to `[channel] psk_b64`, and diff context would otherwise carry the PSK."},
                    "diff": {"type": "string", "description": "Unified diff against the file on disk, redacted the same way."},
                    "warnings": {"type": "array", "items": {"type": "string"}, "description": "What the change does to the air: a new key file is a new identity, a slot outside the plan will not run the schedule, plus the write's own notes (a tightened file mode)."},
                    "note": {"type": "string", "description": "What has to happen next, in one line: a write needs a restart, a no-op does not, and `disable` of a file with no block says it was already off."},
                    "planned": {"anyOf": [{"$ref": "#/components/schemas/McAdvertise"}, {"type": "null"}], "description": "The table as the file will arm it after a restart — `GET /api/config`'s own view. The node id and public key are not here: they are `/api/status`'s `identity` block, because only the engine reads the key file."}
                }})),
                "400": {"description": "An unknown `action`, a field that belongs to `/api/config/nodeinfo`, a field beside `enable`/`disable`, an `interval_s` outside its range, a name MeshCore would strip or truncate, or a candidate `Config::validate` refuses — a MeshCore advert with no MeshCore slot in the plan. A refusal carries `new_toml` and `diff`, because that is the text to fix, and leaves the file untouched", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write (a derived `[[radios]]` config), or the file on disk no longer parses, or `[mc_advertise]` is written in a shape this endpoint will not rewrite (an inline table, an array of tables)", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/nodeinfo",
            json!({"post": {
            "summary": "Switch the signed Meshtastic nodeinfo broadcast on or off",
            "description": "`[nodeinfo]` puts a signed `NODEINFO_APP` broadcast on air on a timer, which is what makes this node appear in a Meshtastic app as a named node instead of an anonymous `!hex`. The signature is XEdDSA over the Curve25519 key in `key`, and **that key decides the node id**: firmware's `NodeDB::setIDs` takes `!crc32(public_key)`, so enabling this transmits as that id and the daemon says so at startup. Same shape and same rules as `/api/config/adverts`: `enable`/`disable` write `enabled` alone, `set` writes what the body named, the file is written and `restart_required` is answered, and nothing is scheduled mid-run. The frame goes out on the slot named by `slot` (default: the plan's Meshtastic egress) with the key `POST /api/config/channels` manages — there is no per-send channel here.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["enable", "disable", "set"], "default": "set", "description": "Absent means `set`; `enable`/`disable` refuse any other field beside them."},
                    "enabled": {"type": "boolean", "description": "`set` only."},
                    "interval_s": {"type": "integer", "minimum": 3600, "description": "Seconds between broadcasts. At least 3600 — nodeinfo is routing data, not chat, and Meshtastic's own nodeinfo rate is hours — and at most 2592000. Default 14400."},
                    "long_name": {"type": "string", "description": "The name shown in apps: at most 24 UTF-8 bytes (firmware's cap), refused rather than truncated. Defaults to `[device] name`."},
                    "short_name": {"type": "string", "description": "The short name: at most 4 bytes. Defaults to the leading bytes of the long name."},
                    "slot": {"type": "string", "description": "Which slot it leaves from. Must be a Meshtastic slot: a MeshCore slot's sync word cannot receive a Meshtastic frame in either direction. A `[[radios]]` fabric must name one."},
                    "key": {"type": "string", "description": "Path to the Curve25519 private key (created 0600 if missing). Served back: a path, not a secret. Changing it changes the node id."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "table": {"type": "string", "examples": ["nodeinfo"]},
                    "action": {"type": "string", "enum": ["enable", "disable", "set"]},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "changed": {"type": "boolean"},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "matches_running": {"type": ["boolean", "null"]},
                    "new_toml": {"type": "string", "description": "The candidate, secrets redacted (a `[channel] psk_b64` next to the appended block is diff context)."},
                    "diff": {"type": "string"},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "note": {"type": "string"},
                    "planned": {"anyOf": [{"$ref": "#/components/schemas/NodeInfo"}, {"type": "null"}], "description": "`GET /api/config`'s view of the table the file now holds: names, the resolved slot, the key path. Node id and public key are `/api/status`'s `identity` block."}
                }})),
                "400": {"description": "An unknown `action`, a field that belongs to `/api/config/adverts`, an `interval_s` outside its range, a name over firmware's cap, or a candidate `Config::validate` refuses — a nodeinfo aimed at a MeshCore slot, or a plan with no Meshtastic slot to send on", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write, or the file on disk no longer parses, or `[nodeinfo]` is written in a shape this endpoint will not rewrite", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/mqtt",
            json!({"post": {
            "summary": "Edit the MQTT bus: broker, topic root, payload shape, encryption, credentials",
            "description": "`[mqtt]` is the one output that leaves this machine, and a broker that refuses a CONNACK leaves the dashboard exactly as quiet as a run that publishes nothing — so every rule `Config::validate` enforces at startup is mirrored here as a 400 that names the key. The table's scalars are all optional: **a field the body omits keeps the file's value**, which is what lets a page change the topic root without reading the password back. `password` is **write-only** like every secret in this API: omitted keeps it, `\"\"` removes it, and no endpoint serves it — `new_toml` and `diff` go through the same scrubber that keeps a PSK out of a channel edit's answer. `password_env` still wins over it, and a write that lands behind a set variable says so. `format` chooses what goes on the air: `firmware` is Meshtastic's own contract — a binary protobuf `ServiceEnvelope` on `<root>/2/e/<channel>/<gateway>`, `mp_encrypted` (as-heard ciphertext) while `encryption` is true and `mp_decoded` when it is false, skipped entirely for a frame this radio cannot read; `json` is this project's own rows. A bare `host` or `host:port` is written as `mqtt://host:1883`; a TLS scheme is **refused, not downgraded**, because this build has no TLS. Gated by `[web] key_edits` (the body may carry a broker credential): loopback by default, and a network peer needs `key_edits = \"any\"` plus a token. Writes the file and answers `restart_required`; the live publisher thread is untouched, which is what `bus_now` reports.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "enabled": {"type": "boolean", "description": "Publish at all. Still needs a `url`, and a request that would leave the file enabled with no url is refused."},
                    "url": {"type": "string", "description": "`mqtt://host:1883`, `tcp://host:1883`, or a bare `host[:port]`, which is normalised to the first form. `\"\"` removes it. A `mqtts://`/`ssl://`/`tls://` scheme, credentials in the URL, or a path are refused."},
                    "topic_root": {"type": "string", "description": "First level(s) of every topic. `msh/rustrepeater/NY` is this project's staging root; anything outside `msh/` is legal and warned about, because a Meshtastic app subscribes under `msh/`. Wildcards, a leading `$` and whitespace are refused."},
                    "client_id": {"type": "string", "description": "Defaults to `rustrepeater-<radio>`; a fabric appends `-<radio>` per member, because two connections under one identifier evict each other (MQTT-3.1.4-2)."},
                    "username": {"type": "string", "description": "Broker user. `\"\"` removes it. Unlike the password this is answered back."},
                    "password": {"type": "string", "writeOnly": true, "description": "Broker credential. Omitted keeps the file's value, `\"\"` removes it, non-empty writes it. Never in any answer; `password_env` wins over it."},
                    "password_env": {"type": "string", "description": "Name of an environment variable holding the credential — a name, not a secret, and `/api/status` prints it. Naming an unset variable is refused here because it disables the publisher rather than falling back to an anonymous connect."},
                    "qos": {"type": "integer", "enum": [0, 1], "description": "0 is fire and forget; 1 waits for the PubAck. 2 is refused rather than published at 1 while claiming 2."},
                    "keepalive_s": {"type": "integer", "minimum": 0, "maximum": 65535},
                    "status_interval_s": {"type": "integer", "minimum": 1, "description": "The retained `status` row's refresh; must be > 0, because the Last Will already says this node is offline once it stops."},
                    "metrics_interval_s": {"type": "integer", "minimum": 0, "description": "0 turns the `metrics` topic off; `/api/metrics` on this host is unaffected."},
                    "plaintext": {"type": "boolean", "description": "Include the decoded payload as text in this project's own JSON rows. Only consulted in `json` format, and warned about: any host that can reach the broker can subscribe to it."},
                    "format": {"type": "string", "enum": ["firmware", "json"], "description": "`meshtastic` is accepted as a synonym for `firmware`, and the file is written with the canonical spelling. MeshCore hearings have no place in firmware's topic shape: they are counted as a skip and reported in the `metrics` row, in either format."},
                    "encryption": {"type": "boolean", "description": "Firmware's `Send encrypted packets to MQTT`. True uplinks the as-heard ciphertext; false uplinks only frames this radio already decrypted. Both skip a frame it cannot read, because firmware's `Router` publishes only on a decode success."},
                    "gateway_id": {"type": "string", "description": "The node that received these frames — the last topic level and every envelope's `gateway_id`. `!f00d1a2b`, `f00d1a2b` or `0xf00d1a2b`; `\"\"` or `\"auto\"` removes the override and falls back to `[device] node_id`, then to the node number an existing `[nodeinfo]` key implies. With none of the three, the firmware format publishes nothing on `2/e/` and says so."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "changed": {"type": "boolean"},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "matches_running": {"type": ["boolean", "null"]},
                    "format": {"type": "string", "enum": ["firmware", "json"]},
                    "mqtt_file": {"type": "object", "description": "The table as the file now holds it, for the editor to read back. `password` is `{set, len}` and `url` is the parsed `host:port` — never a credential."},
                    "effective": {"type": "object", "description": "What the bus will do once this file is armed, derived through the publisher's own helpers: broker, client id, topic root, format, encryption, the resolved `gateway`, and `example_topic`."},
                    "bus_now": {"$ref": "#/components/schemas/BusState"},
                    "new_toml": {"type": "string", "description": "The candidate, with every secret in it (this write's password and any neighbouring PSK) removed."},
                    "diff": {"type": "string"},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "note": {"type": "string", "description": "What has not happened yet, read from the publisher's own row: whether this run is publishing now, and whether the new shape still needs a gateway id."}
                }})),
                "400": {"description": "A body that is not this shape, a request that names no key, or any value rule: an unparseable broker URL or a TLS scheme, credentials in the URL, `qos` outside 0/1, an unknown `format`, a root that is empty or wildcarded, a `gateway_id` that is not a node number, `status_interval_s = 0`, a `password_env` naming an unset variable, enabling with no url, or a candidate `Config::validate` refuses. The answer carries `new_toml` and `diff` anyway — that is the text to fix — and the file is untouched.", "content": {"application/json": {"schema": error}}},
                "403": {"description": "A network peer asked for this write under `[web] key_edits = \"loopback\"`. `ssh -L 8080:127.0.0.1:8080 host`, or set `key_edits = \"any\"` and a token.", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write, or the file on disk no longer parses — answered before any value rule, so a stale tab does not read as the reason the file is broken", "content": {"application/json": {"schema": error}}}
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

    // The schemas are their own expansion: one `json!` holding the paths *and*
    // every schema runs out of macro recursion budget, and the two are separate
    // questions anyway — the paths are what this function assembles, the schemas
    // are the vocabulary the paths speak.
    // Built in two expansions on purpose: a single `json!` holding every schema
    // runs out of macro recursion budget (it did, once the snoop and metric rows
    // were added), and the halves are a real split anyway — what the air
    // delivered, versus what the operator configured.
    let air = json!({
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
            "SnoopEntry": {
                "type": "object",
                "description": "One frame the receiver heard. Optional keys are absent rather than null when the frame did not carry them, so a table can render what is there without guessing. `rssi`/`snr` are absent when `GetPacketStatus` failed — a failed read is not a 0 dBm sample.",
                "properties": {
                    "seq": {"type": "integer", "description": "Snoop cursor, 1-based; independent of `LogEvent::seq`"},
                    "ts": {"type": "integer", "description": "Unix seconds"},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "slot": {"type": "string", "description": "Which slot heard it — the source, along with `channel`"},
                    "kind": {"type": "string", "enum": ["text", "advert", "frame"], "description": "What it carried: a group text or portnum payload, a MeshCore advert, or a frame that carried neither"},
                    "decoded": {"type": "boolean", "description": "An armed channel opened it (MeshCore group text only when its MAC verified)"},
                    "dup": {"type": "boolean", "description": "A repeat hearing of something already seen"},
                    "tried_default": {"type": "boolean", "description": "The frame is still sealed, and firmware's **published** default key was tried against it too and did not open it either — the one conclusion about an unreadable frame an operator can act on. Only meaningful beside `decoded: false`. It is never true for a key the config supplied: a private PSK is not tried against hashes it does not produce."},
                    "len": {"type": "integer", "description": "Air-frame length"},
                    "channel": {"type": "string", "description": "Channel name when it is one of ours"},
                    "channel_hash": {"type": "integer", "description": "Channel hash: public on air, and the only channel identity ever served for a foreign frame"},
                    "from": {"type": "string", "description": "Meshtastic node id, or a MeshCore advert's public-key prefix"},
                    "to": {"type": "string"},
                    "id": {"type": "string", "description": "Meshtastic packet id"},
                    "portnum": {"type": "integer"},
                    "text": {"type": "string", "description": "Plaintext, and only when `decoded`"},
                    "name": {"type": "string", "description": "Advert name: a claim, not a verified identity"},
                    "path": {"type": "string", "description": "MeshCore flood path as hex"},
                    "hops": {"type": "integer"},
                    "route": {"type": "string", "description": "MeshCore route flags"},
                    "rssi": {"type": "integer", "description": "dBm"},
                    "snr": {"type": "number", "description": "dB"}
                },
                "required": ["seq", "ts", "protocol", "slot", "kind", "decoded", "dup", "tried_default", "len"]
            },
            "MetricBucket": {
                "type": "object",
                "description": "One minute. Everything except `decoded` and `neighbours` is a delta of a since-start counter; quiet minutes are zeros, which are meaningful.",
                "properties": {
                    "minute": {"type": "integer", "description": "Unix minutes (`unix seconds / 60`)"},
                    "frames": {"type": "integer", "description": "Frames heard, repeats and CRC failures included"},
                    "mt": {"type": "integer"},
                    "mc": {"type": "integer"},
                    "decoded": {"type": "integer", "description": "Frames any armed channel opened"},
                    "tx": {"type": "integer", "description": "Frames this radio put on air"},
                    "relayed": {"type": "integer"},
                    "dup": {"type": "integer"},
                    "drop": {"type": "integer", "description": "Dropped for duty budget or by the bridge"},
                    "errors": {"type": "integer", "description": "Transmit errors"},
                    "crc": {"type": "integer", "description": "Counted by the PHY, never decoded"},
                    "duty_ms": {"type": "integer", "description": "Transmit duty charged"},
                    "neighbours": {"type": "integer", "description": "Gauge: nodes known at the end of the minute"},
                    "slots": {"type": "array", "items": {"type": "object", "properties": {
                        "name": {"type": "string"}, "rx": {"type": "integer"}, "tx": {"type": "integer"}}},
                        "description": "Per-slot RX/TX in plan order"}
                },
                "required": ["minute"]
            },
            "Identity": {
                "type": "object",
                "description": "Which identities this run broadcasts, and what it has sent. `armed` is the running answer — false in a monitor run and on a fabric member whose slots belong to another board — so it is not the same statement as the `[nodeinfo]`/`[mc_advertise]` table in `/api/config`, which is what the **file** holds for after a restart. The node id and public key are read from the key file by the engine, which is why they appear here and nowhere on the config routes.",
                "properties": {
                    "meshtastic": {"$ref": "#/components/schemas/IdentitySide"},
                    "meshcore": {"$ref": "#/components/schemas/IdentitySide"}
                }
            },
            "IdentitySide": {
                "type": "object",
                "properties": {
                    "armed": {"type": "boolean"},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "long_name": {"type": ["string", "null"]},
                    "short_name": {"type": ["string", "null"], "description": "Meshtastic only"},
                    "slot": {"type": ["string", "null"], "description": "Null on a fabric member whose slots belong to another radio"},
                    "interval_s": {"type": ["integer", "null"]},
                    "key_path": {"type": ["string", "null"], "description": "A filesystem path, never key material"},
                    "sent": {"type": "integer", "description": "Broadcasts this run has put on air"},
                    "last_ts": {"type": ["integer", "null"], "description": "MeshCore advert timestamp of the last one: peers drop a re-advert that is not strictly newer"},
                    "next_epoch": {"type": ["integer", "null"], "description": "Absolute Unix seconds — subtract `now` for a countdown"},
                    "node_id": {"type": ["string", "null"], "description": "hex, from the public key"},
                    "public_key": {"type": ["string", "null"], "description": "hex: public, and the node id is its leading bytes"},
                    "error": {"type": ["string", "null"], "description": "A key file that would not load: the schedule stays armed and silent"}
                }
            },
            "BusState": {
                "type": "object",
                "description": "What this run's MQTT publisher has said about **its own connection**, pushed by the publisher thread at each change it actually observes. `[mqtt]` in `/api/config` is the file; this is the socket. `publishes` is a count of PUBLISHes the broker's socket accepted, not of decisions to publish, and not of what the broker forwarded to anyone else. No password and no `password_env` value can appear here: `broker` is the host and port the config already carries, `client_id` is what every CONNECT on this bus already says, and `last_error` is built from connect and CONNACK refusals that name the return code rather than the credentials.",
                "properties": {
                    "configured": {"type": "boolean", "description": "This run asked for a bus (`[mqtt] enabled` with a URL)"},
                    "connected": {"type": "boolean", "description": "A CONNACK was accepted and the socket has not been reported closed"},
                    "broker": {"type": ["string", "null"], "description": "`host:port` this publisher is writing to"},
                    "client_id": {"type": ["string", "null"]},
                    "topic_root": {"type": ["string", "null"], "description": "Includes the per-radio level a fabric inserts"},
                    "qos": {"type": "integer", "enum": [0, 1]},
                    "plaintext": {"type": "boolean", "description": "Whether decoded message text goes on the bus — the one field here that changes what leaves the building"},
                    "format": {"type": ["string", "null"], "description": "Which payload shape this run armed with: `firmware` is Meshtastic's own contract — a binary protobuf `ServiceEnvelope` on `<root>/2/e/<channel>/<gateway>` — and `json` is this project's own rows. **Absent when no `[mqtt]` table asked for a bus at all**, so a run that publishes nothing cannot look like one that merely chose a format."},
                    "encryption": {"type": ["string", "boolean", "null"], "description": "Firmware's `Send encrypted packets to MQTT`: true uplinks heard ciphertext as `mp_encrypted`, false uplinks only frames this radio already decrypted as `mp_decoded`. A frame neither key opens publishes nothing either way and is counted as a skip. Same absent rule as `format`."},
                    "gateway": {"type": ["string", "null"], "description": "The node id every `ServiceEnvelope` carries and every `2/e/` topic ends with, resolved from `[mqtt] gateway_id`, then `[device] node_id`, then the number an existing `[nodeinfo]` key implies. `null` under the firmware shape means no gateway exists, so no heard frame goes up — said, not hidden. Absent for a run that armed nothing."},
                    "since_epoch": {"type": ["integer", "null"], "description": "Absolute Unix seconds of the current connection; subtract `now` for an uptime"},
                    "publishes": {"type": "integer"},
                    "note": {"type": ["string", "null"], "description": "Why nothing is publishing, in the run's own words, when nothing is"},
                    "last_error": {"type": ["string", "null"], "description": "The last connect or CONNACK failure, kept **through** a reconnect so a broker that flapped overnight is still visible in the morning"},
                    "skipped": {"type": ["object", "null"], "description": "Frames this run's `format` could not uplink, by reason: `meshcore`, `no_gateway_id`, `no_channel_name`, `no_ciphertext`, `not_decrypted`, `ring_wrap`. Only the publisher decides that a frame has no place in the shape it armed with, so only it counts them — and a `2/e/` tree that stays empty is otherwise indistinguishable from a quiet band. Sparse on purpose: a reason that has not happened is absent, not a zero that would read as a claim about what was scanned. Absent for a run that never started a publisher thread.", "additionalProperties": {"type": "integer"}}
                }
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
                    "last_seen": {"type": "integer", "description": "Rows are answered newest-last_seen first"},
                    "hops": {"type": ["integer", "null"], "description": "Relays that carried the LAST frame from this node; 0 = heard direct, null = no frame from it carried a readable hop count"},
                    "direct_seen": {"type": "integer", "description": "Unix time of the last zero-relay hear; 0 = never heard direct"},
                    "rssi": {"type": ["integer", "null"], "description": "The last frame's level — for a relayed row that is the repeater's signal"},
                    "snr4": {"type": ["integer", "null"], "description": "Quarter-dB"},
                    "lat": {"type": ["number", "null"]},
                    "lon": {"type": ["number", "null"]}
                }
            },
    });
    let plan = json!({
            "SlotDraft": {
                "type": "object",
                "description": "One slot exactly as the file states it. Absent optional keys are derived by the daemon at startup, and that is the point: an editor that filled them in would freeze today's answer into the file. Unknown keys are refused rather than ignored, so a typo cannot silently drop a setting.",
                "properties": {
                    "name": {"type": "string"},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "freq_hz": {"type": "integer", "description": "Hz, not MHz."},
                    "bw_khz": {"type": "integer", "description": "kHz; 62 means 62.5 like the config file does."},
                    "sf": {"type": "integer", "minimum": 5, "maximum": 12},
                    "cr": {"type": "integer", "minimum": 5, "maximum": 8},
                    "preamble": {"type": ["integer", "null"], "description": "Omit it and Meshtastic uses 16; MeshCore uses 32 at SF<=8 and 16 above."},
                    "sync_word": {"type": ["integer", "null"], "description": "The 0x0740 register value: 0x24B4 Meshtastic, 0x1424 MeshCore. Omit it and it follows `protocol`."},
                    "ldro": {"type": ["string", "null"], "enum": ["auto", "on", "off"], "description": "Lower-case on the wire; an accepted value spelled another way (`\"Auto\"`) is answered as a one-line change to the spelling the driver implements."},
                    "dwell_ms": {"type": ["integer", "null"], "description": "Omit it and it is derived: airtime of a 128-byte frame plus headroom."},
                    "radio": {"type": ["string", "null"], "description": "Which radio scans it; omit it for the primary."},
                    "duty_pct": {"type": ["integer", "null"], "description": "Omit it for `[duty] budget_pct`."}
                },
                "required": ["name", "protocol", "freq_hz", "bw_khz", "sf", "cr"]
            },
            "SlotView": {
                "type": "object",
                "description": "A draft plus the truth about it: what the daemon will arm, and what that means for RX coverage of the scan cycle.",
                "properties": {
                    "index": {"type": "integer"},
                    "primary": {"type": "boolean", "description": "The first slot: the one written as `[slot]`."},
                    "name": {"type": "string", "description": "The draft's own fields are mirrored at this level too, so a table can render without unwrapping `draft`."},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "freq_hz": {"type": "integer"},
                    "sf": {"type": "integer"},
                    "bw_khz": {"type": "integer"},
                    "cr": {"type": "integer"},
                    "radio": {"type": ["string", "null"], "description": "Resolved against `[radio] name`, null when there is no file to resolve it from."},
                    "duty_pct": {"type": ["integer", "null"], "description": "Resolved against `[duty] budget_pct`."},
                    "draft": {"$ref": "#/components/schemas/SlotDraft"},
                    "effective": {
                        "type": "object",
                        "properties": {
                            "preamble": {"type": ["string", "null"], "description": "A string, and null when unset, so a derived 16 cannot be read as a set 16."},
                            "derived_preamble": {"type": "integer"},
                            "sync_word": {"type": ["string", "null"], "description": "As written, hex."},
                            "derived_sync_word": {"type": "string", "examples": ["0x24B4", "0x1424"]},
                            "ldro": {"type": ["string", "null"]},
                            "derived_ldro": {"type": "string", "enum": ["on", "off", "auto"]},
                            "dwell_ms": {"type": "integer", "description": "Always the derived one: the dwell a slot can never not have."},
                            "airtime_128b_ms": {"type": "integer"},
                            "airtime_preamble_ms": {"type": "integer", "description": "Preamble only: the shortest frame that can be detected."},
                            "rx_window_ms": {"type": "integer", "description": "dwell - airtime: where a frame may start and still be heard."},
                            "coverage_pct": {"type": "number", "description": "rx_window / cycle: the share of the scan cycle this slot can hear."},
                            "blind": {"type": "boolean", "description": "True when the dwell cannot hold a modelled frame at all."}
                        }
                    }
                }
            },
            "McAdvertise": {
                "type": "object",
                "description": "The `[mc_advertise]` schedule **as the file holds it** — what a write arms after a restart. The node id and public key are not here: only the engine reads the key file, and it reports them in `/api/status`'s `identity` block.",
                "properties": {
                    "enabled": {"type": "boolean"},
                    "name": {"type": "string", "description": "The advertised node name."},
                    "type": {"type": "integer", "description": "MeshCore advert type: 2 is a repeater."},
                    "interval_s": {"type": "integer", "description": "Seconds between signed adverts."},
                    "slot": {"type": ["string", "null"], "description": "The slot the file names; null means the plan's MeshCore egress."},
                    "key": {"type": "string", "description": "Path to the ed25519 seed file. It is a path, not a key, so this endpoint may serve it."}
                }
            },
            "NodeInfo": {
                "type": "object",
                "description": "The `[nodeinfo]` schedule **as the file holds it**, with what the daemon derives beside it so a page never shows a value the air will not see.",
                "properties": {
                    "enabled": {"type": "boolean"},
                    "long_name": {"type": "string"},
                    "short_name": {"type": "string"},
                    "name_from_device": {"type": "boolean", "description": "The names came from `[device] name`, not from this table."},
                    "interval_s": {"type": "integer"},
                    "interval_min_s": {"type": "integer", "description": "The floor the schedule refuses to go below, so a form can say why a smaller value is refused."},
                    "slot": {"type": ["string", "null"], "description": "The slot the file names; null means the plan's Meshtastic egress."},
                    "slot_resolved": {"type": ["string", "null"], "description": "The slot the frame will actually leave from."},
                    "key": {"type": "string", "description": "Path to the Curve25519 private key. A path, not a key."},
                    "role": {"type": "string", "description": "The role the published `User` claims, which is `[relay] role`."},
                    "role_number": {"type": "integer", "description": "That role as firmware's number: CLIENT 0, ROUTER 2, ROUTER_LATE 11."},
                    "channel": {
                        "type": ["object", "null"],
                        "description": "Which channel the frame carries: the single `[channel]` row, and the hash its key answers when it decodes.",
                        "properties": {
                            "name": {"type": "string"},
                            "hash": {"type": ["string", "null"], "description": "Hex channel hash, null when the key does not decode."}
                        }
                    }
                }
            },
            "Preset": {
                "type": "object",
                "description": "A curated radio preset: the physical parameters only. `preamble`, `sync_word` and `ldro` are not fields here on purpose — the daemon derives them from the protocol and the SF, and a preset that froze them would re-create fact 30's deaf-MeshCore bug. `bw_khz` is integer kHz like the config file: 62 means 62.5, and the `note` states it in words.",
                "properties": {
                    "id": {"type": "string", "description": "Stable kebab-case id, e.g. `longfast-us`."},
                    "label": {"type": "string", "description": "Human label for a menu."},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "freq_hz": {"type": "integer", "description": "Hz, not MHz."},
                    "bw_khz": {"type": "integer", "description": "kHz; 62 means 62.5 like the config file does."},
                    "sf": {"type": "integer", "minimum": 5, "maximum": 12},
                    "cr": {"type": "integer", "minimum": 5, "maximum": 8},
                    "region": {"type": "string", "description": "The region the preset belongs to (firmware region code, or MeshCore region name)."},
                    "verified": {"type": "boolean", "description": "Whether this bench has received this air itself. `false` means the numbers come from a cited source this bench has not verified on air."},
                    "note": {"type": "string", "description": "One sentence an operator needs — including the real bandwidth where the field is rounded."}
                },
                "required": ["id", "label", "protocol", "freq_hz", "bw_khz", "sf", "cr", "region", "note", "verified"]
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
                    "channels": {"type": "array", "items": {"$ref": "#/components/schemas/ChannelRow"}, "description": "What the run armed. A channel write answers `restart_required` and changes the file, so this list is the table being replaced."},
                    "channels_file": {"type": ["array", "null"], "items": {"$ref": "#/components/schemas/ChannelRow"}, "description": "The same three public facts read from the file on disk — the editor's view, because a key edit is a file write. Null when this run has no config file (or it no longer parses)."},
                    "default_channel": {
                        "$ref": "#/components/schemas/DefaultChannel",
                        "description": "The published default channel key of each airframe, armed for RX and served **beside** `channels` rather than inside it: every row of `channels` is a row an editor can write, and these two are switched by `[relay] default_channel`, not by a channel write."
                    }
                }
            },
            "DefaultChannel": {
                "type": "object",
                "description": "The channel keys that ship in the firmware — one per airframe, each in its own half. Neither is a secret this deployment holds: Meshtastic's PSK #1 (`AQ==`) and MeshCore's built-in `Public` group secret are both printed by their own project's documentation and present in every binary. They are armed for RX because a receiver of the public air needs no permission: on Meshtastic a **channel name is an input to the channel hash and never travels on air**, so a channel that kept the published key stamps a hash no keyring can predict, and only a *published* key may be tried against a hash it does not produce (a PSK the operator typed never is). MeshCore's hash derives from the secret alone, so its row answers exactly one hash byte and is purely additive. Neither is ever the TX egress, and no endpoint ever serves either key.",
                "properties": {
                    "armed": {"type": "boolean", "description": "`false` only under `[relay] default_channel = false` (one flag, both airframes), and then this object carries nothing else but the two halves saying the same."},
                    "meshtastic": {"$ref": "#/components/schemas/BuiltinChannel"},
                    "meshcore": {"$ref": "#/components/schemas/BuiltinChannel"}
                },
                "required": ["armed"]
            },
            "BuiltinChannel": {
                "type": "object",
                "description": "One published key. The two halves differ in one sentence that matters to a reader of the snoop feed: Meshtastic's key is tried for **any** channel hash the keyring does not already answer, MeshCore's for the **one** hash its secret derives to.",
                "properties": {
                    "armed": {"type": "boolean", "description": "`false` only when the whole switch is off, and then nothing else is here."},
                    "builtin": {"type": "boolean", "description": "`false` when the file's own row *is* this key: the operator has named it, so their row is the label and this object says it is not a second row."},
                    "name": {"type": "string", "description": "`default #1` / `Public`, or the configured row's name when `builtin` is `false`."},
                    "hash": {"type": "string", "description": "The hash this key produces on the air it names nothing: `02` for Meshtastic's unnamed PSK #1, `11` for MeshCore's `sha256(secret)[0]`. A **named** Meshtastic channel that kept this key stamps a different hash (the public `LongFast` channel is `08`), which is precisely why that key is tried for hashes the keyring does not produce; MeshCore has no such case."},
                    "psk_index": {"type": "integer", "description": "Meshtastic only: the published short-PSK index, 1."},
                    "bytes": {"type": "integer", "description": "16 — AES-128. Length, never the value."},
                    "source": {"type": "string", "description": "`meshtastic-firmware` or `meshcore-firmware`: where the key comes from, so the page can say it is not one this deployment chose."},
                    "is_tx_default": {"type": "boolean", "description": "Always `false`: this daemon does not stamp air with a key nobody chose."},
                    "note": {"type": "string"}
                },
                "required": ["armed"]
            },
            "ChannelRow": {
                "type": "object",
                "description": "One armed channel as the API reveals it: the hash (public on the air), whether the key decodes, how long it is, and whether it is the send's default. Never the key, and never a `redacted` marker either — that is `GET /api/config`'s business.",
                "properties": {
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "name": {"type": "string"},
                    "index": {"type": "integer", "description": "Position in its table; `[channel]` is always 0 and MeshCore order is file order."},
                    "hash": {"type": ["string", "null"], "description": "Two hex digits — the channel hash stamped in every frame header. Null when the key does not decode."},
                    "key": {
                        "type": "object",
                        "properties": {
                            "ok": {"type": "boolean"},
                            "error": {"type": ["string", "null"], "description": "The decoder's own words when `ok` is false"},
                            "bytes": {"type": ["integer", "null"], "description": "16 or 32; null when unreadable"},
                            "psk_index": {"type": ["integer", "null"], "description": "Meshtastic only: `Some(n)` when the file holds a **one-byte short PSK**, which is firmware's published key #n (base64 `AQ==` is #1) rather than a secret this daemon holds — so the bytes are public and the index is the whole configuration."},
                            "derived": {"type": ["string", "null"], "description": "MeshCore only: `hashtag-sha256` when the row holds **no key** because a `#hashtag` channel's key is derived from its name (`sha256(\"#name\")[..16]`, a derivation MeshCore's own docs publish). Anyone who can guess the name can read it, so the row says out loud what the missing key means."},
                            "note": {"type": ["string", "null"], "description": "What was done to the key to make it usable — a short PSK expanded to firmware's default, or a truncated key padded the way `Channels::getKey` pads it. The hash is computed over the result, which is not the hash of the bytes that were typed, so the sentence has to be shown."}
                        }
                    },
                    "is_tx_default": {"type": "boolean", "description": "The entry a send signs with: Meshtastic's single `[channel]`, or `mc_channels[0]` — a fact about file order, not a setting."}
                }
            }
    });
    let mut schemas = air
        .as_object()
        .expect("the air schemas are an object")
        .clone();
    schemas.extend(
        plan.as_object()
            .expect("the plan schemas are an object")
            .clone(),
    );
    let components = json!({
        "schemas": schemas,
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
    });
    let mut doc = json!({
        "openapi": "3.1.0",
        "info": {
            "title": "rustrepeater API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "One repeater run: its slots, what it has heard, and the two things it will do on request (transmit, stop). The scan loop owns the radio, so nothing here touches the chip directly."
        },
        "paths": paths,
        "components": components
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
