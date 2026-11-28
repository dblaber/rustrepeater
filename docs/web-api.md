# rustrepeater HTTP + websocket API

Phase 4's backend: the same views `rr-cli ctl` reads over the companion socket,
plus a live stream, a config surface, and a machine-readable contract.

* **Off unless you ask.** No `[web] listen`, no server. The dashboard is served
  from the same bind, when the binary carries it (see *The dashboard*). Route
  docs: `GET /openapi.json`.
* **The scan loop owns the radio.** No handler touches the chip. Reads come from
  the engine's published views; the two writes (`send`, `shutdown`) park a
  request the loop picks up between dwells. `POST /api/config/apply` writes the
  file and answers `restart_required` rather than pretending to retune a live
  run.
* **Secrets never leave.** `GET /api/config` serves the file with every
  `*psk*`/`*secret*`/`token`/`password`-shaped value replaced by
  `{"redacted": true, "len": n}` and lists the paths it hid. No endpoint serves a
  key value in any encoding, including the one that writes a new one: see
  *Channel keys* below. The dashboard that holds the token carries a
  `Content-Security-Policy` (`script-src 'self'`, no inline script,
  `frame-ancestors 'none'`), so the page that has the token cannot be turned into
  someone else's page.

## Enabling it

```toml
[web]
listen = "127.0.0.1:8080"        # absent → no API
# token = "long-random-string"   # or:
token_env = "RR_WEB_TOKEN"       # keep the secret out of the file
live_capacity = 512              # how far a slow websocket may fall behind
key_edits = "loopback"           # who may write a channel key: loopback | any
```

`Config::validate` refuses a `listen` outside loopback with no token: this API
reads the config and can ask for a transmit. Terminate TLS in a reverse proxy
and keep the bind on `127.0.0.1`.

`key_edits` is the one scope switch on the key endpoint. The default,
`"loopback"`, accepts a key write only from a peer on loopback — over a LAN that
means an SSH forward (`ssh -L 8080:127.0.0.1:8080 bench`), because a token
authenticates but does not encrypt, and a key typed into a browser is readable by
anything on a cleartext path. `"any"` accepts network peers instead; it requires
a token (validate refuses it without one, never falls back) and prints a warning
line at startup.

A `[[radios]]` fabric serves one API per radio at `listen` + i, exactly like
`[server] port + i`, so `curl` can tell the radios apart instead of racing them.

```sh
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.web.toml
curl -s localhost:8080/api/status | jq
```

## Authentication

`Authorization: Bearer <token>` on every `/api/*` route when a token is set.
A websocket handshake cannot set headers, so `?token=<token>` is accepted too —
which is one more reason a non-loopback bind must be authenticated (query
strings end up in proxy access logs). Comparison is constant-time.

`GET /` and `GET /openapi.json` are public: the contract contains no secrets and
a client needs it to learn that auth is required.

```sh
curl -s -H "authorization: Bearer $RR_WEB_TOKEN" localhost:8080/api/status
curl -s "localhost:8080/api/status?token=$RR_WEB_TOKEN"     # ws-style
curl -s -o /dev/null -w '%{http_code}\n' localhost:8080/api/status   # 401
```

## Read endpoints

