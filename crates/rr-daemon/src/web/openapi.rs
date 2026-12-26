//! The OpenAPI 3.1 contract, served at `/openapi.json`.
//!
//! Hand-written rather than derived from the handlers, and *checked* against
//! them: `web::tests` asserts this document's path/method set equals
//! [`super::ROUTES`], and that every entry answers on the live router instead of
//! 404ing. That is the whole reason to keep a contract "from day one" — a doc
//! nobody verifies is a doc that quietly stops being true.
//!
//! It states the write contract every config route now carries: a write that
//! moved the file parks the cooperative reload that arms it (`restart` in the
//! body, `?restart` for `apply`, whose body is TOML; answered as `restarting`).
//! The exception is `POST /api/config/password`, which swaps the running
//! listener's own credential in the same request and so takes no `restart`.

use serde_json::{json, Value};

/// A credential the listener actually has, so the document can claim exactly
/// that and nothing more. One variant, because there is one credential: the admin
/// password. The bearer token this enum also carried is gone, and with it
/// `bearerAuth` — a document that named a scheme the daemon cannot verify is
/// worse than one that says nothing, because a client believes it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Credential {
    /// `[web] admin_password_hash` — `Authorization: Basic …` with user `admin`.
    Basic,
}

/// What the document *claims* about auth changes only with the credentials this
/// listener was given: with an admin password configured, every `/api/*`
/// operation carries that requirement, so a client learns it must authenticate
/// before it gets a 401 and starts guessing. With none the document claims
/// nothing, because the API really is open — a supported single-tenant loopback
/// configuration, not a hole the contract should hide.
pub fn doc(claims: &[Credential]) -> Value {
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
    // A refusal of the credential adds one thing to the ordinary error body: the
    // schemes this listener would accept. It has to be in the body because the
    // response deliberately carries no `WWW-Authenticate` challenge (see the
    // `Unauthorized` description below) — a challenge is what makes a browser
    // open its own credentials dialog on top of this daemon's sign-in page.
    let unauthorized = json!({
        "allOf": [error.clone(), {
            "type": "object",
            "properties": {
                "auth_methods": {
                    "type": "array",
                    "items": {"type": "string", "enum": ["Basic"]},
                    "description": "The schemes this listener can check, also sent as the `x-auth-methods` header. Empty only for a listener that arms no credential, which never refuses."
                }
            }
        }]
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
            "description": "The same payload as the companion socket's `status` command, so `rmesh ctl status` and this endpoint cannot disagree.",
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "version": {"type": "string"},
                    "commit": {"type": ["string", "null"], "description": "Short hash of the commit this binary was built from. Null when the build recorded none — unknown, never \"no commit\"."},
                    "commit_full": {"type": ["string", "null"], "description": "The full recorded commit hash, for technical details. Null when the build recorded only a short stamp or no commit."},
                    "tag": {"type": ["string", "null"], "description": "The release tag, present only when the built commit is tagged; null means this build is not a tagged release."},
                    "built_epoch": {"type": ["integer", "null"], "description": "Unix time the build script ran. Null is unknown; a page must not substitute the browser's clock."},
                    "libs": {"type": ["object", "null"], "description": "The rustmesh family this binary links: `{name, version, source, tag, commit, commit_full}`. `source` is `git` for the published Cargo.lock dependency, `workspace` for this repository's path dependencies, or `registry` for a crates.io row. Null only when the build recorded no rustmesh package.", "properties": {
                        "name": {"type": "string"},
                        "version": {"type": ["string", "null"]},
                        "source": {"type": ["string", "null"], "enum": ["git", "workspace", "registry", "other", null]},
                        "tag": {"type": ["string", "null"]},
                        "commit": {"type": ["string", "null"]},
                        "commit_full": {"type": ["string", "null"]}}},
                    "radio": {"type": "string"},
                    "monitor": {"type": "boolean", "description": "True when this run is RX-only."},
                    "survey": {"type": "boolean", "description": "True when this run is the passive survey (`[survey]`): it transmits nothing and `GET /api/scan` answers its grid."},
                    "events": {"type": "integer", "description": "The live cursor: events ever recorded, including every line a restored `[state]` tail carried in. A restart does **not** reset it — that is the point, it is what `since=` reads continue from. For 'what has this process logged', read `events_this_run`."},
                    "events_this_run": {"type": "integer", "description": "Events this process has pushed: the cursor minus the value it was restored to, so 0 at startup on a run that loaded a state file. The number a 'this run' caption wants."},
                    "stats": {"type": "object"},
                    "slots": {"type": "array", "items": {"$ref": "#/components/schemas/SlotRow"}},
                    "duty": {"type": "object", "properties": {
                        "used_ms": {"type": "integer"}, "budget_ms": {"type": "integer"}}},
                    "now": {"type": "integer", "description": "This run's Unix clock. Every `next_epoch` on this payload counts down against **it**, not the reader's clock."},
                    "identity": {"$ref": "#/components/schemas/Identity"},
                    "radio_link": {"$ref": "#/components/schemas/RadioLink", "description": "The transport's own state, pushed by the scan loop: `up` or `lost`, with the reason and what the loop is doing about it. A daemon whose adapter was unplugged must not look connected."},
                    "mqtt": {"type": "object", "description": "**Per airframe**: `{\"meshtastic\": <BusView>, \"meshcore\": <BusView>}` — one row per publisher session, because one table cannot answer for two trees. Each row is what that session's publisher said about its own connection, pushed at each change it actually observes.", "properties": {"meshtastic": {"$ref": "#/components/schemas/BusView"}, "meshcore": {"$ref": "#/components/schemas/BusView"}}},
                    "config": {"type": "object", "description": "The file and this process. `pending` is whether the file on disk has moved since this run armed with it: `true` for an edit written and not yet loaded — a dashboard write that could not reload (a fabric), or an edit made in a terminal that no route ever saw — `false` for a run that is running the file, and `null` (or the block absent) for **unknown, not no**: a run not started from a file has nothing to compare, and neither does one that could not be read at this instant. It is a compare against the exact text the run armed with, so it agrees with `GET /api/config`'s `matches_running` by construction.", "properties": {"path": {"type": ["string", "null"], "description": "The file this run armed from — a path, never the file's contents. Null when the run was not started from one."}, "pending": {"type": ["boolean", "null"], "description": "True when the file on disk has moved since this run armed; false when the run is running the file; null is unknown, not false — no file to compare, or one unreadable at this instant."}}}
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
            "summary": "Neighbours heard, with the names they announced and the relay bytes that carried them",
            "description": "One row per node. A name is a **claim**: it is what the node published in a `NODEINFO_APP` packet or a MeshCore advert, and the signature is not verified here (AGENTS fact 19) — `name_source` says which packet said it, and `name_packet` links to that frame while this run still holds it. `relays[]` is every relay byte the air has carried, with the named nodes each byte could be: a Meshtastic `relay_node` is the LOW byte of a node number, a MeshCore path entry the LEADING byte, which is why `protocol` is part of every candidate match. A relay byte is one protocol's addressing, so `protocol` narrows `relays[]` exactly as it narrows `nodes[]` — a MeshCore read that answered thirty Meshtastic relays underneath one MeshCore node read as a filter that did not work.",
            "parameters": [
                {"name": "n", "in": "query", "schema": {"type": "integer", "default": 200}},
                {"name": "direct_only", "in": "query", "schema": {"type": "string", "enum": ["0", "1", "ever"]}, "description": "`1` keeps rows whose LAST frame arrived with no relay in front of it; `ever` keeps rows heard at zero relays at some point; anything else is a 400 rather than the unfiltered list"},
                {"name": "protocol", "in": "query", "schema": {"type": "string", "enum": ["meshtastic", "mt", "meshcore", "mc", "all", "both"]}, "description": "narrows to one airframe; `all`/`both`/absent keeps both. A misspelling is a 400, not the unfiltered list"}
            ],
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "count": {"type": "integer", "description": "Rows in this answer, after `n`"},
                    "total": {"type": "integer", "description": "Rows that matched the filter, before `n`"},
                    "known": {"type": "integer", "description": "Every node in the table, filtered or not"},
                    "direct_rule": {"type": "string", "description": "Which `direct_only` this answer is, in words, so a subtitle cannot claim the wrong one"},
                    "airframe": {"type": "string", "enum": ["all", "meshtastic", "meshcore"], "description": "Which airframe the rows were filtered to"},
                    "airframe_rule": {"type": "string", "description": "The airframe filter in words"},
                    "by_airframe": {"type": "object", "description": "The WHOLE table's split by airframe (never filtered), so a page can show a Meshtastic/MeshCore breakdown even when the rows are narrowed to one", "properties": {"meshtastic": {"type": "integer"}, "meshcore": {"type": "integer"}}},
                    "truncated": {"type": "boolean"},
                    "nodes": {"type": "array", "items": {"$ref": "#/components/schemas/Neighbour"}},
                    "relays": {"type": "array", "items": {"$ref": "#/components/schemas/RelayView"}, "description": "Relay bytes, narrowed by `protocol` the same way `nodes` is"},
                    "relays_note": {"type": ["string", "null"], "description": "Present when `relays` is empty: nothing has been repeated in front of this antenna yet, which is a fact about the air and not a gap in the data. Under a `protocol` filter it names the protocol it checked."}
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
                "summary": "Cooperative stop (the run flushes its state; SIGTERM and Ctrl-C park this \
                 same stop, a second signal exits without the flush)",
                "responses": ok(json!({"type": "object", "properties": {"stopping": {"type": "boolean"}}}))}}),
        ),
        (
            "/api/restart",
            json!({"post": {
            "summary": "Cooperative restart: the loop exits at the top of its next \
             iteration — state flush + MQTT goodbye — and the process re-execs itself \
             with the same argv",
            "description": "Parked like `send` and `shutdown`: the request itself never \
             kills the process. A `[[radios]]` fabric run refuses it instead of \
             re-execing a process that serves every radio.",
            "responses": ok(json!({"type": "object", "properties": {
                "queued": {"type": "boolean"},
                "radio": {"type": "string"},
                "note": {"type": "string", "description": "What the loop does with the parked request"}
            }}))}}),
        ),
        (
            "/api/mode",
            json!({"post": {
            "summary": "Switch the run between relay and RX-only (a mode switch, not a radio command)",
            "description": "Parked like `restart`: the scan loop leaves at the top of its next \
             iteration — state flush, MQTT good-bye — and the process re-execs itself as \
             `monitor` or `run` in the same PID. Refused while this run is scanning \
             (`code:\"survey\"` — stop the scan first) and by a `[[radios]]` fabric member \
             (`code:\"fabric\"` — one process serves every board). A target that already equals \
             the run's mode answers `queued: false` and restarts nothing.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string", "enum": ["monitor", "run"], "description": "`monitor` is RX only (every transmit refused); `run` arms relaying"}
                },
                "required": ["target"]
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "queued": {"type": "boolean", "description": "False when the run already was that mode"},
                    "radio": {"type": "string"},
                    "from": {"type": "string", "enum": ["run", "monitor"]},
                    "to": {"type": "string", "enum": ["run", "monitor"]},
                    "note": {"type": "string", "description": "What happens next, in the daemon's words"}
                }})),
                "400": {"description": "A target that is not `monitor` or `run` (`code:\"target\"`)", "content": {"application/json": {"schema": error}}},
                "409": {"description": "`code:\"survey\"` (stop the scan first) or `code:\"fabric\"` (one process, many radios)", "content": {"application/json": {"schema": error}}}
            }}}),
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
            "description": "Separate from `/api/packets`: a larger ring with its own cursor, and structured rows instead of prose. `text` appears only when the payload really is text; `preview` carries a one-line, non-binary rendering, and `packet` is firmware's exact port/frame label. A frame nobody can open is still a row (`decoded: false`), which is a different fact from hearing nothing.",
            "parameters": [
                {"name": "n", "in": "query", "schema": {"type": "integer", "default": 200, "maximum": 5000}},
                {"name": "since", "in": "query", "schema": {"type": "integer"}, "description": "Rows with `seq` greater than this, oldest first"},
                {"name": "protocol", "in": "query", "schema": {"type": "string", "enum": ["meshtastic", "meshcore", "mt", "mc"]}},
                {"name": "kind", "in": "query", "schema": {"type": "string", "enum": ["text", "position", "nodeinfo", "routing", "telemetry", "traceroute", "waypoint", "admin", "packet", "advert", "frame"]}},
                {"name": "packet", "in": "query", "schema": {"type": "string"}, "description": "Exact `packet` label after trimming; case-sensitive"},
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
                {"name": "packet", "in": "query", "schema": {"type": "string"}},
                {"name": "decoded", "in": "query", "schema": {"type": "string"}}
            ],
            "responses": {
                "101": {"description": "Switching protocols; each message is a `SnoopEntry`, or a `hello`/`backlog`/`truncated`/`lag` frame"},
                "400": {"description": "A plain GET: this route only answers a websocket upgrade"},
                "401": {"$ref": "#/components/responses/Unauthorized"}
            }}}),
        ),
        (
            "/api/snoop/packet/{seq}",
            json!({"get": {
            "summary": "One heard frame, opened: its bytes and what it means",
            "description": "`seq` is a snoop cursor (`/api/snoop`'s `events[].seq`) or `latest` for the newest row the ring holds. Adds `view` to the row: the port name from firmware's own enum, the text or position or nodeinfo behind it, and for a frame no key opened the daemon's own reason (including whether the published default key was tried). `raw_hex` is the frame as heard and `plain_hex` the bytes an armed channel opened — both exist on the ring already for the MQTT bus, so this serves what was heard, nothing more. Filters on `latest` are the list's, so a link from a filtered feed cannot land on a row that feed would have hidden.",
            "parameters": [
                {"name": "seq", "in": "path", "required": true, "schema": {"type": "string"}, "description": "A snoop cursor, or `latest`"},
                {"name": "slot", "in": "query", "schema": {"type": "string"}},
                {"name": "protocol", "in": "query", "schema": {"type": "string"}},
                {"name": "kind", "in": "query", "schema": {"type": "string"}},
                {"name": "ch", "in": "query", "schema": {"type": "string"}, "description": "Channel name or on-air hash (`dmb`, `0x78`, `78`)"},
                {"name": "node", "in": "query", "schema": {"type": "string"}, "description": "Match `from`, `to`, an advert name, or a flood-path byte"},
                {"name": "decoded", "in": "query", "schema": {"type": "boolean"}},
                {"name": "since", "in": "query", "schema": {"type": "integer"}}
            ],
            "responses": {
                "200": ok(json!({
                    "type": "object",
                    "properties": {
                        "seq": {"type": "integer", "description": "The cursor this row is, repeated at the top"},
                        "raw_hex": {"type": "string", "description": "The frame as heard"},
                        "plain_hex": {"type": "string", "description": "Only when a channel key opened it"},
                        "view": {"type": "object", "description": "`summary`, `port`, `content`, `structure`, `reason`, `caveats` — see the description"}
                    }
                })),
                "404": {"description": "`not_found`: the ring no longer holds that cursor; the answer says which rows it does hold"},
                "400": {"description": "`bad_seq`: neither a cursor nor `latest`"},
                "401": {"$ref": "#/components/responses/Unauthorized"}
            }}}),
        ),
        (
            "/api/phy/failures",
            json!({"get": {
            "summary": "Recent LoRa CRC and header failures, including captured FIFO bytes",
            "description": "A bounded, per-process diagnostic ring. These are PHY failures, not decoded packets: raw bytes and any header fields are unverified reads, and no decryption or radio access happens in this endpoint.",
            "parameters": [
                {"name": "n", "in": "query", "schema": {"type": "integer", "default": 100, "maximum": 500}},
                {"name": "kind", "in": "query", "schema": {"type": "string", "enum": ["crc", "header"]}}
            ],
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "events": {"type": "array", "items": {"$ref": "#/components/schemas/PhyFailureView"}},
                    "cursor": {"type": "integer"},
                    "count": {"type": "integer"},
                    "retained": {"type": "integer"},
                    "capacity": {"type": "integer"},
                    "heard": {"type": "integer"},
                    "sources": {"type": "array", "items": {"$ref": "#/components/schemas/PhySourceTally"}},
                    "unsourced": {"type": "integer", "description": "Retained failures with no readable sender — never attributed to a source"},
                    "sources_note": {"type": "string"},
                    "note": {"type": "string"}
                }
            }))}}),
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
            "/api/noise",
            json!({"get": {
            "summary": "Background noise floor, packet cadence and channel utilization per slot",
            "description": "Three numbers that are not packet RSSI, measured by the scan loop and read here — no endpoint goes and measures on demand, because the loop owns the radio. Each block states how it was measured: `noise.source` is `rssi_inst` (a `GetRssiInst` read of the idle air, the only one of the three that is a direct measurement), `heard_frames` (a distribution derived from frames that arrived, and therefore an upper bound on the floor) or `unavailable`; `usage.basis` is `heard_frames` or `cad`. `usage.channel_util_pct` follows Meshtastic's channel-utilization arithmetic (heard airtime + our TX airtime over the window) under either basis; `usage.busy_pct` is heard airtime / listening time for dwell and the probe hit rate for CAD. An unmeasured value is **absent**, never 0 dBm, and every row carries `caveats` naming what its numbers cannot say — chiefly that a `dwell` plan time-slices the radio, so the cadence distribution is partly our own scan cycle; `lower_bound` says when utilization is a floor and is null when unmeasured. `thermal_floor_dbm` is arithmetic (`-174 dBm/Hz + 10*log10(bw_hz)`) and excludes the receiver's noise figure; no noise figure is published anywhere, because none is measured.",
            "parameters": [
                {"name": "window_s", "in": "query", "schema": {"type": "integer", "default": 300, "maximum": 900}, "description": "Window in seconds; clamped to what the rings hold, and `window_s` in the answer says what was used"}
            ],
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "now": {"type": "integer", "description": "Unix seconds this was read at"},
                    "window_s": {"type": "integer", "description": "The window actually answered"},
                    "scan_mode": {"type": "string", "enum": ["dwell", "cad"], "description": "The receive mechanism the loop is running, which is what bounds two of the three blocks"},
                    "slots": {"type": "array", "items": {"$ref": "#/components/schemas/ConditionSlot"}}
                }
            }))}}),
        ),
        (
            "/api/scan",
            json!({"get": {
            "summary": "The RX-only survey run's table: what each frequency/SF/bandwidth combination has been sampled and heard",
            "description": "One row per (frequency, SF, bandwidth, airframe) combination the survey loop has visited, in first-visit order. `visits` counts every cycle, `hits` the detections, and the decode attempt's verdict is split into `decoded`/`crc_err`/`hdr_err`/`timeouts`. Detection is probabilistic — one visit per cycle — so zero hits means this run sampled the combination and heard nothing, **never proof that the frequency is empty**. The loop owns the radio: nothing here samples on demand.",
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "started": {"type": ["integer", "null"], "description": "Unix seconds the survey began; null until the loop reports it"},
                    "phase": {"type": "string", "enum": ["idle", "scanning"]},
                    "targets": {"type": "integer", "description": "How many combinations this run cycles through"},
                    "quiet_hz": {"type": "integer", "description": "The baseline frequency the run rests on between targets"},
                    "rows": {"type": "array", "items": {"$ref": "#/components/schemas/SurveyRow"}},
                    "presets": {"type": "array", "description": "Every firmware/MeshCore preset, joined to the rows above: `verdict` is `heard` (a frame decoded there), `detected` (CAD hits, nothing decoded), `quiet` (visited, nothing detected) or `unsampled`. The join is by protocol + SF + bandwidth inside a ±bw/2 skirt, not equality — a coarse grid point detects an air it cannot demodulate.", "items": {"type": "object", "properties": {
                        "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                        "id": {"type": "string"},
                        "label": {"type": "string"},
                        "freq_hz": {"type": "integer"},
                        "bw_khz": {"type": "integer"},
                        "sf": {"type": "integer"},
                        "cr": {"type": "integer"},
                        "region": {"type": "string"},
                        "verified": {"type": "boolean", "description": "This bench received that air itself; false means cited from firmware/docs"},
                        "verdict": {"type": "string", "enum": ["heard", "detected", "quiet", "unsampled"]},
                        "decoded": {"type": "integer", "description": "Joined rows' frames a channel opened"},
                        "hits": {"type": "integer"},
                        "visits": {"type": "integer"},
                        "last_hit": {"type": ["integer", "null"], "description": "Epoch-ms of the newest joined detection"},
                        "last_rssi_dbm": {"type": ["integer", "null"], "description": "The newest hit's ARM level — a GetRssiInst read taken on entry to the listen, so the noise floor the arm landed on, not the level of whatever caused it — never 0"},
                        "floor_pct": {"type": ["number", "null"], "description": "This run's own CAD false-arm rate at this SF and bandwidth, percent, measured on the survey's baseline frequency; absent until a baseline cycle at that shape completes. A measured 0.0 is an observation, not the absence of a floor"},
                        "floor_visits": {"type": ["integer", "null"], "description": "Baseline visits `floor_pct` was measured over; absent when the floor is unmeasured"},
                        "above_floor": {"type": ["boolean", "null"], "description": "Whether this row's hit count clears the floor's upper bound by 3σ — a thin row cannot, however good its percentage looks. Null when the floor is unknown, which is not the same answer as false"}
                    }}},
                    "presets_note": {"type": "string", "description": "The join rule and the honesty caveat, repeated in every answer"},
                    "mode": {"type": "string", "enum": ["run", "monitor", "survey", "spectrum"], "description": "What this process is running, stated by the daemon — the page's Start/Stop button depends on it and must not infer a mode from which fields are set"},
                    "can_start": {"type": "boolean", "description": "Whether a scan could start from this run: the grid lives in the config file the fresh image re-reads"},
                    "resumes": {"type": ["string", "null"], "description": "For a scan run: the mode it returns to when the window closes"},
                    "until": {"type": ["integer", "null"], "description": "For a scan run given a window: the Unix second it ends"},
                    "note": {"type": "string", "description": "The honesty caveat, repeated in every answer"}
                }
            }))}}),
        ),
        (
            "/api/scan/start",
            json!({"post": {
            "summary": "Stop the repeater and walk the survey grid for a bounded window",
            "description": "A **mode switch**, not a radio command: the request writes the `[survey]` grid if the file lacks one (through the config API's single write path, `.bak` and file mode included) and parks the same request `rmesh ctl scan-start` parks. The scan loop leaves at the top of its next iteration — state flush, MQTT goodbye — and the process re-execs as `survey <config> --seconds <n> --resume <mode>`. Relaying is **off** for the duration; the window always has an end, and `--resume` brings the previous mode back by itself. A `[[radios]]` fabric member refuses the switch at the top of its loop and logs why — one process serves every board, so a re-exec would drop the other radios' state — which is why `queued` there is not a promise.",
            "requestBody": {"required": false, "content": {"application/json": {
                "schema": {
                    "type": "object",
                    "properties": {
                        "minutes": {"type": "integer", "minimum": 1, "maximum": 1440, "default": 20, "description": "The window; the answer reports the number actually used"},
                        "freqs": {"type": "array", "items": {"type": "integer"}, "description": "Explicit target frequencies (Hz)"},
                        "band": {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2, "description": "[start_hz, end_hz] to sweep"},
                        "step_khz": {"type": "integer", "minimum": 1},
                        "sfs": {"type": "array", "items": {"type": "integer", "minimum": 5, "maximum": 12}},
                        "bws": {"type": "array", "items": {"type": "integer"}, "description": "Bandwidths in kHz, as the config file writes them (MeshCore's 62.5 is 62)"},
                        "symbols": {"type": "integer", "minimum": 1, "maximum": 8, "description": "CAD detection length"},
                        "baseline_hz": {"type": "integer", "description": "The frequency the run rests on between targets"},
                        "decode_ms": {"type": "integer", "minimum": 100, "description": "How long a detection gets to deliver a frame"}
                    }
                }
            }}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "queued": {"type": "boolean"},
                    "radio": {"type": "string"},
                    "minutes": {"type": "integer", "description": "The window the scan will actually run"},
                    "resumes": {"type": "string", "description": "The mode that comes back when the window closes"},
                    "written": {"type": ["string", "null"], "description": "The config file, when the grid had to be written"},
                    "backup": {"type": ["string", "null"]},
                    "diff": {"type": "string", "description": "The unified diff of the grid that was written, with any secret in either text scrubbed"},
                    "moved": {"type": "array", "items": {"type": "string"}, "description": "Which `[survey]` keys actually changed"},
                    "note": {"type": "string", "description": "What the loop does next, including a warning when the file has no [web] listen and the page will drop"}
                }})),
                "400": {"description": "A malformed body, a grid outside the synthesizer's range, or one that did not validate — nothing was written", "content": {"application/json": {"schema": error}}},
                "409": {"description": "`scanning`: this run is already walking a grid, so there is nothing to pause", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/scan/stop",
            json!({"post": {
            "summary": "Close the scan window early and resume relaying now",
            "description": "Parks a `Mode` switch (not `Same`), so the resumed repeater is not left running on the scan's `--seconds` deadline. Like `start`, the radio is handed over by the thread that owns it.",
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "queued": {"type": "boolean"},
                    "radio": {"type": "string"},
                    "resumes": {"type": "string"},
                    "note": {"type": "string"}
                }})),
                "409": {"description": "`not_scanning`: this run is not scanning, so there is no window to close", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/spectrum",
            json!({"get": {
            "summary": "Current RX-only spectrum plan, partial snapshot and completed sweeps",
            "description": "Reads the engine-owned current snapshot and bounded completed history. RSSI bins carry median/min/max and rejected counts; CAD bins carry detection booleans; experimental spectral-scan power bins are a separate 33-bin histogram, never a frequency axis. Partial snapshots are marked and do not advance the completed cursor. Missing values are null, never 0 dBm.",
            "parameters": [
                {"name": "since", "in": "query", "schema": {"type": "integer"}, "description": "Return completed sweeps after this cursor, oldest first; a full page's cursor is the next page's since"},
                {"name": "n", "in": "query", "schema": {"type": "integer", "default": 64, "maximum": 256}}
            ],
            "responses": ok(json!({
                "type": "object",
                "properties": {
                    "instance": {"type": "integer", "description": "Daemon-process identity; sweep cursors restart when it changes"},
                    "active": {"type": "boolean"}, "mode": {"type": "string"}, "plan": {"type": "object"},
                    "current": {"type": ["object", "null"], "description": "In-progress snapshot; partial=true, seq=0, expected_bins gives progress"},
                    "sweeps": {"type": "array"}, "cursor": {"type": "integer", "description": "Last completed row returned for a cursor page; the newest retained completed cursor for an initial view"}, "retained": {"type": "integer"},
                    "capacity": {"type": "integer"}, "truncated": {"type": "boolean"}, "note": {"type": "string"}
                }
            }))}}),
        ),
        (
            "/api/spectrum/events",
            json!({"get": {
            "summary": "Live spectrum sweeps and partial progress (websocket)",
            "description": "Subscribe before reading the backlog. With no since, retained history is drained from cursor zero; full pages are drained before live delivery. Messages are hello, backlog/truncated, completed SpectrumSweep objects, and partial messages shaped as {\"kind\":\"partial\",\"event\":…}; partial seq is zero and never advances the completed cursor. Lag asks the client to resync by cursor. Websocket authentication uses the same ?auth= handshake credential as the other live feeds.",
            "responses": {
                "101": {"description": "Switching protocols"},
                "400": {"description": "A plain GET"},
                "401": {"$ref": "#/components/responses/Unauthorized"}
            }}}),
        ),
        (
            "/api/spectrum/start",
            json!({"post": {
            "summary": "Pause relaying and start the dedicated RX-only analyzer",
            "description": "Parks a spectrum target and re-execs as `spectrum <config> --resume <mode>` in the same PID. The analyzer never transmits. An empty body uses the configured method; method=rssi, cad, both, or spectral-scan is a one-run override through Target::SpectrumMethod or SpectrumExperimental. The saved config is not changed. A fabric refuses the switch.",
            "requestBody": {"required": false, "content": {"application/json": {"schema": {"type": "object", "additionalProperties": false, "properties": {"method": {"type": "string", "enum": ["rssi", "cad", "both", "spectral-scan"], "description": "Optional one-run analyzer method override; no config write"}}}}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {"queued": {"type": "boolean"}, "resumes": {"type": "string"}, "note": {"type": "string"}}})),
                "409": {"description": "Already analyzing, survey active, or fabric"}
            }}}),
        ),
        (
            "/api/spectrum/stop",
            json!({"post": {
            "summary": "Stop spectrum analysis and resume the previous mode",
            "responses": {
                "200": ok(json!({"type": "object", "properties": {"queued": {"type": "boolean"}, "resumes": {"type": "string"}}})),
                "409": {"description": "Not analyzing"}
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
            "summary": "Validate, back up and write the config file — and reload the run onto it",
            "description": "The scan loop keeps the config it armed with: the request itself never retunes a live run — but a write that moved the file now parks the cooperative reload by default (`?restart` absent means true), so the loop leaves through its normal exit and re-execs on the file it just wrote. `?restart=false` stages several applies behind one reload. Refused with 409 `secret_loss` when the candidate drops a secret the running config holds, because the redacted config this API serves cannot be round-tripped.",
            "parameters": [
                {"name": "allow_secret_loss", "in": "query", "schema": {"type": "boolean", "default": false}},
                {"name": "restart", "in": "query", "schema": {"type": "boolean", "default": true}, "description": "Absent means: reload the run with what was just written. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload. This route's body is raw TOML rather than JSON, which is why its flag is a query parameter where every other config write carries it in the body."}
            ],
            "requestBody": {"required": true, "content": {
                "application/toml": {"schema": {"type": "string"}},
                "application/json": {"schema": {"type": "object", "properties": {"text": {"type": "string"}}}}
            }},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "written": {"type": "string"},
                    "backup": {"type": "string"},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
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
                    "starters": {"type": "array", "items": {"type": "object"}, "description": "One-click plans a slot editor fills its drafts from: a label, a note, and the preset ids the plan is built from. Drafts only — a click never writes."},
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
                    "identity_options": {
                        "type": "array",
                        "description": "The identity kinds a slot picker may offer, server-driven so the UI cannot copy a list the validator enforces separately.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "value": {"type": "string", "enum": ["mc_advertise", "nodeinfo", "position"]},
                                "label": {"type": "string"},
                                "protocol": {"type": "string", "enum": ["meshcore", "meshtastic"]}
                            }
                        }
                    },
                    "effective": {"$ref": "#/components/schemas/Effective"}}})),
                "400": {"description": "`base=true` with no `toml`, or text that does not validate",
                        "content": {"application/json": {"schema": error}}}
            }},
            "post": {
            "summary": "Rewrite the slot region from a full plan, write it, answer the diff",
            "description": "`slots` replaces the whole plan, in scan order: the first slot becomes `[slot]` (the primary) and the rest `[[slots]]`. The text it rewrites is the **file on disk** unless `base_toml` is posted, and the diff is against that file too, because that is what `apply` will overwrite — `matches_running: false` says the run itself is behind the file. Only the `[slot]`/`[[slots]]` region is touched — every other table keeps its bytes, comments included — with **one exception**: a plan that arms MeshCore relaying on a file whose `[mc_relay] path_hash` is absent gets `path_hash = \"auto\"` written in the same write (the one stamp the engine can derive, taken from the armed MeshCore identity — `[mc_advertise]` or an enabled `[[identities]]` row), and the answer says so in `warnings`; a typed value is never overwritten, and with no armed identity the validation refusal stands. Inside the region a key whose value did not move keeps the text the file used for it, so `freq_hz = 906_875_000` and `sync_word = 0x1424` survive the round trip and the diff contains only what was actually changed. The blocks themselves are rebuilt from the canonical key set, so a comment sitting between two slot blocks leaves with them; the diff shows it going. A region interleaved with other tables is refused rather than flattened. The result goes through the same checks as `POST /api/config/validate`, and a refusal still answers with the candidate file and the diff, because that is the text the operator has to fix. This route is the write: a plan that moved goes to the file through the one write path `apply` and the channel editor use, and the write parks the cooperative reload that arms it (`restarting`; `restart: false` stages it). `changed: false` means the file already says exactly this.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "slots": {"type": "array", "minItems": 1, "items": {"$ref": "#/components/schemas/SlotDraft"}},
                    "base_toml": {"type": "string", "description": "The text to rewrite; defaults to the file on disk, which may be ahead of this run."},
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with the plan that was just written — a write that moved the file is the operator asking the **run** to change, not only the file, so the reload comes as part of the write. `false` writes the file and leaves the run scanning what it was, for a caller staging several writes behind one reload."}
                },
                "required": ["slots"]
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "description": "The plan is valid; a changed plan was written to the file.", "properties": {
                    "changed": {"type": "boolean", "description": "False when the file already says exactly this plan."},
                    "restart_required": {"type": "boolean", "description": "A new plan is a new run: the scan loop keeps the config it armed with."},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
                    "matches_running": {"type": ["boolean", "null"], "description": "Whether the file this candidate is based on still says what the live run is doing."},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The config path, or null when nothing moved."},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The `.bak` the one write path kept; null with no write."},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "new_toml": {"type": "string", "description": "The candidate file, as written — or for a run with no file, the text to write by hand."},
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
            "description": "One route, three `action`s. `set` (the default) writes a key — pasted `secret_b64` or `generate: true` — and **creates the entry when `name` is absent**, which is the only add. `rename` moves the name and leaves the key alone. `remove` deletes the entry. Every action writes the file itself, answers `restart_required` and parks the reload that arms the change. **No endpoint ever serves a key**: the answer carries the channel hash (public — it is in every frame header), whether the key decodes, and its byte length; never the value. A generated key is never handed back at all, which is why this route writes the file instead of returning text for `POST /api/config/apply`.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["set", "rename", "remove"], "default": "set", "description": "Absent means `set`, so a set-only body written before this field existed still works."},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "name": {"type": "string", "description": "The channel the action names. For `set` on an existing Meshtastic `[channel]` it must match that name: name ⊕ key is the on-air channel hash, so a silent change moves the air — use `rename`."},
                    "new_name": {"type": "string", "description": "`rename` only: the replacement name, trimmed, non-empty, ≤ 64 characters, no control characters. Must not already name another entry of the same protocol."},
                    "secret_b64": {"type": "string", "description": "`set` only: standard base64 decoding to 16 or 32 bytes. Sent once, never read back."},
                    "generate": {"type": "boolean", "description": "`set` only: ask the daemon for a fresh key from the OS CSPRNG."},
                    "bytes": {"type": "integer", "enum": [16, 32], "default": 32, "description": "`set`+`generate` only: length of the minted key; 16-byte Meshtastic PSKs speak AES-128."},
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written — a write that moved the file is the operator asking the **run** to change, not only the file, so the reload comes as part of the write. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."}
                },
                "required": ["protocol", "name"]
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["set", "rename", "remove"], "description": "Echoed, so a client that sent no action can see what ran."},
                    "written": {"type": "string"},
                    "backup": {"type": "string"},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
                    "changed": {"type": "boolean", "description": "False only for a `set` whose candidate equals the file byte-for-byte."},
                    "channel": {"anyOf": [{"$ref": "#/components/schemas/ChannelRow"}, {"type": "null"}], "description": "The row as written; null for `remove`."},
                    "removed": {"anyOf": [{"type": "object", "properties": {
                        "protocol": {"type": "string"},
                        "name": {"type": "string"},
                        "index": {"type": "integer", "description": "Position it held before deletion"}
                    }}, {"type": "null"}], "description": "`remove` only: what left the file."},
                    "tx_default_changed": {"type": "boolean", "description": "True when the removed row was the one a send signs with (`[channel]`, or `mc_channels[0]`) and the next row took over — for Meshtastic, the built-in `LongFast` row when armed — or no row is left (`[relay] default_channel` off)."},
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
            "description": "`[mc_advertise]` puts a **signed** MeshCore advert on air on a timer: the only MeshCore transmission a peer can attribute to this node (an un-advertised relayer is invisible by name). `enable` and `disable` write `enabled` and nothing else; `set` (the default when `action` is omitted) writes whichever of `interval_s`, `name`, `slot` and `key` the body carried. The table's `key` is a **path** to the ed25519 seed, not a key — which is why this route may serve it back while no endpoint serves a PSK. Nothing is scheduled mid-run by this call: it writes the file and parks the cooperative reload that arms the schedule (`restarting`), because a schedule started mid-run would reset `last_ts`, and MeshCore drops an advert that is not strictly newer than the last one it heard from us.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["enable", "disable", "set"], "default": "set", "description": "Absent means `set`. `enable`/`disable` refuse any other field in the body rather than ignoring it. There is no `remove`: an absent block already means off, and deleting it would lose the name and interval with the schedule state still beside it."},
                    "enabled": {"type": "boolean", "description": "`set` only: the same thing `enable`/`disable` write."},
                    "interval_s": {"type": "integer", "minimum": 60, "description": "Seconds between adverts. At least 60 (an advert more often than that is channel filler) and at most 2592000. Default 7200."},
                    "name": {"type": "string", "description": "The advertised node name. MeshCore's `isValidName` forbids `[ ] \\ : , ? *` and truncates at 31 bytes, so a name either of those would change is refused here rather than written and silently rewritten on air."},
                    "slot": {"type": "string", "description": "Which slot the advert leaves from. Must be a MeshCore slot; a `[[radios]]` fabric must name one, because one identity must not be advertised N times."},
                    "key": {"type": "string", "description": "Path to the ed25519 seed file (created 0600 if missing). Served back — it is a path. Changing it changes the **node id**, which is the public key's first byte, so peers will see a second node."},
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written — a write that moved the file is the operator asking the **run** to change, not only the file, so the reload comes as part of the write. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "table": {"type": "string", "examples": ["mc_advertise"]},
                    "action": {"type": "string", "enum": ["enable", "disable", "set"], "description": "Echoed, so a client that sent no action can see what ran."},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The config path, or null when nothing moved."},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The `.bak` `write_toml` kept; null with no write."},
                    "changed": {"type": "boolean", "description": "False when the saved configuration already matches: no `.bak`, no write, no line of diff."},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
                    "matches_running": {"type": ["boolean", "null"], "description": "Whether the file still says what the live run armed with. False is a pending restart."},
                    "new_toml": {"type": "string", "description": "The candidate, with every secret the document holds redacted: an appended block lands next to `[channel] psk_b64`, and diff context would otherwise carry the PSK."},
                    "diff": {"type": "string", "description": "Unified diff against the file on disk, redacted the same way."},
                    "warnings": {"type": "array", "items": {"type": "string"}, "description": "What the change does to the air: a new key file is a new identity, a slot outside the plan will not run the schedule, plus the write's own notes (a tightened file mode)."},
                    "note": {"type": "string", "description": "What happens next, in one short clause. A write that parked a reload answers the single word `restarting`; a write that did not names what the restart is for (`restart to start broadcasting`), the fact the run knows and a page cannot derive. It is deliberately not a paragraph — `restart_required`, `changed`, `restarting` and `matches_running` are the fields a machine reads, and a note that restates them has to be read past to reach what is new. A refusal is still prose, verbatim."},
                    "planned": {"anyOf": [{"$ref": "#/components/schemas/McAdvertise"}, {"type": "null"}], "description": "The table as the file will arm it after a restart — `GET /api/config`'s own view. The node id and public key are not here: they are `/api/status`'s `identity` block for the armed run, and the `identities` entity rows' read-only `node_id`/`public_key` on `/api/config/effective`."}
                }})),
                "400": {"description": "An unknown `action`, a field that belongs to `/api/config/nodeinfo`, a field beside `enable`/`disable`, an `interval_s` outside its range, a name MeshCore would strip or truncate, or a candidate `Config::validate` refuses — a MeshCore advert with no MeshCore slot in the plan. A refusal carries `new_toml` and `diff`, because that is the text to fix, and leaves the file untouched", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write (a derived `[[radios]]` config), or the file on disk no longer parses, or `[mc_advertise]` is written in a shape this endpoint will not rewrite (an inline table, an array of tables)", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/nodeinfo",
            json!({"post": {
            "summary": "Switch the signed Meshtastic nodeinfo broadcast on or off",
            "description": "`[nodeinfo]` puts a signed `NODEINFO_APP` broadcast on air on a timer, which is what makes this node appear in a Meshtastic app as a named node instead of an anonymous `!hex`. The signature is XEdDSA over the Curve25519 key in `key`, and **that key decides the node id**: firmware's `NodeDB::setIDs` takes `!crc32(public_key)`, so enabling this transmits as that id and the daemon says so at startup. Same shape and same rules as `/api/config/adverts`: `enable`/`disable` write `enabled` alone, `set` writes what the body named, the file is written and the run reloads onto it (`restarting`), and nothing is scheduled mid-run. The frame goes out on the slot named by `slot` (default: the plan's Meshtastic egress) with the key `POST /api/config/channels` manages — there is no per-send channel here.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["enable", "disable", "set"], "default": "set", "description": "Absent means `set`; `enable`/`disable` refuse any other field beside them."},
                    "enabled": {"type": "boolean", "description": "`set` only."},
                    "interval_s": {"type": "integer", "minimum": 3600, "description": "Seconds between broadcasts. At least 3600 — nodeinfo is routing data, not chat, and Meshtastic's own nodeinfo rate is hours — and at most 2592000. Default 14400."},
                    "long_name": {"type": "string", "description": "The name shown in apps: at most 24 UTF-8 bytes (firmware's cap), refused rather than truncated. Defaults to `[device] name`."},
                    "short_name": {"type": "string", "description": "The short name: at most 4 bytes. Defaults to the leading bytes of the long name."},
                    "slot": {"type": "string", "description": "Which slot it leaves from. Must be a Meshtastic slot: a MeshCore slot's sync word cannot receive a Meshtastic frame in either direction. A `[[radios]]` fabric must name one."},
                    "key": {"type": "string", "description": "Path to the Curve25519 private key (created 0600 if missing). Served back: a path, not a secret. Changing it changes the node id."},
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written — a write that moved the file is the operator asking the **run** to change, not only the file, so the reload comes as part of the write. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."}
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
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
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
            "/api/config/position",
            json!({"post": {
            "summary": "Set the fixed position this radio publishes, and its broadcast timer",
            "description": "`[position]` is the coordinates an operator typed in. A host-side repeater has no GPS, and this table is firmware's own `fixed_position` mode: the coordinates never move on their own. `set` writes whichever of `lat`, `lon`, `alt_m`, `interval_s`, `precision_bits` and `slot` the body named; `enable`/`disable` move `enabled` alone. **Meshtastic** gets a `POSITION_APP` frame on a timer whose floor is firmware's stationary one — `max(interval_s, 21960 s)` (`PositionModule.cpp:589-598`) — and **MeshCore** carries the same pair inside its signed advert app_data, with no altitude field at all. The response is a file write that parks the run's own reload (`restarting`), never a live retune: a schedule started mid-run would reset the packet id peers dedup on.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written — a write that moved the file is the operator asking the **run** to change, not only the file, so the reload comes as part of the write. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."},
                    "action": {"type": "string", "enum": ["enable", "disable", "set"], "default": "set", "description": "Absent means `set`; `enable`/`disable` refuse any other field beside them."},
                    "enabled": {"type": "boolean", "description": "`set` only."},
                    "lat": {"type": "number", "minimum": -90, "maximum": 90, "description": "Degrees north. Required with `lon`; `0,0` is refused — it is firmware's all-zero no-position and a map marker in the Gulf of Guinea."},
                    "lon": {"type": "number", "minimum": -180, "maximum": 180, "description": "Degrees east. `lat` and `lon` are one value: sending one without the other is a 400."},
                    "alt_m": {"type": "integer", "description": "Metres above mean sea level. Meshtastic only; MeshCore has no altitude field in an advert."},
                    "interval_s": {"type": "integer", "minimum": 1, "description": "Seconds between broadcasts. A fixed position never moves, so the value actually on air is `max(this, 21960)` — 6 h plus one dedup tick."},
                    "precision_bits": {"type": "integer", "minimum": 1, "maximum": 32, "description": "How many top bits of each coordinate survive (`PositionPrecision.cpp:50-63`). 32 is exact, 15 is the public-channel cap firmware applies, 1 degree-cell at 1 bit."},
                    "slot": {"type": "string", "description": "Which slot it leaves from. Must be a Meshtastic slot."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "table": {"type": "string", "examples": ["position"]},
                    "action": {"type": "string", "enum": ["enable", "disable", "set"]},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "changed": {"type": "boolean"},
                    "restart_required": {"type": "boolean"},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
                    "matches_running": {"type": ["boolean", "null"]},
                    "new_toml": {"type": "string"},
                    "diff": {"type": "string"},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "note": {"type": "string"},
                    "planned": {"type": "object", "description": "`GET /api/config`'s `position` view: the file's pair, the derived effective interval and slot."}
                }})),
                "400": {"description": "An unknown `action`, `lat` without `lon`, an out-of-range coordinate, a precision outside 1..=32, or a candidate `Config::validate` refuses — a position with no Meshtastic slot in the plan", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write, or the file on disk no longer parses, or `[position]` is written in a shape this endpoint will not rewrite", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/identities",
            json!({"post": {
            "summary": "Create, generate, edit, enable/disable or remove a named identity entity",
            "description": "An identity entity is a row of `[[identities]]` (`id`, `kind`, `enabled`, `interval_s`, `key`, and the kind's fields); a slot references one by `id`. Legacy `[mc_advertise]`/`[nodeinfo]`/`[position]` tables merge in as implicit entities whose id is the kind string, so `set`/`enable`/`disable`/`remove` edit the singleton block in place and `add` appends a declared row. `generate` is `add` with a key: it creates or adopts the identity seed through the schedulers' own loaders (one key format, one directory rule) and answers the public `identity` — `node_id`, `public_key`, MeshCore's `path_hash`, the key path, and whether this call created the file. The key is made after the candidate validates and before the file moves, so an invalid existing key refuses with the daemon's reason and neither file moves; the seed never crosses. A declared row does **not** replace its kind: entities are every enabled table plus every enabled row, built-in first, and the first of a kind is the identity this radio originates as — so adding a row never renumbers the run or moves `[mc_relay] path_hash = \"auto\"`'s stamp. Same write path and gate as the two broadcast routes: file-on-disk base, `Config::validate` referee, one `write_toml` path, a refusal carries `new_toml` + `diff`, `restart_required` beside `restarting`, and no secret crosses (the `key` is a path). Removing an entity leaves its carrier **dormant, not invalid**.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written — a write that moved the file is the operator asking the **run** to change, not only the file, so the reload comes as part of the write. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."},
                    "action": {"type": "string", "enum": ["add", "generate", "set", "enable", "disable", "remove"], "default": "set"},
                    "id": {"type": "string", "description": "The entity id. Required except for `add` and `generate`, which derive one when absent."},
                    "kind": {"type": "string", "enum": ["mc_advertise", "nodeinfo"], "description": "`add` and `generate` only: the entity's mesh protocol (position is a singleton, not addable; `generate` refuses it outright — a position has no identity key)."},
                    "enabled": {"type": "boolean"},
                    "name": {"type": "string", "description": "MeshCore advert name. Required by `generate` (a nameless advert is refused by every peer); optional on `add`, which creates the row off."},
                    "adv_type": {"type": "string", "enum": ["repeater", "chat"], "description": "MeshCore advert type; served as `type` on the wire."},
                    "long_name": {"type": "string", "description": "Meshtastic `User.long_name`. Optional on `generate`: `[device] name` stands in."},
                    "short_name": {"type": "string", "description": "Meshtastic `User.short_name`. Optional on `generate`: the long name's first four bytes stand in."},
                    "key": {"type": "string", "description": "Path to the identity seed (a path, never a key). `generate` without one uses the default path beside `[state] path` — the same derivation the schedulers arm from — and an existing file there is adopted, not overwritten."},
                    "interval_s": {"type": "integer", "minimum": 60},
                    "lat": {"type": "number"}, "lon": {"type": "number"},
                    "alt_m": {"type": "integer"}, "precision_bits": {"type": "integer"}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "changed": {"type": "boolean"},
                    "restart_required": {"type": "boolean"},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
                    "matches_running": {"type": ["boolean", "null"]},
                    "new_toml": {"type": "string"},
                    "diff": {"type": "string"},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "note": {"type": "string"},
                    "entity": {"anyOf": [{"type": "object"}, {"type": "null"}], "description": "The entity as the file will arm it, or null after a remove. Its `node_id`/`public_key` are read from the key file when one exists."},
                    "removed": {"anyOf": [{"type": "object"}, {"type": "null"}]},
                    "identity": {"anyOf": [{"type": "object"}, {"type": "null"}], "description": "`generate` only: the public identity the key now holds — `node_id` (`!xxxxxxxx` for Meshtastic, three bytes' hex for MeshCore), `public_key` (hex), `path_hash` (MeshCore only), `key_path` (a path, never key material), and `created` (whether this call made the file). Null for every other action."}
                }})),
                "400": {"description": "An unknown action, a bad kind, a missing id, a `generate` of a position or a nameless MeshCore advert, an existing key that does not parse (the daemon's reason, neither file moved), or a candidate `Config::validate` refuses", "content": {"application/json": {"schema": error}}},
                "409": {"description": "No config file to write, the file no longer parses, an id that does not exist, or a duplicate id on `add`/`generate`", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/advert",
            json!({"post": {
            "summary": "Send an identity advert now instead of on its timer",
            "description": "The operator's `POST /api/advert` asks the scan loop to put the `[nodeinfo]` and/or `[mc_advertise]` frame on air **now**. It is a parked request, not a live retune: the scan loop owns the radio, and an advert issued from the RX dwell never reaches this chip (fact 32) — only `engine::emit_frame` does standby → frequency → parameters. The body may name `protocol` (`meshcore`, `meshtastic`, `both`; default `both`); an airframe this run never armed is refused with the reason, never silently dropped. `local: true` asks for firmware's `advert.zerohop`: a MeshCore **zero-hop** advert (`ROUTE_DIRECT`, `path_len = 0`) that teaches a nearby app a Direct contact; it is refused for `meshtastic` and for `both`, and it never moves the flood schedule. A monitor, survey or spectrum run refuses outright. `sent` and `next_epoch` on `/api/status`'s `identity` block move when the flood frame leaves; a zero-hop frame moves `sent`/`last_epoch` only.",
            "requestBody": {"required": false, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "protocol": {"type": "string", "enum": ["meshcore", "meshtastic", "both"], "default": "both", "description": "Which identity to re-broadcast. An omitted body means `both`."},
                    "local": {"type": "boolean", "default": false, "description": "MeshCore only: send the zero-hop advert (`advert.zerohop`) instead of the flood advert. Refused with `meshtastic`/`both`."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "queued": {"type": "boolean"},
                    "protocol": {"type": "string"},
                    "local": {"type": "boolean", "description": "Present and true on a zero-hop request."},
                    "note": {"type": "string"}
                }})),
                "400": {"description": "A malformed body, a `protocol` that is none of the three, or `local` with a non-MeshCore protocol", "content": {"application/json": {"schema": error}}},
                "409": {"description": "A monitor, survey or spectrum run (`code` is the mode) refuses: neither transmits", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/mqtt",
            json!({"post": {
            "summary": "Edit the two MQTT brokers — one per protocol — with their topics, payload shape and credentials",
            "description": "`[mqtt]` is the one output that leaves this machine, and a broker that refuses a CONNACK leaves the dashboard exactly as quiet as a run that publishes nothing — so every rule `Config::validate` enforces at startup is mirrored here as a 400 that names the key. **A broker is a protocol.** Each airframe is its own MQTT connection, so each one's `url`, `username`, credential, `qos`, `keepalive_s`, `status_interval_s` and `metrics_interval_s` live in its own object (`meshtastic` / `meshcore`) and are written into `[mqtt.meshtastic]` / `[mqtt.meshcore]`: one protocol can dial a LAN gateway while the other dials elsewhere. **Only `enabled` and `plaintext` stay top level** — the first starts both sessions, the second is about what a MeshCore row contains, not how a socket is dialed — and a body that names one of the eight moved keys at the top level is refused by name with the object it belongs in. `[mqtt]`'s own fields stay readable and honoured as the defaults a protocol inherits when its slice omits them, so an existing one-broker file needs no edit; this route simply never writes them. Every field is optional: **one an object omits keeps the file's value**, which is what lets a page change a topic root without reading a password back. `password` is **write-only** like every secret here (omitted keeps it, `\"\"` removes it, no endpoint serves it), and `password_env` wins while its variable is set — a password written behind a name that is **not** in this daemon's environment removes the name in the same write, because it would otherwise outrank the value at every startup. The two sessions publish two shapes: Meshtastic sends firmware's own contract — a binary protobuf `ServiceEnvelope` on `<root>/2/e/<channel>/<gateway>`, `mp_encrypted` (as-heard ciphertext) while `encryption` is true and `mp_decoded` when it is false, and nothing at all for a frame this radio cannot read — and MeshCore sends this project's own JSON rows. A bare `host` or `host:port` is written as `mqtt://host:1883`; a TLS scheme is **refused, not downgraded**, because this build has no TLS. A body carrying any protocol's password is gated by `[web] key_edits`: loopback by default; a network peer needs `key_edits = \"any\"` plus a password. Writes the file and parks the reload by default (`restarting`); the live publisher threads are untouched either way, which is what `bus_now` reports.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written — a write that moved the file is the operator asking the **run** to change, not only the file, so the reload comes as part of the write. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."},
                    "enabled": {"type": "boolean", "description": "Publish at all, for both protocols. Still needs a broker somewhere: a request that would leave the file enabled with no url anywhere is refused."},
                    "plaintext": {"type": "boolean", "description": "Include the decoded payload as text in this project's own JSON rows. Only the MeshCore session can carry it (the firmware envelope has no field for it): any host that can reach its broker can subscribe to it."},
                    "meshtastic": {"type": "object", "description": "Meshtastic's broker and payload: written under `[mqtt.meshtastic]`, with `topic_root`/`client_id` under its `[mqtt.meshtastic.air]` sub-table. Publishes firmware's `msh/<region>/2/e/…` tree; with no `url` here it dials `[mqtt] url`.", "properties": {
                        "url": {"type": "string", "description": "**This protocol's broker.** Same shapes and refusals as the old table-level `url`: `mqtt://host:1883`, `tcp://host:1883`, or a bare `host[:port]` normalised to the first. `\"\"` removes it and the protocol inherits `[mqtt] url` — which is why `enabled = true` needs a broker *somewhere*, not in both places."},
                        "username": {"type": "string", "description": "This protocol's broker user. `\"\"` removes it; absent inherits `[mqtt] username`. Unlike the password this is answered back."},
                        "password": {"type": "string", "writeOnly": true, "description": "This protocol's broker credential. Omitted keeps the slice's value, `\"\"` removes it, non-empty writes it. Naming it (or `password_env`) gives the session **its own credential chain**: `[mqtt]`'s pair never reaches it. Never in any answer — `new_toml` and `diff` go through the scrubber that keeps a PSK out of a channel edit."},
                        "password_env": {"type": "string", "description": "Name of the environment variable holding this protocol's credential — a name, not a secret. It wins while its variable is set and non-empty; unset, the session falls back to the slice's stored `password`, and with neither it carries no credential and connects anonymously — the chain never refuses (operator instruction, 2026-12-20). A `password` written while this names a variable **absent from this daemon's environment** removes the name in the same write, silently: the name would outrank the value just typed."},
                        "qos": {"type": "integer", "enum": [0, 1], "description": "0 is fire and forget, 1 waits for the PubAck — carried by every publish of **this** session. 2 is refused rather than published at 1 while claiming 2. Absent inherits `[mqtt] qos`."},
                        "keepalive_s": {"type": "integer", "minimum": 0, "maximum": 65535, "description": "This CONNECT's keepalive. A broker may cap it, and the session honours the smaller answer."},
                        "status_interval_s": {"type": "integer", "minimum": 1, "description": "How often **this session** re-publishes its retained `status`; must be > 0, because the Last Will already says this node is offline once it stops."},
                        "metrics_interval_s": {"type": "integer", "minimum": 0, "description": "How often this session publishes `metrics`; 0 is that topic off, for this protocol alone."},
                        "topic_root": {"type": "string", "description": "First level(s) of every topic this protocol publishes. Firmware's own root is `msh`, gaining a region level (`msh/<region>`) from the plan; anything else is a legal topic and warned about, because a Meshtastic app subscribes under `msh/`. Wildcards, a leading `$` and whitespace are refused."},
                        "client_id": {"type": "string", "description": "Defaults to `rustrepeater-<radio>-mt`; a fabric appends `-{radio}` per member, because two connections under one identifier evict each other (MQTT-3.1.4-2)."},
                        "encryption": {"type": "boolean", "description": "Firmware's `Send encrypted packets to MQTT`. True uplinks the as-heard ciphertext; false uplinks only frames this radio already decrypted. Both skip a frame it cannot read, because firmware's `Router` publishes only on a decode success."},
                        "gateway_id": {"type": "string", "description": "The node that received these frames — the last `2/e/` topic level and every envelope's `gateway_id`. `!f00d1a2b`, `f00d1a2b` or `0xf00d1a2b`; `\"\"` removes the override and falls back to `[device] node_id`, then to the node number an existing `[nodeinfo]` key implies. With none of the three, this protocol publishes nothing on `2/e/` and says so."}
                    }},
                    "meshcore": {"type": "object", "description": "MeshCore's broker and topics: written under `[mqtt.meshcore]`. This project's own JSON rows — there is no firmware shape to follow, so no `encryption` or `gateway_id`. Its credential chain is separate from Meshtastic's: a `password` here replaces `[mqtt]`'s for this session alone.", "properties": {
                        "url": {"type": "string", "description": "**This protocol's broker.** Same shapes and refusals as the old table-level `url`: `mqtt://host:1883`, `tcp://host:1883`, or a bare `host[:port]` normalised to the first. `\"\"` removes it and the protocol inherits `[mqtt] url` — which is why `enabled = true` needs a broker *somewhere*, not in both places."},
                        "username": {"type": "string", "description": "This protocol's broker user. `\"\"` removes it; absent inherits `[mqtt] username`. Unlike the password this is answered back."},
                        "password": {"type": "string", "writeOnly": true, "description": "This protocol's broker credential. Omitted keeps the slice's value, `\"\"` removes it, non-empty writes it. Naming it (or `password_env`) gives the session **its own credential chain**: `[mqtt]`'s pair never reaches it. Never in any answer — `new_toml` and `diff` go through the scrubber that keeps a PSK out of a channel edit."},
                        "password_env": {"type": "string", "description": "Name of the environment variable holding this protocol's credential — a name, not a secret. It wins while its variable is set and non-empty; unset, the session falls back to the slice's stored `password`, and with neither it carries no credential and connects anonymously — the chain never refuses (operator instruction, 2026-12-20). A `password` written while this names a variable **absent from this daemon's environment** removes the name in the same write, silently: the name would outrank the value just typed."},
                        "qos": {"type": "integer", "enum": [0, 1], "description": "0 is fire and forget, 1 waits for the PubAck — carried by every publish of **this** session. 2 is refused rather than published at 1 while claiming 2. Absent inherits `[mqtt] qos`."},
                        "keepalive_s": {"type": "integer", "minimum": 0, "maximum": 65535, "description": "This CONNECT's keepalive. A broker may cap it, and the session honours the smaller answer."},
                        "status_interval_s": {"type": "integer", "minimum": 1, "description": "How often **this session** re-publishes its retained `status`; must be > 0, because the Last Will already says this node is offline once it stops."},
                        "metrics_interval_s": {"type": "integer", "minimum": 0, "description": "How often this session publishes `metrics`; 0 is that topic off, for this protocol alone."},
                        "topic_root": {"type": "string", "description": "First level(s) of every topic this protocol publishes. Defaults to `rustrepeater/meshcore`, deliberately not under `msh/`."},
                        "client_id": {"type": "string", "description": "Defaults to `rustrepeater-<radio>-mc`; a fabric appends `-{radio}` per member."},
                        "corescope": {"type": "object", "description": "The CoreScope (`meshcoretomqtt`) publisher's `[mqtt.meshcore.corescope]` sub-table: a second session on this broker, with its own client id and the `meshcore/<region>/<observer_id>/` tree. No broker keys — it reuses this slice's. `enabled` is its own gate, not `[mqtt] enabled`.", "properties": {
                            "enabled": {"type": "boolean", "description": "Publish raw MeshCore frames as hex and a non-retained status. Default off."},
                            "region": {"type": "string", "description": "3–8 uppercase characters, IATA-style (`EWR`). Required when enabled."},
                            "observer_id": {"type": "string", "description": "One topic level, 1–128 chars; stable across restarts. `''` removes it and the radio name answers instead."},
                            "origin": {"type": "string", "description": "Display name, ≤128 chars. `''` removes it and the observer id answers instead."},
                            "status_interval_s": {"type": "integer", "minimum": 1, "description": "Non-retained status cadence; must be > 0. Default 60."},
                            "client_id": {"type": "string", "description": "Defaults to `rustrepeater-<radio>-corescope` plus a per-run token. `''` removes the override."}
                        }}
                    }}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "changed": {"type": "boolean"},
                    "restart_required": {"type": "boolean", "examples": [true]},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
                    "matches_running": {"type": ["boolean", "null"]},
                    "mqtt_file": {"type": "object", "description": "The table as the file now holds it, for the editor to read back. The shared table answers `url`, `username`, `qos`/`keepalive_s`/`status_interval_s`/`metrics_interval_s` and `password` as `{set, len}` — never a credential. The two protocols answer as nested objects (`meshtastic`, `meshcore`), each flat: its own `url`, tunables, `password` as `{set, len}`, `password_env`, and the `air` sub-table's `topic_root`/`client_id`."},
                    "effective": {"type": "object", "description": "What each session will do once the file is armed, derived through the publisher's own helpers **per protocol**: its `broker` (`host:port`, omitted when neither its slice nor `[mqtt]` names one), `qos`, `keepalive_s`, `status_interval_s`, `metrics_interval_s`, client id, topic root, `format`, `encryption`, the resolved `gateway` and `example_topic`. The two may name different brokers. **No credential appears anywhere in this row** — which chain a password resolves from is read from `mqtt_file`'s `password` / `password_env` per protocol.", "properties": {"meshtastic": {"type": "object"}, "meshcore": {"type": "object"}}},
                    "bus_now": {"type": "object", "description": "**Per airframe**: the run's two `BusView` rows unchanged by this write — proof the write did not touch them.", "properties": {"meshtastic": {"$ref": "#/components/schemas/BusView"}, "meshcore": {"$ref": "#/components/schemas/BusView"}}},
                    "new_toml": {"type": "string", "description": "The candidate, with every secret in it (this write's password and any neighbouring PSK) removed."},
                    "diff": {"type": "string"},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "note": {"type": "string", "description": "One short clause the run alone can state, read from the publisher's own rows: whether this run is publishing now (and to which broker — both brokers when the two protocols differ), or asked for a bus and has none, and whether the Meshtastic half still needs a gateway id. It does **not** carry `last_error` — each airframe's `bus_now` row carries that, and pasting it in here printed the same unset `password_env` twice under one green checkmark."}
                }})),
                "400": {"description": "A body that is not this shape, a request that names no key, or any value rule: a **top-level** `url`, `username`, `password`, `password_env`, `qos`, `keepalive_s`, `status_interval_s` or `metrics_interval_s` (refused by name, with the `meshtastic`/`meshcore` object it moved to), an unparseable broker URL or a TLS scheme naming the key it read, credentials in the URL, a slice `qos` outside 0/1, a `keepalive_s` or cadence out of range, a top-level `topic_root`, `client_id` or `format`, `encryption` or `gateway_id` on the MeshCore slice, a root that is empty or wildcarded, a `gateway_id` that is not a node number, `status_interval_s = 0`, enabling with no url anywhere, or a candidate `Config::validate` refuses. An unset `password_env` is deliberately **not** a refusal: the credential chain never refuses (operator instruction, 2026-12-20) — it falls through to the stored password and then to no credential. The answer carries `new_toml` and `diff` anyway — that is the text to fix — and the file is untouched.", "content": {"application/json": {"schema": error}}},
                "403": {"description": "A network peer asked for this write under `[web] key_edits = \"loopback\"` and the body carries a broker password (whichever protocol's). `ssh -L 8080:127.0.0.1:8080 host`, or set `key_edits = \"any\"` (which needs a password and says so at startup).", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write, or the file on disk no longer parses — answered before any value rule, so a stale tab does not read as the reason the file is broken", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/mc_relay",
            json!({"post": {
            "summary": "Turn MeshCore relay on or off — the one bit that lets a heard MeshCore frame leave this radio",
            "description": "`[mc_relay] enabled` decides whether a MeshCore frame the scan loop heard may be forwarded — and it is three-state: the key **absent** means relaying is on by default (dormant until a MeshCore identity resolves the stamp), `true` arms it, `false` turns it off. It is small and it is invisible when wrong: `enabled = false` returns before any relay decision is logged, so RX looks healthy (a decoded frame, a snoop row) and TX stays at zero with no refusal line. This route moves **one key**, `enabled`, and nothing else: `same_slot`, `contention`, `max_hops` and `transport_codes` stay exactly as the file states them. Because an absent table is the on-by-default state and not the off one, toggling **off** on a table-less file writes the explicit `false` — there is no \"already off\" shortcut any more. Three consequences are answered, not hidden. (a) If the body turns relay on and the file's `path_hash` is absent while a MeshCore identity is armed (`[mc_advertise]` **or** an enabled `[[identities]]` mc_advertise row — `Config::mc_advert_armed`), the route also writes `path_hash = \"auto\"` — the only stamp this node can derive — and says so in `warnings`; a file that does not arm an identity has nothing to derive from, and an explicit `true` beside an absent `path_hash` is still refused, naming both fixes — while one that already reads `path_hash = \"auto\"` is never refused for a missing identity: the run starts and the relay stays dormant until an identity is armed and carried by a slot. (b) A one-slot MeshCore plan with `same_slot = false` arms relay but has no egress slot; the answer carries a warning naming `same_slot`, because that direction is the operator's decision, not this route's. (`same_slot` itself defaults to `true` — the single-radio shape every MeshCore repeater has.) The base is the file on disk (not `api.running_text`), a file that no longer parses is refused before any value rule, and a candidate `Config::validate` refuses is a 400 that still carries `new_toml` and `diff` — the text to fix — leaving the file untouched. The write goes through the one write path (`.bak`, mode, one rename) and answers `restart_required` and `restarting`: unless staged with `restart: false` the write parks the reload, and until the loop is off and back on this run keeps relaying exactly as it did. Not gated by `[web] key_edits`: the body carries no credential or PSK, and `new_toml`/`diff` are scrubbed so the neighbouring `[channel]` key cannot leak through diff context.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "required": ["enabled"],
                "additionalProperties": false,
                "properties": {
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written — a write that moved the file is the operator asking the **run** to change, not only the file, so the reload comes as part of the write. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."},
                    "enabled": {"type": "boolean", "description": "True arms MeshCore relay on the next start; false turns it off. Unknown keys are refused, not ignored: `same_slot` and the rest are file edits."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "enabled": {"type": "boolean", "description": "Echoed, so a client that sent no action can see what the file now says."},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The config path, or null when nothing moved."},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The `.bak` the one write path kept; null with no write."},
                    "changed": {"type": "boolean", "description": "False when the saved configuration already matches: no write, no backup, no diff line."},
                    "restart_required": {"type": "boolean", "examples": [true], "description": "The scan loop arms this on its next start; a no-op is false unless the file was already ahead of the run."},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write. `true`: the scan loop sees it at the top of its next iteration, leaves through the cooperative exit a shutdown takes (state flush, MQTT good-bye) and the process re-execs itself — same PID, same ports — on the file it just wrote. `false` is three different facts: nothing changed (the file already said it), the caller passed `restart: false`, or this is a `[[radios]]` fabric run, where one process serves every radio and a re-exec would drop the other boards' scan state, so the daemon refuses and the page keeps its own restart control. `restart_required` keeps its old meaning — this run is not yet armed from the file on disk — so the two are distinct facts: `restart_required: true, restarting: true` is armed shortly, `restart_required: true, restarting: false` is still pending. When it is `true` the `note` is the single word `restarting` — a box that is already reloading must not read \"restart to apply\"."},
                    "matches_running": {"type": "boolean", "description": "Whether the file still says what the live run armed with. False is a pending restart."},
                    "mc_relay_file": {"type": "object", "description": "The `[mc_relay]` table as the file now holds it — the same shape `GET /api/config` serves, including `transport_codes` as hex pairs (empty array, never absent)."},
                    "warnings": {"type": "array", "items": {"type": "string"}, "description": "What the edit wrote besides the bit: the `path_hash = \"auto\"` repair, a one-radio plan with no egress (`same_slot = false`), or a tightened file mode from the write path."},
                    "note": {"type": "string", "description": "What happened next, in one line: a write is armed on restart; a no-op needs none."},
                    "new_toml": {"type": "string", "description": "The candidate with every secret the document holds removed."},
                    "diff": {"type": "string", "description": "Unified diff against the file on disk, scrubbed the same way."}
                }})),
                "400": {"description": "The body is not `{\"enabled\": bool}`, or the candidate `Config::validate` refuses — most often `enabled = true` with no resolvable `path_hash` and no enabled `[mc_advertise]` to derive one from. The answer carries `new_toml` and `diff` anyway and leaves the file untouched.", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write, or the file on disk no longer parses — answered before any value rule", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/mc_path_size",
            json!({"post": {
            "summary": "Choose the flood-path hash size this node declares when it originates a MeshCore flood",
            "description": "`[mc_relay] path_hash_size` is the originator's choice — the companion's `hash_mode` + 1. A fresh flood writes the size in its `path_len` byte with zero entries, and every relay behind it preserves the declaration and stamps that many bytes (`Mesh::routeRecvPacket` reads `getPathHashSize()` off the frame). It governs only what this node originates — adverts and `/tx` group texts; relaying a heard flood always keeps the size its originator declared. The default is 3 bytes, the least ambiguous size firmware accepts (1..=3): three bytes names a relay by three pubkey bytes instead of one, at two extra bytes of air per hop and a 21-hop ceiling instead of 63 under `MAX_PATH_SIZE`. This route moves **one key**, `path_hash_size`, and nothing else: `enabled`, `path_hash`, `same_slot` and `transport_codes` stay exactly as the file states them. An absent `[mc_relay]` table is created, because the default the file inherits (3) must still be able to name a different one. The base is the file on disk (not `api.running_text`), a file that no longer parses is refused before any value rule, a candidate `Config::validate` refuses is a 400 that still carries `new_toml` and `diff`, and a no-op write moves no byte and keeps no backup. The write goes through the one write path and answers `restart_required` and `restarting`: unless staged with `restart: false` the write parks the cooperative reload, and until the loop is off and back on this run keeps originating exactly as it did. Not gated by `[web] key_edits`: the body carries no credential, and `new_toml`/`diff` are scrubbed.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "required": ["path_hash_size"],
                "additionalProperties": false,
                "properties": {
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."},
                    "path_hash_size": {"type": "integer", "enum": [1, 2, 3], "description": "Bytes per flood-path entry this node declares when it originates a flood. Unknown values are refused, not ignored; the same numbers the file takes."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "path_hash_size": {"type": "integer", "enum": [1, 2, 3], "description": "Echoed, so a client that sent no action can see what the file now says."},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The config path, or null when nothing moved."},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The `.bak` the one write path kept; null with no write."},
                    "changed": {"type": "boolean", "description": "False when the saved configuration already matches: no write, no backup, no diff line."},
                    "restart_required": {"type": "boolean", "examples": [true], "description": "The scan loop arms this on its next start; a no-op is false unless the file was already ahead of the run."},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write — the same cooperative exit a shutdown takes, same PID, re-exec on the file it just wrote. `false` is three different facts: nothing changed, the caller passed `restart: false`, or this is a `[[radios]]` fabric run."},
                    "matches_running": {"type": "boolean", "description": "Whether the file still says what the live run armed with. False is a pending restart."},
                    "mc_relay": {"type": "object", "description": "The `[mc_relay]` table as the file now holds it — the same shape `GET /api/config` serves."},
                    "warnings": {"type": "array", "items": {"type": "string"}, "description": "What the write carried besides the key, or a tightened file mode from the write path."},
                    "note": {"type": "string", "description": "What happened next, in one line: a write is armed on restart; a no-op needs none."},
                    "new_toml": {"type": "string", "description": "The candidate with every secret the document holds removed."},
                    "diff": {"type": "string", "description": "Unified diff against the file on disk, scrubbed the same way."}
                }})),
                "400": {"description": "The body is not `{\"path_hash_size\": 1|2|3}`, or the candidate `Config::validate` refuses. The answer carries `new_toml` and `diff` anyway and leaves the file untouched.", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write, or the file on disk no longer parses — answered before any value rule", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/relay",
            json!({"post": {
            "summary": "Choose the receive mechanism: CAD probing (the default) or time-sliced dwell",
            "description": "`[relay] scan` decides how a multi-slot plan listens. `\"cad\"` — the default, and yayrf's shape — gives every slot a short CAD probe per cycle and arms RX only on a detection, so a frame that starts anywhere is caught; the planner sizes the probes so the whole cycle fits inside the shortest preamble, and the answer carries that plan. `\"dwell\"` is the older mechanism, kept as an explicit opt-in: it time-slices continuous RX across the plan, whose coverage is `dwell − airtime` over the whole cycle — structurally blind for most of each cycle. A single-slot plan is unaffected by either: one air needs no switching, so the radio is simply received on it continuously. This route moves **one key**, `scan`, and nothing else: `role`, `lbt`, `rx_timeout_s`, `wake_slot` and the slot plan (including a slot's `dwell_ms`) stay exactly as the file states them. An absent `[relay]` table is created, because the default the file inherits is now `\"cad\"` and a file that never named the key must still be able to name it. A CAD plan whose cycle does not fit the shortest preamble is answered as a `warnings` line, not a refusal: it is a legal plan, and the operator may be probing one air they know is quiet. The base is the file on disk (not `api.running_text`), a file that no longer parses is refused before any value rule, a candidate `Config::validate` refuses is a 400 that still carries `new_toml` and `diff`, and a no-op write moves no byte and keeps no backup. The write goes through the one write path and answers `restart_required` and `restarting`: unless staged with `restart: false` the write parks the cooperative reload, and until the loop is off and back on this run keeps scanning exactly as it did. Not gated by `[web] key_edits`: the body carries no credential, and `new_toml`/`diff` are scrubbed.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "required": ["scan"],
                "additionalProperties": false,
                "properties": {
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."},
                    "scan": {"type": "string", "enum": ["cad", "dwell"], "description": "The receive mechanism. Unknown values are refused, not ignored; the same strings the file takes."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "scan": {"type": "string", "enum": ["cad", "dwell"], "description": "Echoed, so a client that sent no action can see what the file now says."},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The config path, or null when nothing moved."},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The `.bak` the one write path kept; null with no write."},
                    "changed": {"type": "boolean", "description": "False when the saved configuration already matches: no write, no backup, no diff line."},
                    "restart_required": {"type": "boolean", "examples": [true], "description": "The scan loop arms this on its next start; a no-op is false unless the file was already ahead of the run."},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write — the same cooperative exit a shutdown takes, same PID, re-exec on the file it just wrote. `false` is three different facts: nothing changed, the caller passed `restart: false`, or this is a `[[radios]]` fabric run."},
                    "matches_running": {"type": "boolean", "description": "Whether the file still says what the live run armed with. False is a pending restart."},
                    "cad": {"type": "object", "description": "The CAD planner's answer for this plan — symbols per slot, cycle, shortest preamble, whether the cycle fits, and the report string the banner prints. The same shape `GET /api/config` serves."},
                    "warnings": {"type": "array", "items": {"type": "string"}, "description": "What the edit wrote besides the key: a CAD cycle that does not fit the shortest preamble, or a tightened file mode from the write path."},
                    "note": {"type": "string", "description": "What happened next, in one line: a write is armed on restart; a no-op needs none."},
                    "new_toml": {"type": "string", "description": "The candidate with every secret the document holds removed."},
                    "diff": {"type": "string", "description": "Unified diff against the file on disk, scrubbed the same way."}
                }})),
                "400": {"description": "The body is not `{\"scan\": \"cad\"|\"dwell\"}`, or the candidate `Config::validate` refuses. The answer carries `new_toml` and `diff` anyway and leaves the file untouched.", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write, or the file on disk no longer parses — answered before any value rule", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/radio",
            json!({"post": {
            "summary": "Blink the MeshToad's green LED once per received packet (CH341 only)",
            "description": "`[radio] rx_led_pulse_ms` dips `RXEN` low for that many milliseconds after each RX-Done, so the board's green LED — gated by `RXEN` through Q1, with no LED pin of its own — blinks per packet instead of staying lit for as long as the radio sits in RX. `0` (the default) leaves it a plain \"in RX\" lamp. The pulse exists only on the CH341 backend: `Config::validate` refuses a non-zero value on `spidev` or `sim`, so a candidate for such a file is a 400 that still carries `new_toml` and `diff`. This route moves **one key**, `rx_led_pulse_ms`, in `[radio]` — the primary radio; a `[[radios]]` member's own copy is a hand edit. The base is the file on disk (not `api.running_text`), a file that no longer parses is refused before any value rule, and a no-op write moves no byte and keeps no backup. The write goes through the one write path and answers `restart_required` and `restarting`: unless staged with `restart: false` the write parks the cooperative reload, and until the loop is off and back on this run keeps scanning exactly as it did. Not gated by `[web] key_edits`: the body carries no credential, and `new_toml`/`diff` are scrubbed.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "required": ["rx_led_pulse_ms"],
                "additionalProperties": false,
                "properties": {
                    "restart": {"type": "boolean", "default": true, "description": "Absent means: reload the run with what was just written. `false` writes the file and leaves the run alone, for a caller staging several writes behind one reload."},
                    "rx_led_pulse_ms": {"type": "integer", "minimum": 0, "maximum": 1000, "description": "Pulse width in milliseconds. `0` turns the blink off; above 1000 is refused — a dip that long disconnects the FEM for a whole frame."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "rx_led_pulse_ms": {"type": "integer", "description": "Echoed, so a client that sent no action can see what the file now says."},
                    "radio": {"type": "object", "description": "The `[radio]` table as the file now holds it — backend, pulse width, and whether the backend has an `RXEN` to dip."},
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The config path, or null when nothing moved."},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}], "description": "The `.bak` the one write path kept; null with no write."},
                    "changed": {"type": "boolean", "description": "False when the saved configuration already matches: no write, no backup, no diff line."},
                    "restart_required": {"type": "boolean", "examples": [true], "description": "The scan loop arms this on its next start; a no-op is false unless the file was already ahead of the run."},
                    "restarting": {"type": "boolean", "description": "Whether a reload is parked because of this write — the same cooperative exit a shutdown takes, same PID, re-exec on the file it just wrote. `false` is three different facts: nothing changed, the caller passed `restart: false`, or this is a `[[radios]]` fabric run."},
                    "matches_running": {"type": "boolean", "description": "Whether the file still says what the live run armed with. False is a pending restart."},
                    "warnings": {"type": "array", "items": {"type": "string"}, "description": "What the write carried besides the key, or a tightened file mode from the write path."},
                    "note": {"type": "string", "description": "What happened next, in one line: a write is armed on restart; a no-op needs none."},
                    "new_toml": {"type": "string", "description": "The candidate with every secret the document holds removed."},
                    "diff": {"type": "string", "description": "Unified diff against the file on disk, scrubbed the same way."}
                }})),
                "400": {"description": "The body is not `{\"rx_led_pulse_ms\": 0..=1000}`, or the candidate `Config::validate` refuses (including a non-CH341 backend). The answer carries `new_toml` and `diff` anyway and leaves the file untouched.", "content": {"application/json": {"schema": error}}},
                "409": {"description": "This run has no config file to write, or the file on disk no longer parses — answered before any value rule", "content": {"application/json": {"schema": error}}}
            }}}),
        ),
        (
            "/api/config/password",
            json!({"post": {
            "summary": "Change the admin password, and arm it in the running listener",
            "description": "The credential this API is gated by is itself the subject, which is why this route is shaped differently from every other write here. **`current` must hold the password in use now** whenever one exists: a header that got the request in proves the caller held the old password at some point, and a hijacked session must not be able to take the daemon over quietly — so the body confirms it. A daemon with no password yet refuses a `current` rather than ignoring one, and its first write is the one that creates the credential. The Argon2id hash goes into `[web] admin_password_hash` through the same single write path every other writer uses (`.bak`, tightened mode, one rename) and the same `set_admin_hash` `rustrepeater passwd` uses, so the two are indistinguishable in the file; a file holding a cleartext `admin_password` has it removed, because `Config::validate` refuses a file stating both. **`restart_required` is `false`**: the credential belongs to the listener, so the live gate moves too — hash, validate the candidate, write, swap, the only order in which file and listener can agree. It is also the one config write that takes no `restart` field and answers no `restarting`: there is nothing for a reload to arm, because the swap happens in this same request. `matches_running` keeps its usual meaning (file vs the text this run loaded) and so is `false` after a real write, which the `note` says rather than leaving to read as a bug. Neither the password nor its hash appears in any answer: the diff's line lands on a key the scrubber already classifies as secret.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "required": ["password"],
                "properties": {
                    "current": {"type": "string", "writeOnly": true, "description": "The password in use now. Required when the daemon has one; refused as a mistake when it has none."},
                    "password": {"type": "string", "writeOnly": true, "minLength": 6, "description": "The new password, trimmed. Six characters is the floor because this is the human path; `rustrepeater passwd` has no floor, because that one is scripted."}
                }
            }}}},
            "responses": {
                "200": ok(json!({"type": "object", "properties": {
                    "written": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "backup": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "changed": {"type": "boolean", "description": "False when the file already held this exact password: no write, no `.bak`, no diff."},
                    "password_set": {"type": "boolean", "description": "True in both paths: after this response the daemon's credential is the password just offered."},
                    "now_enforced": {"type": "boolean", "description": "True: the running listener checks it, with no restart."},
                    "restart_required": {"type": "boolean", "examples": [false]},
                    "matches_running": {"type": ["boolean", "null"], "description": "File vs the text this run loaded, unchanged in meaning from every other writer — so `false` after a real write, with the password itself already live."},
                    "new_toml": {"type": "string", "description": "The candidate with every secret in it replaced, this write's hash included."},
                    "diff": {"type": "string"},
                    "warnings": {"type": "array", "items": {"type": "string"}, "description": "The tightened file mode and the cleartext line removed."},
                    "note": {"type": "string"}
                }})),
                "400": {"description": "A body that is not this shape, an unknown field (`new_password` would otherwise read as a change that happened), a password under six characters, a `current` offered to a daemon that has no password to confirm, or a candidate the config validator refuses — which still carries `new_toml` and `diff`, the text to fix, with the file untouched.", "content": {"application/json": {"schema": error}}},
                "401": {"description": "The caller's credential was refused at the gate, or `current` is missing or is not the password in use. Neither wrote anything.", "content": {"application/json": {"schema": unauthorized}}},
                "409": {"description": "This run has no config file to write (a fabric's derived config), or the file on disk no longer parses — answered before any value rule, so a stale tab does not read as the reason the file is broken — or `[web]` is not a table this route will rewrite.", "content": {"application/json": {"schema": error}}}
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
                    "kind": {"type": "string", "enum": ["text", "position", "nodeinfo", "routing", "telemetry", "traceroute", "waypoint", "admin", "packet", "advert", "frame"], "description": "The semantic bucket the port/frame belongs to — not 'any decoded packet is text'"},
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
                    "packet": {"type": "string", "description": "Firmware's exact type label: a Meshtastic PortNum enum name (`TEXT_MESSAGE_APP`, `POSITION_APP`, …) or a MeshCore frame type (`GRP_TXT`, `ADVERT`, …). Absent when the frame could not be decoded far enough to know."},
                    "preview": {"type": "string", "description": "One-line human-readable content. Never binary or lossy payload bytes: coordinates for a position, a name for a nodeinfo, or an explicit 'payload not decoded by this daemon'."},
                    "text": {"type": "string", "description": "The real plaintext, only where the payload is text (a text port, or a MeshCore group text whose MAC verified); never a lossy rendering of a binary payload"},
                    "name": {"type": "string", "description": "MeshCore advert's claimed name, or a Meshtastic NODEINFO_APP long name: a claim, not a verified identity"},
                    "path": {"type": "string", "description": "MeshCore flood path as hex"},
                    "mc_dest_hash": {"type": "integer", "description": "MeshCore unicast only (`REQ`/`RESPONSE`/`TXT_MSG`/`PATH`): the destination hash at `payload[0]`, in the clear ahead of the MAC and encrypted data. A **hash**, not a node id — a node's is the leading byte(s) of its public key, so naming it needs that node's identity, which a listener with no pairing does not hold. Absent for every other frame type"},
                    "mc_src_hash": {"type": "integer", "description": "The sender hash at `payload[1]` of the same four MeshCore frame types; same caveat as `mc_dest_hash`"},
                    "mc_framing": {
                        "type": "object",
                        "description": "Audit gap 13: the cleartext header of the MeshCore types this daemon frames but does not open — `ACK` (the CRC it confirms), `MULTIPART` (packed remaining/inner nibbles, plus the CRC of a sub-typed ACK), `CONTROL` (sub-type and whether the high bit asks for release), `TRACE` (tag, auth code, path size, level count) and `GRP_DATA` (channel byte and sealed length) — or `too_short` when the payload is shorter than its own type's header. These are the fields `Mesh::onRecvPacket` reads **before** a secret is touched (`mc:src/Mesh.cpp:116-330`), so they are public air: nothing here opens a ciphertext. Absent for every other type, and absent when the payload is too short for one",
                        "properties": {
                            "type": {"enum": ["ack", "multipart", "control", "trace", "group_data", "too_short"]},
                        },
                        "required": ["type"],
                    },
                    "hops": {"type": "integer", "description": "MeshCore: flood-path hop count. Meshtastic: the header's remaining `hop_limit`."},
                    "hop_start": {"type": "integer", "description": "Meshtastic only: the header's `hop_start`, the limit the frame began with. `hops` counts down and this does not, so `hop_start - hops` is how many relays it has crossed"},
                    "route": {"type": "string", "description": "MeshCore route flags"},
                    "rssi": {"type": "integer", "description": "dBm"},
                    "snr": {"type": "number", "description": "dB"}
                },
                "required": ["seq", "ts", "protocol", "slot", "kind", "decoded", "dup", "tried_default", "len"]
            },
            "PhyFailureView": {
                "type": "object",
                "description": "One LoRa PHY failure. Raw/header/payload hex is captured bytes, never plaintext; optional addresses are unverified header reads. `from_known`/`to_known` only say that the address matched a current neighbour row.",
                "properties": {
                    "seq": {"type": "integer"},
                    "ts": {"type": "integer"},
                    "protocol": {"type": "string", "description": "The slot's protocol label; unknown labels are retained rather than discarded"},
                    "slot": {"type": "string"},
                    "kind": {"type": "string", "enum": ["crc", "header"]},
                    "irq": {"type": "integer"},
                    "len": {"type": "integer", "description": "Buffer-status payload length; may differ from the bytes actually read"},
                    "offset": {"type": "integer"},
                    "rssi": {"type": ["integer", "null"]},
                    "snr": {"type": ["number", "null"]},
                    "from": {"type": ["string", "null"]},
                    "to": {"type": ["string", "null"]},
                    "id": {"type": ["string", "null"]},
                    "hop_limit": {"type": ["integer", "null"]},
                    "hop_start": {"type": ["integer", "null"]},
                    "channel_hash": {"type": ["integer", "null"]},
                    "packet": {"type": ["string", "null"]},
                    "path": {"type": ["string", "null"]},
                    "hops": {"type": ["integer", "null"]},
                    "mc_dest_hash": {"type": ["integer", "null"]},
                    "mc_src_hash": {"type": ["integer", "null"]},
                    "read_error": {"type": ["string", "null"]},
                    "raw_hex": {"type": ["string", "null"], "description": "All bytes actually read from the FIFO"},
                    "header_hex": {"type": ["string", "null"], "description": "Present only when protocol framing parsed"},
                    "payload_hex": {"type": ["string", "null"], "description": "Bytes after that framing; not decrypted"},
                    "from_known": {"type": "boolean"},
                    "to_known": {"type": "boolean"},
                    "from_name": {"type": ["string", "null"]},
                    "to_name": {"type": ["string", "null"]},
                    "summary": {"type": "string"},
                    "caveats": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["seq", "ts", "protocol", "slot", "kind", "irq", "len", "offset", "from_known", "to_known", "summary", "caveats"]
            },
            "PhySourceTally": {
                "type": "object",
                "description": "One header source's tally across the retained ring. `from` is an unverified read; `name` is a neighbour-table claim. Senderless failures are counted in `unsourced`, never attributed.",
                "properties": {
                    "from": {"type": "string", "description": "The header's `from`, uppercase hex"},
                    "count": {"type": "integer"},
                    "crc": {"type": "integer"},
                    "header": {"type": "integer"},
                    "last_seq": {"type": "integer", "description": "The newest ring seq carrying this source"},
                    "known": {"type": "boolean"},
                    "name": {"type": "string"}
                },
                "required": ["from", "count", "crc", "header", "last_seq", "known"]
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
                    "crc": {"type": "integer", "description": "Total LoRa PHY failures (CRC or header), counted by the PHY, never decoded"},
                    "hdr": {"type": "integer", "description": "Header-only subset of `crc`; CRC-only/combined is `crc - hdr`"},
                    "duty_ms": {"type": "integer", "description": "Transmit duty charged"},
                    "neighbours": {"type": "integer", "description": "Gauge: nodes known at the end of the minute"},
                    "slots": {"type": "array", "items": {"$ref": "#/components/schemas/SlotMinute"},
                        "description": "Per-slot RX/TX in plan order, plus the channel-condition columns from `/api/noise` where the condition rings reach back that far"},
                    "condition": {"type": "object", "description": "What the per-slot `noise_dbm` / `median_gap_ms` / `busy_pct` / `channel_util_pct` / `tx_util_pct` columns can and cannot answer: the rings behind them are ~15 minutes of per-second rows against this endpoint's 12 hours of buckets, so older minutes carry `null` — a `null` is the daemon saying it does not know, not that the floor was 0 dBm or the air was idle.", "properties": {
                        "oldest_epoch": {"type": ["integer", "null"]},
                        "caveats": {"type": "array", "items": {"type": "string"}}
                    }}
                },
                "required": ["minute"]
            },
            "SlotMinute": {
                "type": "object",
                "description": "One slot's contribution to a minute. The condition columns are `null` when the rings do not reach back or nothing plausible was measured — never 0. `cad_false_hits` / `cad_false_pre` / `cad_late` are minute **sums of per-second counter rows** — deltas of a counter, never gauges — and are `null` when the minute holds no CAD observation, which a dwell run never does.",
                "properties": {
                    "name": {"type": "string"},
                    "rx": {"type": "integer", "description": "Every hearing the PHY reported, CRC failures included"},
                    "tx": {"type": "integer"},
                    "noise_dbm": {"type": ["integer", "null"], "description": "Median `GetRssiInst` floor in that minute"},
                    "median_gap_ms": {"type": ["integer", "null"], "description": "Median gap between frames this slot heard"},
                    "busy_pct": {"type": ["number", "null"], "description": "Air busy fraction on the same basis as `/api/noise`'s `usage.busy_pct`; a lower bound under a dwell scan"},
                    "channel_util_pct": {"type": ["number", "null"], "description": "Meshtastic-style window occupancy for the minute: heard-frame airtime plus this radio's TX airtime over the minute, under either scan basis. `null` when no RX watch, heard airtime, or TX airtime was recorded; probes alone do not measure it."},
                    "channel_util_lower_bound": {"type": ["boolean", "null"], "description": "Whether `channel_util_pct` is marked as a floor: true for a measured CAD minute, including a zero-probe fallback, and for a dwell minute with more than one 1-second bucket unaccounted for. False only suppresses that bookkeeping marker; null means unmeasured."},
                    "tx_util_pct": {"type": ["number", "null"], "description": "This radio's own TX airtime / the minute. Meshtastic's `airUtilTX` is the same arithmetic over one hour."},
                    "cad_false_hits": {"type": ["integer", "null"], "description": "Minute sum of CAD detections whose probe window closed with no header"},
                    "cad_false_pre": {"type": ["integer", "null"], "description": "Minute sum of those false hits whose PREAMBLE_DETECTED bit was latched"},
                    "cad_late": {"type": ["integer", "null"], "description": "Minute sum of CAD commands that never produced CAD_DONE within budget — not probes, and no verdict about the air"}
                }
            },
            "ConditionSlot": {
                "type": "object",
                "description": "One slot's three channel-condition blocks. Identity first, then the blocks; each block carries its own `source` or `basis` and its own `caveats`, because the three are measured differently.",
                "properties": {
                    "slot": {"type": "string"},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "freq_hz": {"type": "integer"},
                    "noise": {"$ref": "#/components/schemas/NoiseBlock"},
                    "cadence": {"$ref": "#/components/schemas/CadenceBlock"},
                    "usage": {"$ref": "#/components/schemas/UsageBlock"}
                }
            },
            "NoiseBlock": {
                "type": "object",
                "description": "The background floor. `source` is the field that makes the rest readable: `rssi_inst` measures the idle air, `heard_frames` only bounds it, `unavailable` is neither. An unmeasured level is **absent**, never 0 dBm.",
                "properties": {
                    "source": {"type": "string", "enum": ["rssi_inst", "heard_frames", "unavailable"]},
                    "now_dbm": {"type": ["integer", "null"], "description": "`rssi_inst` only: the most recent read. A distribution has no \"now\"."},
                    "floor_dbm": {"type": ["integer", "null"], "description": "Median of the reads, or the 10th percentile of heard-frame RSSI under `heard_frames`"},
                    "min_dbm": {"type": ["integer", "null"]},
                    "max_dbm": {"type": ["integer", "null"]},
                    "samples": {"type": "integer", "description": "How many readings are behind the numbers above"},
                    "last_sample_epoch": {"type": ["integer", "null"]},
                    "hist": {"type": "array", "items": {"type": "object", "properties": {"dbm": {"type": "integer", "description": "Bucket's lower edge"}, "n": {"type": "integer"}}}, "description": "All 16 buckets on the same 4 dB / -124 dBm grid as `signal.rssi_hist`, zeros included, so a page can put the floor and the packet levels on one axis"},
                    "thermal_floor_dbm": {"type": "number", "description": "Arithmetic, not a measurement: `-174 dBm/Hz + 10*log10(bw_hz)`. Excludes the receiver's noise figure, and no noise figure is published anywhere in this API because none is measured."},
                    "margin_db": {"type": ["number", "null"], "description": "`floor_dbm - thermal_floor_dbm`: an upper bound on how much of the floor is this radio and its environment"},
                    "caveats": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["source", "samples", "hist", "thermal_floor_dbm", "caveats"]
            },
            "CadenceBlock": {
                "type": "object",
                "description": "The interval between frames this slot heard — not between frames that were on the air. Under a `dwell` plan the distribution is partly our own scan cycle, which the caveats say with the watched percentage in the window.",
                "properties": {
                    "frames": {"type": "integer", "description": "Frames heard in the window, CRC failures included (the same count `MetricBucket::frames` splits)"},
                    "last_gap_ms": {"type": ["integer", "null"]},
                    "median_gap_ms": {"type": ["integer", "null"], "description": "Over the bounded recent window, not since-start"},
                    "mean_gap_ms": {"type": ["integer", "null"]},
                    "max_gap_ms": {"type": ["integer", "null"]},
                    "gap_hist": {"type": "array", "items": {"type": "object", "properties": {"bucket": {"type": "string"}, "n": {"type": "integer"}}}, "description": "Named buckets in order, zeros included"},
                    "caveats": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["frames", "gap_hist", "caveats"]
            },
            "UsageBlock": {
                "type": "object",
                "description": "How much of the window was busy: `busy_pct` is heard airtime / listening time, while `channel_util_pct` follows Meshtastic's arithmetic — heard-frame airtime plus this radio's TX airtime over the requested window, the same sum under either scan basis; `lower_bound` is null when unmeasured, true for measured CAD rows, and a floor for dwell gaps beyond the edge tolerance. The false-alarm columns grade the probes: `cad_false_hits` are detections whose probe window closed with no header, `cad_false_pre` the subset whose `PREAMBLE_DETECTED` bit was latched, and `cad_late` the CAD commands that never confirmed — not probes, and excluded from both fractions' denominators. Absent values are unmeasured, never 0.",
                "properties": {
                    "basis": {"type": "string", "enum": ["heard_frames", "cad"]},
                    "busy_pct": {"type": ["number", "null"], "description": "Heard airtime / listening time (or the CAD probe fraction). Absent when nothing was watched in the window — 0 % and \"unmeasured\" are different answers"},
                    "occupied_ms": {"type": "integer", "description": "Sum of heard-frame airtimes (the same airtime the duty budget charges)"},
                    "tx_ms": {"type": "integer", "description": "This radio's own TX airtime on this slot in the window"},
                    "channel_util_pct": {"type": ["number", "null"], "description": "Meshtastic-style window occupancy: (heard airtime + this radio's TX airtime) / the window, under either scan basis. Null when no RX watch, heard airtime, or TX airtime was recorded; probes alone do not measure it."},
                    "tx_util_pct": {"type": ["number", "null"], "description": "This radio's own TX airtime / the window. Meshtastic's `airUtilTX` is the same arithmetic over one hour."},
                    "lower_bound": {"type": ["boolean", "null"], "description": "True for a measured `cad` row and for a dwell row with more than one 1-second bucket unaccounted for. `false` only suppresses that bookkeeping marker; `null` means utilization is unmeasured."},
                    "listened_ms": {"type": "integer", "description": "Time this slot was being watched: RX-armed under a dwell scan, CAD-probing under a CAD one"},
                    "cad_probes": {"type": ["integer", "null"], "description": "`cad` basis only"},
                    "cad_busy": {"type": ["integer", "null"], "description": "`cad` basis only: probes that found a preamble"},
                    "cad_false_hits": {"type": ["integer", "null"], "description": "`cad` basis only: detections whose probe window closed with no header. A measured zero is a fact; the field is absent when there were no probes to grade"},
                    "cad_false_pre": {"type": ["integer", "null"], "description": "`cad` basis only: the subset of `cad_false_hits` whose PREAMBLE_DETECTED bit was latched — noise that stopped the chip's RX timer without becoming a header"},
                    "cad_late": {"type": ["integer", "null"], "description": "`cad` basis only: CAD commands that never produced CAD_DONE within the visit's budget. Not a probe and not a false alarm — no verdict — and excluded from both fractions' denominators"},
                    "false_pct": {"type": ["number", "null"], "description": "`cad_false_hits / cad_probes * 100`, to two decimals; the caveat names the denominator"},
                    "caveats": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["basis", "occupied_ms", "tx_ms", "lower_bound", "listened_ms", "caveats"]
            },
            "Identity": {
                "type": "object",
                "description": "Which identities this run broadcasts, and what it has sent. `armed` is the running answer — false in a monitor run and on a fabric member whose slots belong to another board — so it is not the same statement as the `[nodeinfo]`/`[mc_advertise]` table in `/api/config`, which is what the **file** holds for after a restart. The node id and public key are read from the key file: the engine reports them here for the armed run, and the `identities` entity rows on `/api/config/effective` carry them read-only whenever the key file exists (a GET never creates one).",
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
            "BusView": {
                "type": "object",
                "description": "What **one airframe's** MQTT publisher session has said about **its own connection**, pushed by that session's thread at each change it actually observes. The bus is per airframe — one `[mqtt]` table, two sessions, two trees — so `/api/status` and `bus_now` each answer one of these per airframe. `[mqtt]` in `/api/config` is the file; this is the socket. `publishes` is a count of PUBLISHes the broker's socket accepted, not of decisions to publish, and not of what the broker forwarded to anyone else. No password and no `password_env` value can appear here: `broker` is the host and port the config already carries, `client_id` is what every CONNECT on this bus already says, and `last_error` is built from connect and CONNACK refusals that name the return code rather than the credentials.",
                "properties": {
                    "configured": {"type": "boolean", "description": "This run asked for a bus (`[mqtt] enabled` with a URL)"},
                    "connected": {"type": "boolean", "description": "A CONNACK was accepted and the socket has not been reported closed"},
                    "broker": {"type": ["string", "null"], "description": "`host:port` this publisher is writing to"},
                    "client_id": {"type": ["string", "null"]},
                    "topic_root": {"type": ["string", "null"], "description": "Includes the per-radio level a fabric inserts"},
                    "qos": {"type": "integer", "enum": [0, 1]},
                    "plaintext": {"type": "boolean", "description": "Whether decoded message text goes on this session's rows — the one field here that changes what leaves the building. True only for the MeshCore (JSON) session: the firmware envelope has no field for decoded text."},
                    "format": {"type": ["string", "null"], "description": "Which payload shape **this session** writes: `firmware` is Meshtastic's own contract — a binary protobuf `ServiceEnvelope` on `<root>/2/e/<channel>/<gateway>` — and `json` is this project's own rows. The shape follows the airframe, so the Meshtastic row is always `firmware` and the MeshCore row always `json`. **Absent when no `[mqtt]` table asked for a bus at all**, so a run that publishes nothing cannot look like one that merely chose a format."},
                    "encryption": {"type": ["string", "boolean", "null"], "description": "Firmware's `Send encrypted packets to MQTT`: true uplinks heard ciphertext as `mp_encrypted`, false uplinks only frames this radio already decrypted as `mp_decoded`. A frame neither key opens publishes nothing either way and is counted as a skip. **Meshtastic row only** — the JSON rows have no such switch. Same absent rule as `format`."},
                    "gateway": {"type": ["string", "null"], "description": "The node id every `ServiceEnvelope` carries and every `2/e/` topic ends with, resolved from `[mqtt.meshtastic] gateway_id`, then `[device] node_id`, then the number an existing `[nodeinfo]` key implies. `null` on the **Meshtastic** row means no gateway exists, so no heard frame goes up — said, not hidden. Absent on the MeshCore row: its rows hang under the session's own root and carry no gateway level."},
                    "since_epoch": {"type": ["integer", "null"], "description": "Absolute Unix seconds of the current connection; subtract `now` for an uptime"},
                    "publishes": {"type": "integer"},
                    "note": {"type": ["string", "null"], "description": "Why nothing is publishing, in the run's own words, when nothing is"},
                    "last_error": {"type": ["string", "null"], "description": "The last connect or CONNACK failure, kept **through** a reconnect so a broker that flapped overnight is still visible in the morning"},
                    "skipped": {"type": ["object", "null"], "description": "Frames this run's `format` could not uplink, by reason: `meshcore`, `no_gateway_id`, `no_channel_name`, `no_ciphertext`, `not_decrypted`, `ring_wrap`. Only the publisher decides that a frame has no place in the shape it armed with, so only it counts them — and a `2/e/` tree that stays empty is otherwise indistinguishable from a quiet band. Sparse on purpose: a reason that has not happened is absent, not a zero that would read as a claim about what was scanned. Absent for a run that never started a publisher thread.", "additionalProperties": {"type": "integer"}}
                }
            },
            "RadioLink": {
                "type": "object",
                "description": "What the scan loop last observed about the **transport** — the USB adapter (or simulated board) behind the radio — pushed at each transition it actually observes (up → lost → reconnected), never inferred by a reader. The rule it exists for: a daemon whose adapter was unplugged must not look *connected*. `last_error` is kept **through** a successful reconnect, so a board that flapped overnight is still visible in the morning — the same rule `BusView::last_error` follows.",
                "properties": {
                    "state": {"type": "string", "enum": ["up", "lost"], "description": "`up` — the last bus call answered. `lost` — the adapter is gone and the loop has stopped touching the chip."},
                    "since_epoch": {"type": "integer", "description": "Absolute Unix seconds the current state began"},
                    "last_error": {"type": ["string", "null"], "description": "Why the link went down, when it is down: the transport error's own words (a libusb `NoDevice`, a pulled sim board)"},
                    "reconnect_attempts": {"type": "integer", "description": "Reconnects tried and failed since the link was lost; `0` while the link is up"},
                    "note": {"type": ["string", "null"], "description": "What the loop is doing about it, in words — empty while up. A page reads this instead of inventing a retry policy."}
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
                    "lon": {"type": ["number", "null"]},
                    "node": {"type": "string", "description": "Hex node id, without the `mt:`/`mc:` key prefix"},
                    "direct": {"type": "boolean", "description": "`hops == 0`: this antenna heard its last frame with no relay in front of it"},
                    "short_name": {"type": ["string", "null"], "description": "Meshtastic `User.short_name`; MeshCore publishes none"},
                    "first_seen": {"type": ["integer", "null"], "description": "0 means the row came from a state file written before the field existed, not 1970"},
                    "name_source": {"type": ["string", "null"], "enum": ["mt-nodeinfo", "mc-advert", null], "description": "Which packet said the name; absent for a row we have only ever heard a header from"},
                    "name_packet": {"type": ["object", "null"], "description": "A `PacketRef`: the packet the name arrived in, or null when this run no longer holds it (the snoop ring is 5000 frames and is not persisted)"},
                    "last_packet": {"type": ["object", "null"], "description": "A `PacketRef`: the last frame heard from this node, when the ring still holds it"},
                    "direct_heard": {"type": "integer", "description": "`heard == direct_heard + relayed_heard + hops_unknown_heard` for hearings this build counted; the third term is why `relayed` is counted and not subtracted"},
                    "relayed_heard": {"type": "integer"},
                    "hops_unknown_heard": {"type": "integer", "description": "Frames whose hop pair made no sense (a header that cannot be read is neither direct nor relayed)"},
                    "infrastructure": {"type": "boolean", "description": "The node describes itself as a repeater/router — a claim, and the first tie-break a candidate ranking applies"},
                    "hw_model": {"type": ["integer", "null"], "description": "`User.hw_model`, as published"},
                    "mt_role": {"type": ["integer", "null"], "description": "`DeviceConfig.Role`, as published"},
                    "via": {"type": "array", "items": {"type": "integer"}, "description": "Relay/path bytes seen in front of this node, in the order first seen"},
                    "advert_ts": {"type": ["integer", "null"], "description": "Newest MeshCore advert timestamp seen from this node (peers drop a re-advert that is not strictly newer)"}
                }
            },
            "PacketRef": {
                "type": "object",
                "description": "A snoop row this run can still produce. Never a payload: the bytes come from `/api/snoop/packet/{seq}`.",
                "properties": {
                    "seq": {"type": "integer", "description": "The cursor `/api/snoop/packet/{seq}` takes"},
                    "ts": {"type": "integer"},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"]},
                    "kind": {"type": "string", "description": "Frame type: `text`, `nodeinfo`, `advert`, `position`, `encrypted`, `frame`, ..."},
                    "slot": {"type": "string"},
                    "decoded": {"type": "boolean", "description": "Whether an armed channel opened it. The viewer refuses a frame that did not decode, so this is what lets a page grey the link instead of offering a dialog that will answer 409"}
                }
            },
            "RelayView": {
                "type": "object",
                "description": "One relay byte this air has actually carried, and the nodes it could be.",
                "properties": {
                    "byte": {"type": "string", "description": "Two lowercase hex digits, as it reads on air"},
                    "protocol": {"type": "string", "enum": ["meshtastic", "meshcore"], "description": "The same number means opposite things on the two airs, so they are never merged into one row"},
                    "heard": {"type": "integer", "description": "Frames that carried it"},
                    "first_seen": {"type": "integer"},
                    "last_seen": {"type": "integer"},
                    "hops_positions": {"type": "array", "items": {"type": "integer"}, "description": "Which position(s) in the flood path it appeared at, 0 = the relay nearest the origin. A Meshtastic header names only the last one, at `hops - 1`"},
                    "rssi": {"type": ["integer", "null"], "description": "RSSI of the last frame that carried it — a measurement of *that relay's* signal at this antenna"},
                    "snr4": {"type": ["integer", "null"]},
                    "candidates": {"type": "array", "items": {"$ref": "#/components/schemas/Candidate"}, "description": "Named nodes this byte could be, best guess first. Empty means no node we have ever named matches it — an answer, not a gap"},
                    "unnamed_matches": {"type": "integer", "description": "Rows that match the byte but have never announced a name, so \"2 other nodes match\" stays true when those two never announced"}
                }
            },
            "Candidate": {
                "type": "object",
                "properties": {
                    "node": {"type": "string"},
                    "id": {"type": "string", "description": "Store key (`mt:`/`mc:`), for a link back to the neighbour row"},
                    "protocol": {"type": "string"},
                    "name": {"type": ["string", "null"]},
                    "short_name": {"type": ["string", "null"]},
                    "infrastructure": {"type": "boolean"},
                    "hops": {"type": ["integer", "null"]},
                    "rssi": {"type": ["integer", "null"]},
                    "snr4": {"type": ["integer", "null"]},
                    "last_seen": {"type": "integer"},
                    "matched": {"type": "string", "enum": ["low-byte", "leading-byte"], "description": "Which end of the id the byte matched, so a view can say *how* it guessed"}
                }
            },
            "SurveyRow": {
                "type": "object",
                "description": "One (frequency, SF, bandwidth, airframe) combination the survey loop has visited. Counters are since the survey started.",
                "properties": {
                    "freq_hz": {"type": "integer"},
                    "sf": {"type": "integer"},
                    "bw_khz": {"type": "integer"},
                    "kind": {"type": "string", "description": "The airframe label the visit carried"},
                    "visits": {"type": "integer", "description": "Every cycle the combination was sampled, hit or not"},
                    "hits": {"type": "integer", "description": "Detections: something was on the air when we looked"},
                    "decoded": {"type": "integer", "description": "Of the hits, frames a channel opened"},
                    "crc_err": {"type": "integer", "description": "Of the hits, frames that failed their CRC — still a signal on the air"},
                    "hdr_err": {"type": "integer"},
                    "timeouts": {"type": "integer", "description": "Of the hits, listens that demodulated nothing"},
                    "first_hit": {"type": ["integer", "null"], "description": "Epoch-ms of the first detection"},
                    "last_hit": {"type": ["integer", "null"], "description": "Epoch-ms of the newest detection"},
                    "last_rssi_dbm": {"type": ["integer", "null"], "description": "The newest hit's arm level (a GetRssiInst read on entry to the listen, not a frame level); null when that hit carried no measurement — never 0"}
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
                    "duty_pct": {"type": ["integer", "null"], "description": "Omit it for `[duty] budget_pct`."},
                    "relay": {"type": ["boolean", "null"], "description": "MeshCore only: whether frames heard on this slot's air are forwarded. Omit it and the slot inherits the plan-wide default — relaying is **on by default** unless `[mc_relay] enabled = false` — and that is also how \"back to the default\" is written. On a Meshtastic slot the key does nothing (their forwarding is `[relay] role`'s business) and is kept in the file with a startup warning."},
                    "identities": {
                        "type": "array",
                        "items": {"type": "string", "enum": ["mc_advertise", "nodeinfo", "position"]},
                        "description": "Identity kinds this slot carries. Omit it on a legacy file to keep the old table-owned assignment; `[]` in a slot-owned file explicitly means carries none. `mc_advertise` needs MeshCore air; `nodeinfo` and `position` need Meshtastic air."
                    }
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
                    "relay": {"type": ["boolean", "null"], "description": "Resolved MeshCore forwarding: the slot's own `relay` key when it names one, else `[mc_relay] enabled`. Null on a Meshtastic slot."},
                    "relay_source": {"type": ["string", "null"], "description": "Where `relay` resolved from: `\"slot\"` (the slot's own key) or `\"mc_relay\"` (the plan-wide table). Null on a Meshtastic slot."},
                    "identities": {
                        "type": "array",
                        "items": {"type": "string", "enum": ["mc_advertise", "nodeinfo", "position"]},
                        "description": "The identity kinds this slot carries now: the explicit slot list, or the assignment a legacy table-owned key inherited. Empty array means none — never null."
                    },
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
                "description": "The `[mc_advertise]` schedule **as the file holds it** — what a write arms after a restart. The node id and public key are not here: the engine reports them for the armed run in `/api/status`'s `identity` block, and the `identities` entity rows serve them read-only from the key file on `/api/config/effective`.",
                "properties": {
                    "enabled": {"type": "boolean"},
                    "name": {"type": "string", "description": "The advertised node name."},
                    "type": {"type": "integer", "description": "MeshCore advert type: 2 is a repeater."},
                    "interval_s": {"type": "integer", "description": "Seconds between signed adverts."},
                    "slot": {"type": ["string", "null"], "description": "The slot that carries the `mc_advertise` identity (or the legacy slot the table names). Null means no slot carries it: dormant, not an error."},
                    "slot_resolved": {"type": ["string", "null"], "description": "The same resolved slot name; null means dormant."},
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
                    "interval_min_s": {"type": "integer", "description": "The fastest cadence the **dashboard** offers (`BROADCAST_MIN_PICKER_S`, 3 h — or this table's own floor when it is slower). The write route accepts anything at or above its own floor (`ADVERT_MIN_INTERVAL_S` 60 s, `NODEINFO_MIN_INTERVAL_S` 1 h), so a file that says 900 s is honoured, not refused."},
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
                    "scan": {"type": "string", "enum": ["dwell", "cad"], "description": "The receive mechanism this run armed with: `cad` (the default) probes each slot and arms RX on a detection; `dwell` time-slices continuous RX. `POST /api/config/relay` writes it."},
                    "scan_choices": {"type": "array", "items": {"type": "object"}, "description": "The mechanisms `POST /api/config/relay` accepts, as `{name, note}` rows — the page lists what the daemon takes instead of keeping its own copy."},
                    "role": {"type": "string"},
                    "slots": {"type": "array", "items": {"type": "object"}},
                    "coverage": {"type": "object"},
                    "cad": {"type": "object"},
                    "channels": {"type": "array", "items": {"$ref": "#/components/schemas/ChannelRow"}, "description": "What the run armed, including the two explicit built-in rows (`builtin: true`, `index: -1`) for firmware's public `LongFast` channel and MeshCore's `Public` group channel when `[relay] default_channel` arms them. A channel write answers `restart_required` and changes the file, so the file rows here are the table being replaced."},
                    "channels_file": {"type": ["array", "null"], "items": {"$ref": "#/components/schemas/ChannelRow"}, "description": "The same public facts read from the file on disk — the editor's view, because a key edit is a file write. Deliberately file-only: both built-in rows are filtered out because no editor can address them. Null when this run has no config file (or it no longer parses)."},
                    "mc_relay": {
                        "type": "object",
                        "description": "The `[mc_relay]` table as the run reads it, including the **transport scopes** it will forward. An empty `transport_codes` is the honest answer 'no scoped flood is relayed' — served as `[]`, never omitted, because a page that cannot see the table cannot tell *none declared* from *the field does not exist*. `active` and `egress` are the **resolved** answers beside the table's own keys: `enabled` is the key as written (three-state), `active` is what the run does (any MeshCore slot relaying — a slot opt-in cannot be told 'off' by the table it overrides), and `egress` is the honest forward-target count over the relaying MeshCore slots. A page reading only `enabled` says 'off' over a slot that opted in.",
                        "properties": {
                            "enabled": {"type": ["boolean", "null"], "description": "Three-state: `null` is the key absent — relaying is **on by default** (dormant until a MeshCore identity resolves the stamp), `true` arms it, `false` turns it off."},
                            "active": {"type": "boolean", "description": "Resolved: any MeshCore slot relays (its own `relay` key when it names one, else the plan-wide default). The engine's own question — `Config::any_mc_slot_relaying`."},
                            "egress": {"type": "integer", "description": "Resolved: egress options summed over the relaying MeshCore slots. `0` with `active: true` means a relay with nowhere to leave — `same_slot = false` over a one-MeshCore-slot plan."},
                            "same_slot": {"type": "boolean"},
                            "contention": {"type": "boolean"},
                            "max_hops": {"type": "integer"},
                            "path_hash": {"type": ["string", "null"], "description": "Our stamp, or `auto` when derived from a MeshCore identity. `null` (the key absent) reads as `auto` while relaying is on by default — an explicit `enabled = true` still wants the key spelled."},
                            "path_hash_size": {"type": "integer", "enum": [1, 2, 3], "description": "Bytes per flood-path entry this node declares when it originates a flood (adverts, `/tx` texts). Relaying a heard flood always keeps the ingress frame's size. `POST /api/config/mc_path_size` writes it."},
                            "path_hash_size_choices": {"type": "array", "items": {"type": "object"}, "description": "The sizes `POST /api/config/mc_path_size` accepts, as `{size, note}` rows — the page lists what the daemon takes instead of keeping its own copy."},
                            "transport_codes": {
                                "type": "array",
                                "items": {"type": "string"},
                                "description": "Read-only here: one `\"0x<hi>:0x<lo>\"` per code pair the operator declared in `[mc_relay] transport_codes` (`MyMesh::allowPacketForward`, `simple_repeater/MyMesh.cpp:436-442`). A transport-scoped flood whose codes are not listed is refused forwarding, so this list is the whole policy. There is no endpoint that accepts this spelling for a write — it is set through `POST /api/config/apply` (pasted TOML) or a hand edit."
                            }
                        }
                    },
                    "mc_advertise_file": {"type": ["object", "null"], "description": "The `[mc_advertise]` / `[nodeinfo]` / `[position]` tables read from the **file on disk** — the editor's view, because every identity write is a file write. `mc_advertise` / `nodeinfo` / `position` (no suffix) are what this run armed, and after a write they disagree on purpose until restart. Each carries `interval_min_s` / `interval_max_s` / `interval_default_s`: the range the **picker** offers, served from one table of constants so a page has no number of its own. `interval_min_s` is deliberately greater than what the write route accepts (`[mc_advertise]` from 60 s, `[nodeinfo]` from 3600 s): the dashboard offers nothing faster than 3 h, a hand-written or scripted file may still say so — and `interval_route_min_s` names that lower floor, because the editor's typed field validates against it so a file the menu would not offer stays writable. `[position]` also serves `interval_floor_s` (21 960 s, firmware's stationary-position raise) and `effective_interval_s` (what actually goes on air). Null when this run has no config file, or it no longer parses."},
                    "nodeinfo_file": {"type": ["object", "null"]},
                    "position_file": {"type": ["object", "null"]},
                    "default_channel": {
                        "$ref": "#/components/schemas/DefaultChannel",
                        "description": "The published default key of each airframe, served **beside** `channels` and switched by `[relay] default_channel`, not by a channel write. The unnamed Meshtastic default (`02`) and MeshCore `Public` are RX-only; Meshtastic's explicit TX row is the separate built-in `LongFast` row in `channels`."
                    },
                    "mqtt_file": {
                        "type": ["object", "null"],
                        "description": "The `[mqtt]` table as the **file on disk** holds it — the editor's half, because a bus write is a file write. The shared table (what both protocols inherit) plus one nested object per protocol. A `password` is `{set, len}`; no answer in this API has ever carried the value. Null when this run has no config file, or it no longer parses."
                    },
                    "mqtt_effective": {
                        "type": "object",
                        "description": "What each protocol's session will **actually do** with that file: the `broker` it dials (omitted when neither its slice nor `[mqtt]` names one), its own `qos`, `keepalive_s`, `status_interval_s` and `metrics_interval_s`, client id, topic root, format, `encryption`, `gateway` and `example_topic`. Derived through the publisher's own helpers, so a form field is never blank for a value the session will use, and the two protocols may name different brokers. **Never a credential**: a protocol's password state is `mqtt_file`'s own `password` (`{set, len}`) and `password_env` (a variable name).",
                        "properties": {
                            "enabled": {"type": "boolean"},
                            "plaintext": {"type": "boolean"},
                            "meshtastic": {"type": "object"},
                            "meshcore": {"type": "object"}
                        }
                    }
                }
            },
            "DefaultChannel": {
                "type": "object",
                "description": "The channel keys that ship in the firmware — one per airframe, each in its own half. Neither is a secret this deployment holds: Meshtastic's PSK #1 (`AQ==`) and MeshCore's built-in `Public` group secret are both printed by their own project's documentation and present in every binary. They are armed for RX because a receiver of the public air needs no permission: on Meshtastic a **channel name is an input to the channel hash and never travels on air**, so a channel that kept the published key stamps a hash no keyring can predict, and only a *published* key may be tried against a hash it does not produce (a PSK the operator typed never is). MeshCore's hash derives from the secret alone, so its row answers exactly one hash byte and is purely additive. Meshtastic's default never transmits; MeshCore's `Public` is the send default while the file names no `[[mc_channels]]` row, because its hash identifies one addressable channel. Neither key is ever served.",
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
                    "is_tx_default": {"type": "boolean", "description": "Whether this published key is the row a send signs with. `false` for the unnamed Meshtastic default by construction — it is a fallback tried against any unclaimed hash, so naming it identifies no channel, and Meshtastic's public TX row is the separate built-in `LongFast` in `channels`. `true` for MeshCore's `Public` exactly while the file names no `[[mc_channels]]` row: its hash is the key alone, so it is one addressable channel and `engine::mc_egress` falls back to it. A row the operator chose always outranks either."},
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
                    "index": {"type": "integer", "description": "Position in its table; `[channel]` is always 0 and MeshCore order is file order. `-1` for the built-in `LongFast` row, which has no file position."},
                    "hash": {"type": ["string", "null"], "description": "Two hex digits — the channel hash stamped in every frame header. Null when the key does not decode."},
                    "key": {
                        "type": "object",
                        "properties": {
                            "ok": {"type": "boolean"},
                            "error": {"type": ["string", "null"], "description": "The decoder's own words when `ok` is false"},
                            "bytes": {"type": ["integer", "null"], "description": "16 or 32; null when unreadable"},
                            "psk_index": {"type": ["integer", "null"], "description": "Meshtastic only: `Some(n)` when the file holds a **one-byte short PSK**, which is firmware's published key #n (base64 `AQ==` is #1) rather than a secret this daemon holds — so the bytes are public and the index is the whole configuration."},
                            "derived": {"type": ["string", "null"], "description": "MeshCore only: `hashtag-sha256` when the row holds **no key** because a `#hashtag` channel's key is derived from its name (`sha256(\"#name\")[..16]`, a derivation MeshCore's own docs publish). Anyone who can guess the name can read it, so the row says out loud what the missing key means."},
                            "note": {"type": ["string", "null"], "description": "What was done to the key to make it usable — a short PSK expanded to firmware's default, or a truncated key padded the way `Channels::getKey` pads it. The hash is computed over the result, which is not the hash of the bytes that were typed, so the sentence has to be shown."},
                            "builtin": {"type": "boolean", "description": "Only on the built-in `LongFast` row: the key ships in firmware (PSK #1) rather than in a config-file row."}
                        }
                    },
                    "is_tx_default": {"type": "boolean", "description": "The entry a send signs with: Meshtastic's configured `[channel]`, or `mc_channels[0]` — a fact about file order, not a setting. The built-in `LongFast` row is `false`."},
                    "builtin": {"type": "boolean", "description": "`true` for firmware's explicit public `LongFast` TX row: a channel no editor can write, listed only while `[relay] default_channel` arms it. Absent (or `false`) for every file row."},
                    "use_aead": {"type": "boolean", "description": "Meshtastic file rows only: the channel is AES-CCM rather than AES-CTR (`fw:src/mesh/Channels.cpp:57`). It moves two things a reader must not confuse — `hash` is then the CTR hash XORed with `0xAE`, and the body is not the CTR keystream — which is why it is served rather than inferred. A MeshCore row never carries it."}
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
    // Only the schemes this listener can actually check are defined, and only the
    // credentials it holds are required: a document that names a scheme the daemon
    // cannot verify is worse than one that says nothing, because a client will
    // believe it and waste its first attempt.
    let mut schemes = serde_json::Map::new();
    if claims.contains(&Credential::Basic) {
        schemes.insert(
            "basicAuth".into(),
            json!({
                "type": "http",
                "scheme": "basic",
                "description": "The admin password (`[web] admin_password_hash`, hashed at rest), as HTTP Basic with user `admin` or empty. A websocket handshake may pass it as `?auth=<base64 of user:password>`. `POST /api/config/password` changes it and the running listener honours the new one with no restart."
            }),
        );
    }
    let components = json!({
        "schemas": schemas,
        "responses": {
            "Unauthorized": {
                "description": "No credential, or the one presented is not the one this daemon has. Names the schemes it would accept in `x-auth-methods` and in `auth_methods`, and sends **no** `WWW-Authenticate`: a challenge makes a browser open its own credentials dialog on top of this daemon's sign-in page, and the page already has one.",
                "content": {"application/json": {"schema": unauthorized}}
            }
        },
        "securitySchemes": schemes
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
    // One credential, so there is no alternatives list to build any more: the
    // middleware either checks the password or checks nothing.
    let mut security = Vec::new();
    if claims.contains(&Credential::Basic) {
        security.push(json!({"basicAuth": []}));
    }
    if !security.is_empty() {
        doc["security"] = Value::Array(security);
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_document_is_well_formed_json_and_names_every_schema_it_refs() {
        let doc = doc(&[Credential::Basic]);
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["security"][0]["basicAuth"], json!([]));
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

    /// The snoop schema is hand-written, so nothing but this test stops it
    /// describing a row the daemon no longer answers. `SnoopEntry` skips every
    /// optional key when it is `None`, so a row built from `Default` serialises
    /// to exactly the keys that are always present — the schema's `required`
    /// list — and a row with every optional key set is the whole `properties`
    /// set. A field that gains a name in the struct and not in the document
    /// fails here rather than in a client.
    #[test]
    fn the_snoop_schema_names_every_field_the_row_serialises() {
        use crate::server::SnoopEntry;
        let d = doc(&[]);
        let schema = &d["components"]["schemas"]["SnoopEntry"];
        let keys = |v: &Value| -> Vec<String> {
            let mut k: Vec<String> = v
                .as_object()
                .expect("a row serialises to an object")
                .keys()
                .cloned()
                .collect();
            k.sort();
            k
        };
        let always = keys(&serde_json::to_value(SnoopEntry::default()).unwrap());
        let mut required: Vec<String> = schema["required"]
            .as_array()
            .expect("a required list")
            .iter()
            .map(|r| r.as_str().unwrap().to_string())
            .collect();
        required.sort();
        assert_eq!(
            always, required,
            "`required` must be exactly the keys a row cannot omit"
        );

        // Built as an exhaustive literal, not with setters: a field added to
        // `SnoopEntry` then fails to *compile* here instead of being quietly
        // absent from the fixture (which is how `hop_start` slipped through the
        // first version of this test). The three byte vectors are
        // `skip_serializing`, so their values do not matter to the assertion.
        let e = SnoopEntry {
            seq: 7,
            ts: 1_700_000_000,
            protocol: "meshcore".into(),
            slot: "mc".into(),
            kind: "text".into(),
            decoded: true,
            dup: false,
            tried_default: true,
            len: 44,
            channel: Some("dmb".into()),
            channel_hash: Some(0x11),
            from: Some("7d1b09".into()),
            to: Some("4d".into()),
            id: Some("1234".into()),
            mc_dest_hash: Some(0x4d),
            mc_src_hash: Some(0x7d),
            mc_framing: Some(crate::server::McFramingView::Trace {
                trace_tag: 1,
                auth_code: 2,
                path_sz: 0,
                entry_bytes: 1,
                targets: 2,
                levels: 1,
                terminates: false,
            }),
            portnum: Some(1),
            packet: Some("TXT".into()),
            preview: Some("x".into()),
            text: Some("x".into()),
            name: Some("x".into()),
            path: Some("b4".into()),
            hops: Some(3),
            hop_start: Some(7),
            raw: Some(vec![0x11]),
            decoded_payload: Some(vec![0x22]),
            decoded_data: Some(vec![0x33]),
            route: Some("flood".into()),
            rssi: Some(-60),
            snr: Some(8.0),
        };
        for k in keys(&serde_json::to_value(&e).unwrap()) {
            assert!(
                schema["properties"].get(&k).is_some(),
                "`{k}` is served by /api/snoop but named by no schema"
            );
        }
    }

    #[test]
    fn security_is_only_claimed_when_a_password_is_configured() {
        assert!(doc(&[]).get("security").is_none());
        assert!(doc(&[Credential::Basic])["security"].is_array());
        // The scheme the document names is the one the middleware checks, and
        // only that one: a client that read a second scheme here would waste its
        // first attempt on a door this daemon does not have.
        assert_eq!(
            doc(&[Credential::Basic])["components"]["securitySchemes"]["basicAuth"]["scheme"],
            "basic"
        );
        assert!(doc(&[Credential::Basic])["components"]["securitySchemes"]
            .get("bearerAuth")
            .is_none());
    }
}
