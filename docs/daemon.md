# Running the daemon

One process owns the radio. Everything else — the browser, `rmesh ctl`, a
script, the message bus — reads views the loop publishes and parks requests it
picks up between dwells. That is the rule the whole daemon is built around: no
other thread ever touches the chip.

The embedded dashboard is served from the same bind as the API, so a
`rustrepeater` install is a single binary and a browser.
[`web-api.md`](web-api.md) is the endpoint reference and the auth model.

## Modes

| Command | Does |
|---|---|
| `rustrepeater run <cfg>` | the relay: scan, decode, repeat |
| `rustrepeater monitor <cfg>` | receive and log only. The header says `[monitor]` and every slot's `tx` stays 0 while traffic is heard |
| `rustrepeater survey <cfg> [--seconds N]` | walk the `[survey]` grid; never transmits |
| `rustrepeater devices <cfg> [--probe]` | list and check every radio the config names |
| `rustrepeater replay <cfg> <script> [--relay]` | offline, no chip: inject a capture, print what the engine does with it |
| `rustrepeater tx-test <cfg>` | transmit a known frame and listen for it |
| `rustrepeater passwd [config.toml]` | hash an admin password; with a config, store it as `[web] admin_password_hash`, without one print the hash only. Takes the password from the terminal or a pipe, or `--password <pw>` |

`--seconds` bounds an unattended capture: the run stops itself and flushes
`[state]` on the way out. That is what it is for — do not wrap an unattended
capture in `timeout(1)`, which kills before the flush. `run --resume` is refused
at startup; only `survey` takes it.

The modes can switch each other from a running process: the dashboard's run
controls, `POST /api/mode`, `POST /api/scan/start` and `rmesh ctl scan-start` all
park a request, the loop leaves by its cooperative exit (state flushed, MQTT
goodbye sent), and the process `exec`s the new mode **in the same PID** on the
same ports, so a supervisor sees one continuous process. A scan window that
closes on its own returns to relaying; **a signal does not resume** — `docker
stop` and Ctrl-C ask this process to end.

## Stop semantics

A clean stop is the only way to get a complete record of a run: the seen-cache and
event-log tail are written by the **normal exit path**, and a run with `[mqtt]`
publishes its retained `online:false reason:"clean"` before it disconnects.

- `rmesh ctl shutdown` and the dashboard's Stop park the stop.
- **SIGTERM and SIGINT park the same stop** (`docker stop`, `systemctl stop`,
  Ctrl-C): state written, goodbye published, out in ~0.3 s.
- A **second** signal restores the default disposition and re-raises — exit
  `128+signum`, no flush. That is the escape hatch for a wedged run.
- `kill -9` looks like a crash to a broker, because the Last Will is what the
  broker publishes when a session drops.

## Companion socket

`[server] port` serves newline-delimited JSON on `127.0.0.1`: one-line requests,
one-line replies, packets and log lines pushed unprompted. `rmesh ctl` is its
client; the HTTP API is a second reader of the same views.

```sh
cargo run -p rustmesh-cli -- ctl status
cargo run -p rustmesh-cli -- ctl packets --n 20
cargo run -p rustmesh-cli -- ctl nodes            # the neighbours table
cargo run -p rustmesh-cli -- ctl send "hello from the socket"
cargo run -p rustmesh-cli -- ctl send --protocol meshcore --channel mychannel "hi"
cargo run -p rustmesh-cli -- ctl advert --protocol both      # one identity frame now
cargo run -p rustmesh-cli -- ctl advert --protocol meshcore --local   # the zero-hop form
cargo run -p rustmesh-cli -- ctl scan-start --minutes 20     # stop relaying, survey, come back
cargo run -p rustmesh-cli -- ctl shutdown
```

## The dashboard

Point a browser at `[web] listen`. Identities, slots, channels, the bus, the
node map, the survey grid and the config editor are all in the page, and a
config write applies itself: the route writes the file **and** parks the reload,
so the change lands without a second click (a `[[radios]]` fabric is the one
case that stages instead — one process owns every board).

Two things it will not do: it never round-trips the config file it
was served (that document has redacted secrets in it), and no endpoint ever
returns a key. The one credential is the admin password; it lives in
`sessionStorage`, so a closed tab forgets it. Serving the SPA costs no extra
files — `build.rs` embeds `ui/dist` in the binary, and a build without it
serves a placeholder page and keeps answering the API.

## Seeing the radio without a radio

`backend = "sim"` (`[radio.sim]` in config) runs the **whole** daemon — engine,
API, socket, bus — against simulated chips on a named in-process `medium`. It
always prints a loud `SIMULATED` banner. Nothing auto-detects it, so it cannot
happen by accident on a board; it just lets the read-only surfaces be
browser-tested with no RF.

```toml
[radio]
backend = "sim"
[radio.sim]
medium = "bench"
```

```sh
cargo run -p rr-daemon -- run my-sim.toml      # then open http://127.0.0.1:8080
```

## Capture and replay

`[capture] path = "…"` appends every heard air frame to a file in the `replay`
script format. Replaying it drives the real decode-and-relay path offline — no
chip, no air, and a `[[radios]]` config drives the bridge too:

```sh
cargo run -p rr-daemon -- replay cfg.toml capture.hexl --relay
```

`--relay` runs the relay queue instead of only printing verdicts; MeshCore
forwards get the `[mc_relay]` stamp. Each frame prints the engine's own log lines
and then one `[PASS]`/`[FAIL]` per `expect` the script carried, and the run ends
with a tally — `injected=… relay_queued=… mc_fwd=… mc_fwd_drop=… nodes=…` — plus a
`bridge replay: …` line when the config has `[[radios]]`. **`relay_queued`, not
`relayed`,** is the relay verdict: a replay has no radio to drain the queue with,
so `relayed` is structurally `0`. The relay decision needs the `[device] node_id`
the capture was taken with, because "is this frame from us?" is answered from it.
The committed
[`examples/airframes-live.hexl`](../crates/rr-daemon/examples/airframes-live.hexl)
holds live captures, including a real repeater's stamped copy of a frame, and a
test keeps it green.

`replay` grades our **own** decision — did we relay, dedup, skip, and with what
bytes — against a real capture. A peer *accepting* a frame of ours is a
different question:
[`tools/mc-advert-oracle/check.sh`](../tools/mc-advert-oracle/check.sh) compiles
the ed25519 from the pinned MeshCore source and asks that library's own verifier
whether our advert is valid. It needs no radio.

## A radio that goes away

A `USB disconnect` in `dmesg` with no error line is the cable or the power, not
the stack ([`hardware.md`](hardware.md)). The run does not die over it: the scan
loop stops touching the chip, publishes `radio-lost`, and retries the open every
second; `/api/status` carries the state, the attempt count and the last error,
and the log prints `radio-back` when it recovers.
