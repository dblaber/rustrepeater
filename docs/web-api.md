# rustrepeater HTTP + websocket API

Phase 4's backend: the same views `rr-cli ctl` reads over the companion socket,
plus a live stream, a config surface, and a machine-readable contract.

* **Off unless you ask.** No `[web] listen`, no server. `docs` of every route:
  `GET /openapi.json`.
* **The scan loop owns the radio.** No handler touches the chip. Reads come from
  the engine's published views; the two writes (`send`, `shutdown`) park a
  request the loop picks up between dwells. `POST /api/config/apply` writes the
  file and answers `restart_required` rather than pretending to retune a live
  run.
* **Secrets never leave.** `GET /api/config` serves the file with every
  `*psk*`/`*secret*`/`token`/`password`-shaped value replaced by
  `{"redacted": true, "len": n}` and lists the paths it hid.

## Enabling it

```toml
[web]
listen = "127.0.0.1:8080"        # absent → no API
# token = "long-random-string"   # or:
token_env = "RR_WEB_TOKEN"       # keep the secret out of the file
live_capacity = 512              # how far a slow websocket may fall behind
```

`Config::validate` refuses a `listen` outside loopback with no token: this API
reads the config and can ask for a transmit. Terminate TLS in a reverse proxy
and keep the bind on `127.0.0.1`.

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
| `GET /` | name, version, radio, `mode` (`monitor`/`run`), route list |
| `GET /api/status` | version, radio, `monitor`, `events` (the cursor's starting point), per-slot counters + signal, duty used/budget |
| `GET /api/packets?n=&kind=&since=` | the event ring: newest-first, or by cursor |
| `GET /api/nodes?n=` | neighbours heard (MeshCore adverts, Meshtastic headers) |
| `GET /api/config` | the config file, redacted, plus `matches_running` |
| `GET /api/config/effective` | what the config *derives to*: dwell, preamble, sync word, coverage, CAD plan, duty, channel hashes |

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
  (same-directory temp + rename, preserving the file's mode) and answers
  `restart_required: true`. It refuses with `409 {"code":"secret_loss"}` when the
  candidate drops a secret the running config holds — override with
  `?allow_secret_loss=true` if that is genuinely the intent.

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

## What is deliberately not here

* No live radio control: no tuning, no dwell changes, no CAD sweep. The loop
  owns the chip; a config change is a restart.
* No active noise floor / RSSI sweep. An "RF survey" is the histogram of what
  arriving frames measured — the honest version of that number.
* No JWT. A single-tenant local daemon with one shared bearer token; the plan
  said JWT and this is the documented deviation.
* No SPA. `/` is a machine-readable index; the dashboard is the next piece.