| Route | What it answers |
| --- | --- |
| `GET /` | the dashboard, when the client accepts HTML; otherwise name, version, radio, `mode`, route list |
| `GET /api/status` | version, radio, `monitor`, `events` (the cursor's starting point), per-slot counters + signal, duty used/budget |
| `GET /api/packets?n=&kind=&since=` | the event ring: newest-first, or by cursor |
| `GET /api/nodes?n=` | neighbours heard (MeshCore adverts, Meshtastic headers) |
| `GET /api/config` | the config file, redacted, plus `matches_running` |
| `GET /api/config/effective` | what the config *derives to*: dwell, preamble, sync word, coverage, CAD plan, duty, channel hashes |
| `GET /api/config/slots` | the scan plan as editable slot drafts, each with what it derives to |
| `GET /api/config/presets` | the curated radio presets a slot can start from, both airframes |

`/api/status` is byte-for-byte the companion socket's `status` reply — both call
`server::dispatch`, so `rr-cli ctl status` and the API cannot drift apart.

Every slot row carries `sync_word`, because a slot on a foreign sync word reports
`rx=0` with no error at all (AGENTS fact 30), and a `signal` view: samples,
last/min/max RSSI and SNR, and a 16-bucket RSSI histogram. That is *passive*
telemetry from arriving frames — a failed `GetPacketStatus` read is skipped,
never recorded as 0 dBm.

### Cursors

Every event has a monotonic `seq` (1-based, never reused, and it survives a
restart because `[state]` restores both the tail and the counter).

```sh
curl -s "localhost:8080/api/packets?since=1400&n=200" | jq '.data | {cursor, truncated, n: (.events|length)}'
```

`truncated: true` means the ring had already evicted events after `since` — the
stream is not contiguous, and the API says so instead of letting a client believe
it saw everything.

`cursor` is in every `/api/packets` reply, with or without `since`: it is the
newest `seq` the daemon has issued, so a client's first page is also the point
its websocket should start from (`/api/events?since=<cursor>`) with no gap and no
repeat.

## Write endpoints

```sh
# Park a transmit; the loop sends it between dwells. 409 in a monitor run.
curl -s -X POST localhost:8080/api/send -H 'content-type: application/json' \
     -d '{"text":"hello from the API","protocol":"meshtastic"}'

# The cooperative stop: the run still flushes its state (Ctrl-C does not).
curl -s -X POST localhost:8080/api/shutdown
```

`send` accepts `meshtastic` (default) or `meshcore`. A monitor run answers
`409 {"ok":false,"code":"monitor",…}` and nothing is parked — the refusal is at
the door, and again in the scan loop, because "RX only" is the whole promise of
that mode.

## Config endpoints

```sh
curl -s localhost:8080/api/config | jq '.data | {source, matches_running, redacted}'
curl -s localhost:8080/api/config/effective | jq '.data.slots'
curl -s -X POST localhost:8080/api/config/validate --data-binary @new.toml | jq
curl -s -X POST localhost:8080/api/config/apply    --data-binary @new.toml | jq
```

* **Body** is raw TOML (`--data-binary @file.toml`) or `{"text": "<toml>"}`. A
  bare JSON config object is refused with the reason — the object
  `GET /api/config` serves is redacted, so posting it back would drop every
  channel key.
* **`validate`** parses and runs the same cross-field checks as startup
  (`sync_word` vs protocol, dwell vs airtime, CAD fit, duty, `[web]` bind), and
  `warnings` lists what is legal and still hurts: a dwell shorter than the frame
  it expects, a CAD plan that cannot fit the shortest preamble, an
  unauthenticated API.
* **`apply`** validates, writes `<path>.bak`, then swaps the new file in
  (same-directory temp + rename) and answers `restart_required: true`. It refuses
  with `409 {"code":"secret_loss"}` when the candidate drops a secret the running
  config holds — override with `?allow_secret_loss=true` if that is genuinely the
  intent. The backup is written `0600`, and a document that holds a key loses its
  group/other bits (`0644` → `0600`) with a `warnings` line saying so: keeping the
  file's own mode is right for a slot edit and wrong for a file whose key should
  not be readable by every local account. A config with no keys keeps its mode.

### The slot editor

```sh
curl -s localhost:8080/api/config/slots | jq '.data.slots[] | {name, draft, dwell: .effective.dwell_ms}'
curl -s localhost:8080/api/config/slots?base=true --get --data-urlencode "toml@candidate.toml" | jq

# Build the candidate from the drafts, read the diff, then hand the file to apply.
curl -s -X POST localhost:8080/api/config/slots -H 'content-type: application/json' \
     -d '{"slots":[
            {"name":"longfast","protocol":"meshtastic","freq_hz":906875000,"bw_khz":250,"sf":11,"cr":5},
            {"name":"meshcore-us","protocol":"meshcore","freq_hz":910525000,"bw_khz":62,"sf":7,"cr":5}
          ]}' | jq '.data | {changed, restart_required, diff}'
```

`GET` answers the plan as one draft per slot, in scan order, read from **the file
on disk** — the same text `POST /api/config/apply` would overwrite — so after an
apply that nobody has restarted into, this answers the plan the *next* run will
arm and `matches_running: false` says the live run is behind it. A file that no
longer parses falls back to the plan this run armed with and says why in `note`,
because the run that cannot start is exactly the run someone opens this page for.
A draft carries only the keys the file actually set: an absent `sync_word` is what
keeps a slot tracking its protocol (MeshCore on Meshtastic's `0x24B4` hears nothing
at all, fact 30) and an absent `dwell_ms` is what keeps a dwell following the
slot's own airtime — so posting a plan back untouched changes nothing about the
slots it did not mention. Next to each draft, `effective` splits the two answers:
`preamble`/`sync_word`/`ldro` are what the file said (a string, null when it said
nothing) and `derived_*` is what the radio is told; `dwell_ms`,
`airtime_128b_ms`, `rx_window_ms` and `coverage_pct` are the coverage model
`coverage.rs` computes, the same numbers the startup banner prints.

`POST` takes the whole plan and answers what applying it would do. Only the
`[slot]`/`[[slots]]` region is rewritten — every other table keeps its bytes,
comments included — and inside it a key whose value did not move keeps the text
the file used for it, so `freq_hz = 906_875_000` and `sync_word = 0x1424` come
back unchanged and the diff lists only what was actually edited. The blocks
themselves are rebuilt from the canonical key set, so a comment sitting *between*
two slot blocks leaves with them, visibly, in the diff. A plan interleaved with
another table (`[duty]` between two slot blocks) is refused with 400 rather than
flattened, and so is a file with no slot block at all: guessing where one goes is
not this endpoint's call.

* The candidate then goes through `validate`'s checks, so a MeshCore slot on
  `sync_word = 0x24B4` is a **400** here and never a file — and the refusal still
  carries `new_toml`, `diff` and the per-slot view, because that is the text the
  operator has to fix.
* It **writes nothing**. `apply` owns the `.bak`, the file mode and the
  `restart_required` answer; a second writer would be a second set of those rules.
* `changed: false` means the file already says exactly this plan, and then
  `restart_required` is false too. Because an untouched key keeps the file's own
  text, that is a byte-for-byte no-op — `906_875_000` and `0x1424` are not turned
  into decimals. The one thing that does move itself is `ldro`: the driver knows
  only `auto|on|off` in lower case, so a file that wrote `"Auto"` gets that one
  line normalised, and the diff says so.
* No config file behind the run (`--config` was not a file, or the run came from
  the fabric's derived config) answers **409** — post the text you mean to edit as
  `base_toml` and the same call works. A posted `base_toml` is the text that gets
  rewritten, but the diff is still against the **file on disk**, because that is
  what `apply` will overwrite: a stale buffer shows up as the change it would make
  to the file, not as a no-op.

### Radio presets

```sh
curl -s localhost:8080/api/config/presets | jq '.data | {applies, note, caveats}'
curl -s localhost:8080/api/config/presets | jq '.data.meshtastic[0]'
```

Static menu data for a slot editor: a curated table per airframe, keyed by the
protocol value a slot takes (`meshtastic`, `meshcore`).

* **A preset carries only the physical parameters** — `protocol`, `freq_hz`,
  `bw_khz`, `sf`, `cr` — and nothing else. `applies` names exactly those keys.
  `preamble`, `sync_word` and `ldro` are deliberately absent, because the daemon
  derives them from the protocol and the SF: freezing a derived value into a
  preset is AGENTS fact 30 (a MeshCore slot left on Meshtastic's `0x24B4` is deaf
  in both directions and looks exactly like a quiet net). An editor that copies a
  preset into a draft must **clear** the derived keys so they re-derive — which is
  what `/slots` does.
* **`verified: true`** means this bench has received that air itself. Exactly two
  entries say so (`longfast-us`, `us-ca`); the rest are cited from firmware or
  upstream docs. A picker must not present the two identically, because the first
  silence is otherwise indistinguishable from a wrong number.
* **`bw_khz` is integer kHz** — the unit the config field and the radio's
  bandwidth byte use — so `62` is 62.5 kHz and `31` is 31.25. The `note` states
  the real bandwidth for those rows.
* **Curated, not enumerated.** `caveats` says what each table leaves out and why.
  Meshtastic firmware picks the default *slot* from the primary channel's name
  hash, so no source fixes a centre frequency for most regional plans; MeshCore's
  SF is an owner setting that has changed under this bench more than once. A wrong
  frequency reads as silence, not as an error.
* **Where the sources disagree, the row says so.** MeshCore's own example preset
  response and meshmonitor's picker give Australia (Narrow) the same air with
  different coding rates, and MeshCore marks New Zealand (Narrow) as a **2-byte
  path-hash** network — a network setting four radio parameters cannot carry, and
  one this repeater's 1-byte stamp cannot be resolved against. Both notes state the
  conflict instead of picking a side silently, because a coding-rate mismatch is
  deaf and the fix is one field.

### Channel table edits — set, rename, remove

One route edits a channel; `action` picks what happens. `set` is the default, so
a body written before the field existed still means "set the key".

```sh
# Add or rekey. With no entry of that name, set creates one — that is the add.
curl -s -X POST localhost:8080/api/config/channels -H 'content-type: application/json' \
     -d '{"protocol":"meshcore","name":"dmb","generate":true}' \
  | jq '.data | {action, changed, bytes, hash: .channel.hash, restart_required}'

# Take a key someone handed you, once. It is never served back.
curl -s -X POST localhost:8080/api/config/channels -H 'content-type: application/json' \
     -d '{"protocol":"meshtastic","name":"dmb","secret_b64":"<16 or 32 bytes, base64>"}' \
  | jq '.data.channel'

# Rename without touching the key.
curl -s -X POST localhost:8080/api/config/channels -H 'content-type: application/json' \
     -d '{"protocol":"meshcore","name":"dmb","action":"rename","new_name":"dmb-2"}' \
  | jq '.data | {channel, warnings}'

# Remove it, and say what stops working.
curl -s -X POST localhost:8080/api/config/channels -H 'content-type: application/json' \
     -d '{"protocol":"meshcore","name":"dmb","action":"remove"}' \
  | jq '.data | {removed, tx_default_changed, warnings}'
```

| `action` | Body | Effect |
| --- | --- | --- |
| `set` (default) | `name` + exactly one of `secret_b64` / `"generate": true` [+ `bytes`] | writes that key; **appends the entry when `name` is absent** |
| `rename` | `name`, `new_name` | renames the entry; the key is untouched |
| `remove` | `name` | deletes the entry |

**Write-only by design.** No action returns a key. `set` takes either
`secret_b64` or `"generate": true` (`bytes` — 16 or 32, default 32 — only with
`generate`), and the answer carries `.data.channel` (the `effective.channels[]`
object below), `bytes`, `generated`, `diff`, `new_toml`, `restart_required`, the
`warnings` list and `tx_default_changed` — never the value, and the diff moves
the key's *line* without showing it. A generated key never enters the browser at
all, which is why this endpoint writes the file instead of handing text to
`POST /api/config/apply`: there is no text to hand over.

* **`set` is an upsert, not a rename.** Meshtastic is one `[channel]` table: a
  `name` that differs from the file's is refused `409 name_mismatch` (the message
  names `action: "rename"`), because name ⊕ key is the on-air channel hash —
  moving it changes what every peer hears. Absent, `set` appends the table.
  MeshCore matches `[[mc_channels]]` by name, appends a block when the name is
  new, and refuses a duplicate with `409 ambiguous_channel`.
* **`rename`** needs the name to exist (`409 no_such_channel`), a free
  `new_name` (`409 name_taken`), trimmed non-empty ≤ 64 chars with no control
  characters, different from `name` (400). Meshtastic's channel hash **moves**
  (name ⊕ key), so `warnings` states old → new and `channel.hash` is the new
  value; MeshCore's hash derives from the key alone and does not move, so no such
  warning. Renaming touches no other field — `preamble`/`sync`/`ldro`/`dwell`
  are slot facts.
* **`remove`** needs the name to exist (`409 no_such_channel`). It answers
  `removed: {protocol, name, index}` and `tx_default_changed: true` when the row
  was the one a send signs with (`[channel]`, or `mc_channels[0]`), and its
  `warnings` name the row that takes over or state that sends of that protocol
  are refused until a channel exists. `channel` is null.
* The candidate goes through the same checks as `validate`; a refusal is a 400
  that still carries `new_toml` and `diff`, and the file is untouched. Every
  other table keeps its bytes — a value is moved with `toml_edit` in place, not
  re-rendered, and a new block is appended as text.
* It writes, and `restart_required` is true: the scan loop keeps the config it
  armed with, so nothing is on air until a restart. `matches_running` is false
  afterwards for the same reason.
* The peer gate is `[web] key_edits` (see *Enabling it*) and covers all three
  actions: a `loopback` run refuses a network peer with `403 not_loopback` and
  names the SSH forward.

### Reading a channel without reading its key

`GET /api/config/effective` answers one object per channel:

```json
{"protocol":"meshtastic","name":"dmb","index":0,"hash":"78",
 "key":{"ok":true,"error":null,"bytes":32},"is_tx_default":true}
```

* `hash` is the two hex digits every frame header carries — public air, not key
  material. It is `null` when the key will not decode, and then `key.error`
  carries the decoder's own sentence; the old shape put that sentence in `hash`
  and made "no such channel" and "broken key" the same field.
* `key.bytes` is 16 or 32 (or null); the config file's redacted marker already
  serves the same length. `is_tx_default` marks the row a send signs with — the
  Meshtastic `[channel]`, or MeshCore `mc_channels[0]`. It is file order, not a
  setting.
* `.data.channels` is the **armed** table; `.data.channels_file` is the same
  facts read from the **file on disk** (null when this run has no file, or it no
  longer parses). A key edit writes the file and answers `restart_required`, so
  the editor reads the file half — the armed half is exactly the table the edit
  replaced. Neither half is shaped differently, and neither carries a key.

## `GET /api/events` — the live stream

A websocket. Frames are JSON objects; `kind` says which:

| Frame | Meaning |
| --- | --- |
| `{"kind":"hello", version, radio, mode, filter}` | sent on connect |
| `{"kind":"backlog", events:[…]}` | catch-up, when you asked with `?since=` |
| `{"kind":"truncated", before}` | the backlog could not reach your cursor |
| `{seq, ts, kind, line}` | one event — the same text the daemon prints |
| `{"kind":"lag", skipped, cursor}` | this connection fell behind: resync from `/api/packets?since=cursor` |
| `{"kind":"error", error}` | no fan-out attached (a run without `[web]` cannot stream) |

Query parameters: `kind=rx-mt,tx` (comma-separated filter; omit for everything),
`since=<seq>` (replay before going live), `n=<backlog cap>` (default 100, max
500).

```sh
wscat -c 'ws://127.0.0.1:8080/api/events?kind=rx-mt,rx-mc&since=0'

# or the committed stdlib-only client, which also proves the fan-out by parking
# a transmit and waiting for it on the socket:
./tools/ws-smoke/ws-smoke.py 127.0.0.1:8080 --kind tx --send "hello"
```

Ordering rule, implemented and tested: **subscribe before reading the backlog**.
An event that lands between the two is then in the subscription queue and gets
dropped by cursor, so a client sees each event exactly once. A slow client is
told it lagged rather than being silently fed a partial stream.

Event kinds today: `rx-mt`, `rx-mc` (a frame heard), `dec-mt`, `dec-mc` (and it
decrypted), `phy` (a CRC/header failure — still a signal measurement), `tx`,
`tx-mt`, `tx-mc`, `tx-err`, `tx-refused`, `mc-adv`, `mc-adv-err`, `bridge`.
Things like `mc fwd`, `mc dup` or `mc tx-witness` are text inside those lines,
not kinds: filter on the protocol, grep the line.

## The dashboard (SPA)

A Vite + React + TypeScript SPA (`ui/`) compiled into the daemon binary. The
build copies `ui/dist` into `OUT_DIR` and `web/assets.rs` embeds it with
`rust-embed`, so `cargo run -p rr-daemon` serves the frontend with no extra
files and no node toolchain on the host. If `ui/dist` is absent (a fresh
clone, or a deliberate headless build), `build.rs` emits a self-contained
placeholder page instead — the API stays fully functional either way.

Routing rules:

* `GET /` serves the bundle when the client asks for an HTML page
  (`Accept: text/html` — what a browser sends) and the machine-readable index
  otherwise, so `curl /` still tells you what this is.
* Every other extensionless path falls through to `index.html` — the client
  router owns `/events`, `/nodes`, `/tx`, `/slots`, `/channels`, `/config`.
* A path under `/api/` never returns HTML: unknown `/api/*` is a JSON 404.
* Cache: hashed `/assets/*` files are `public, max-age=31536000, immutable`;
  `index.html` and the fixed-name public files are always `no-cache`, so an
  update is never invisible to a browser holding a stale shell.
* Security headers on every HTML/static response: `Content-Security-Policy`
  with `script-src 'self'` (no inline script), `connect-src 'self'` for the
  websocket, `frame-ancestors 'none'`, `X-Content-Type-Options: nosniff`,
  `Referrer-Policy: no-referrer`, and `X-Frame-Options: DENY` on the shell.
  `style-src` is the one place with `'unsafe-inline'`, because React writes
  `style=` attributes — and an attribute cannot execute.
* `GET /` and `/openapi.json` stay public (no token): the contract contains no
  secrets and the dashboard needs to render its own auth gate.

The SPA reads only this API — `/api/*` and the `/api/events` websocket — and
never touches the radio, never opens the companion socket, never reads the
config file. Secrets stay behind the `/api/config` redaction; the editor is a
paste-a-candidate-TOML box, never a round-trip of the redacted file. The one
key path is write-only: `/channels` can set or generate a channel key and no
page or endpoint can read one back. The token lives in browser `localStorage`
and is sent as a bearer header on REST calls and as `?token=` on the websocket
handshake, to the same origin only.

### The slot editor (`/slots`)

The `/slots` page is the one piece of the dashboard that *edits*: it holds the
scan plan as drafts and applies them through two calls.

* **Drafts.** Each slot is held as a structured draft (name, protocol,
  `freq_hz`, `bw_khz`, `sf`, `cr`, preamble, `sync_word`, `ldro`, `dwell_ms`,
  `radio`, `duty_pct`) — exactly the keys a slot block carries. An absent
  optional key stays absent, which is how a sync word that follows the
  protocol (a MeshCore slot never hears with Meshtastic's `0x24B4`) and a dwell
  that follows the slot's own airtime survive an edit. Drafts live in browser
  `localStorage` (`rustrepeater.slots`) between visits, so a page reload never
  throws away an in-progress plan. A draft from storage is badged and marked
  unapplied; a reload re-reads the file on disk.
* **Presets.** The editor offers a curated preset menu from
  `GET /api/config/presets` — see *Radio presets* above. Choosing one writes the
  five physical keys and **clears** `preamble`, `sync_word`, `ldro` and
  `dwell_ms`, so the new protocol's own defaults apply; the select also shows
  which preset the slot currently matches, and says `Custom` when it matches none
  exactly. A preset the bench has not itself received is labelled as cited.
* **Reorder.** Up/down controls move a slot in the plan, which is what decides
  the primary slot: slot 0 of the list is the file's `[slot]` table and the
  others are `[[slots]]`, in order. There is no separate "primary" flag to get
  out of sync with the list.
* **Preview.** `POST /api/config/slots` takes the whole plan, rewrites only the
  `[slot]`/`[[slots]]` region of the file, and answers the unified diff plus
  the candidate TOML. It is also how a refusal surfaces: an invalid plan gets a
  400 whose body carries the same `new_toml`, `diff` and per-slot view, which is
  the text the operator has to fix. Either way, nothing is written.
* **Apply.** `POST /api/config/apply` with the preview's `new_toml` writes the
  `.bak` and the file and answers `restart_required: true`. The UI shows the
  diff before the apply and refuses to apply without one; the draft is dropped
  on success, because the file on disk is now the draft.

The page shows what the file says next to each slot while the draft matches it
(preamble, sync word, LDRO, dwell, window, coverage) — and nothing at all once
the drafts drift, because stale numbers on screen are worse than none.

### The channel editor (`/channels`)

The one page that touches a secret, and it never holds one. It reads
`effective.channels_file` (the file's table — hash, `key.ok`, bytes, which row a
send signs with) so an edit is visible before a restart, and falls back to the
armed `channels` on a run with no file. One write, `POST /api/config/channels`,
in the shapes above:

* **Add channel…** appears when a protocol has none — or a MeshCore row is
  wanted alongside the first. Protocol, name, and key mode (generate by default,
  or paste). Meshtastic is a single `[channel]`, so the panel refuses a second
  one and points at that row's actions instead.
* **Set key…** is a write-only field (`type="password"`, no autofill, no browser
  storage, cleared on submit and on close). The pasted value is sent once and
  never read back; the notice afterwards shows the resulting `hash` so the
  operator can compare it with the net's own hash, and `restart_required`.
* **Generate** asks the daemon to mint the key. That is destructive for a
  channel already in use — peers on the old key stop decoding — so it confirms
  first and says so in the notice.
* **Rename…** carries no key material. For Meshtastic it says the on-air hash
  moves (name ⊕ key) and names old → new; for MeshCore it says the hash is
  unchanged.
* **Remove** is a confirm that names the consequence in words: the default
  egress moves to the next row, or Meshtastic sends are refused until a
  `[channel]` exists. Every action ends in the same outcome notice, refetches
  effective + config, and states `tx_default_changed` when it fired.

A `loopback` run is refused with `403 not_loopback` for a network browser; the
page repeats the remedy (an SSH forward, or `[web] key_edits = "any"` on a
network you have accepted), because the alternative is an operator concluding
the button is broken.

`cd ui && npm ci && npm run build` rebuilds the bundle; `cd ui && npm run dev`
serves Vite on 5173 with `/api` proxied to the running daemon (see `ui/README.md`).

## What is deliberately not here

* No live radio control: no tuning, no dwell changes, no CAD sweep. The loop
  owns the chip; a config change is a restart.
* No active noise floor / RSSI sweep. An "RF survey" is the histogram of what
  arriving frames measured — the honest version of that number.
* No JWT. A single-tenant local daemon with one shared bearer token; the plan
  said JWT and this is the documented deviation.
* No endpoint reads a key. One writes one (`POST /api/config/channels`) and it
  is never served back in any encoding; the read side is a hash, a length and
  whether the value decodes. The same route renames and removes a channel, and
  a Meshtastic rename states that it moves the on-air hash (name ⊕ key) rather
  than doing it silently.
* No secret editor beyond a channel key. The MeshCore identity seed is minted by
  the daemon (`[mc_advertise]`), and the node id *is* the public-key prefix
  (facts 23/29) — a text field for it would be a way to silently orphan every
  peer's view of who is talking.
