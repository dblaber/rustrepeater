> **This tree is the application half.** The `rustmesh-*` crates this
> file names are a separate repository (https://gitlab.com/corruptedstack/rustmesh at `mc-path-size`),
> so paths like `crates/rustmesh-meshcore/src/` are not here: read them
> as that repository's files. Everything under `crates/rr-daemon/`,
> `ui/`, `docs/`, `container/` and `tools/` is this tree.

# AGENTS.md — working notes for AI sessions

Read this first, then PLAN.md (design + roadmap + the verified-hardware
findings in §1.3). Do not re-derive what is written here; it cost hours.

## Project in one line

Linux LoRa repeater daemon: host-side SX1262 control over CH341 USB radios
(MeshToad), Meshtastic+MeshCore airframes, multi-slot CAD scheduler, axum
WebUI + embedded React dashboard.

## Current phase

Operator-requested work in flight lives in [`docs/TODO.md`](docs/TODO.md): read it
before picking anything up — it records what was asked, what the design has to
respect, and what is blocked on the operator rather than on us.

Phase 0 (hardware bring-up) **complete** — all `rspike` probes pass on
the dev host. Phase 1 (single-radio Meshtastic relay daemon): **TX AND RX
both verified on air 2026-11-22.** Monitor decodes live LongFast frames
(SNR matches gateway DB); tx-test heard csbo (!40893fb6) on the private
dmb channel plus an exact-length loopback of its own frame
(`[PASS] loopback echo`). RX fixes were: `0x00` pad fillers (0xFF kept
MISO disabled in RX), meshtasticd-exact unaddressed-read framing
(`[11 00 00]` spacer + exactly `out+read+1` IN bytes — 0x13/0x14 ARE
implemented; the old "unimplemented/wedge" verdict was our over-clocked
framing), IRQ clear mask 0x43FF, RSSI = −raw/2. Post-TX wedge is gone.
**Phase 4's backend is landed (2026-11-27)**: `[web] listen` starts an axum
REST + websocket API in a second thread (`crates/rr-daemon/src/web/`,
reference `docs/web-api.md`). The rule it is built around is the one this
project already lives by: **the scan loop owns the radio** — every read is
`server::Shared` (the same views `rmesh ctl` reads, via one `server::dispatch`
shared by both transports), and the only writes are the two parked requests
(`send`, `shutdown`) plus a config file write that answers `restart_required`
instead of pretending to retune a live run. Auth is **one shared credential, not**
JWT and not two secrets (2026-12-09: the bearer token `[web] token` / `token_env` is
**deleted**, not deprecated — a second door onto the same authority, compared
byte-for-byte, with no login screen and nothing on the dashboard that could rotate
it). The one credential is the **admin password**: `[web] admin_password_hash` (an
Argon2id PHC string), `admin_password_env` (names a variable), or `admin_password`
(plaintext, which makes `load` tighten the file to `0600`), in that precedence —
HTTP Basic with user `admin` or empty, `curl -u admin:…`, and
`?auth=<base64 admin:pw>` on the websocket handshake. **No credential is required**,
and a listener that holds none answers every request and ignores any credential
offered to it — refusing one there would claim an authentication the daemon never
performed. `rustrepeater passwd` prints a hash, and **`POST /api/config/password` is
the first route that changes a running daemon's own credential**: it requires
`current` once one exists, writes the hash through the one write path (`.bak`,
`0600`, `[redacted]` in `new_toml`/`diff`), and hot-swaps the `Verifier` with no
restart — so `restart_required` is false, and a page signed in with the old password
is locked out by its own success unless it adopts the new one. A file that still
carries `token = "…"` refuses to start with serde's field list **plus** a note naming
both removed keys and their replacement (`config::upgrade_hint`). A credential is
still *wanted* outside loopback, because `GET /api/config` serves the file (redacted
by key-name substring, and `apply` refuses `409 secret_loss` because that redacted
document cannot be round-tripped) — but `Config::validate` now only **warns** at
startup instead of refusing, because a credential over cleartext
authenticates without encrypting, so it was never what made a LAN bind safe.
**A refusal never challenges** (fact 47): `401` carries no `WWW-Authenticate`,
because a `Basic` challenge makes the browser open its own credentials dialog on
top of the dashboard's sign-in page — the operator was asked twice for one
password — and the schemes are named in `x-auth-methods` and the body's
`auth_methods` instead, which is what a script reads.
`LogEvent.seq` is a monotonic cursor that survives a restart (`Shared::restore_log`
restores the tail *and* the counter), which is what `/api/packets?since=` and the
WS `lag` frame depend on; the WS subscribes **before** reading the backlog so a
client sees each event exactly once. `/openapi.json` is hand-written and *checked*
(a test asserts the document's path/method set equals `web::ROUTES` and that each
entry answers). RSSI/SNR are a passive per-slot view (last/min/max + a 16-bucket
histogram; a failed packet-status read is skipped, never stored as 0 dBm) — there
is no active sweep endpoint, because that would be the HTTP thread doing radio
work. The SPA landed 2026-11-27 too (`ui/`, embedded by `web/assets.rs` —
`cargo run -p rr-daemon` serves the dashboard with no extra files): Vite +
React + TypeScript, hand-rolled CSS, routes `/` `/events` `/snoop` `/metrics` `/nodes` `/tx` `/slots` `/channels` `/config`. **`/api/config/slots` landed on top of
it** (`web/slots_api.rs`): GET answers the scan plan as editable per-slot drafts
with what each derives to (dwell, airtime, RX window, coverage — the same numbers
the banner prints), POST rebuilds only the `[slot]`/`[[slots]]` region of the file
from the plan it is given and answers the unified diff, `changed` and
`restart_required` — and writes nothing, because `apply` owns the `.bak`, the file
mode and the single write path. A key whose value did not move keeps the file's own text, so
posting a plan back untouched is a byte-for-byte no-op; a region interleaved with
another table is refused rather than flattened; and the candidate goes through the
same `Config::validate` (a MeshCore slot on `0x24B4` is a 400 that still carries
`new_toml` and the diff, because that is the text the operator has to fix). **The
base is the file on disk, not `api.running_text`** — `apply` writes the file and
never reloads the loop, so both handlers re-read the file, diff against it and
answer `matches_running` the way `GET /api/config` does (`false` = a restart is
pending); rebuilding from the startup text would put a replaced slot region back
over the operator's new file. A file that no longer parses falls back to the
running plan with a one-line `note` naming the error. See *The UI* below.

**The preset menu, the region filter and one-click starting plans landed
2026-12-02, and the slot route writes.** (1) `rustmesh-meshtastic::presets` holds every
named modem preset firmware ships, with the frequency derived from firmware's own
factory-slot arithmetic (`hash(primary channel name) % slots` over
`spacing + 2*padding + bandwidth`), and MeshCore's table carries a `region` too;
`GET /api/config/presets` merges both and derives `regions` from the rows, so a
region with no preset is never offered. **Region is view state only** — it is
never written into a draft or the file, and a slot that matches no preset opens
on `all regions`. (2) `GET /api/config/slots` carries `starters`: three one-click plans
(Meshtastic LongFast, MeshCore US standard, Meshtastic + MeshCore), each **resolved against
the file being rewritten** — a file arming `[mc_advertise]`/`[mc_relay]` gets a
MeshCore slot kept in every plan that would otherwise drop it (`added` says so),
because the validator refuses MC-less plans on such a file and a first click used
to error. `[nodeinfo]` keeps a Meshtastic slot symmetrically. A click fills
drafts and writes nothing; **Apply is not gated on Preview** — the route
validates, and requiring Preview first is what left a first-timer with a dead
button. A test pins every preset id and asserts the MC-armed case keeps its
MeshCore slot. (3) `POST /api/config/slots` **is the write**: it
goes through `config_api::write_toml`, answers `written`/`backup`/`changed`/
`restart_required`, writes nothing and answers `restart_required:false` when the
file already said it, and answers the candidate (no write, `written:null`) when
the run has no file. `/api/config/apply` stays the writer for arbitrary pasted
TOML; the slot plan no longer needs two calls.

**The channel table is editable, write-only, and gated (2026-11-28)** —
`POST /api/config/channels` (`web/channels_api.rs`), one route with an `action`:
`set` (the default; an upsert that appends a block when the name is new — this is
the only "add"), `rename` (moves the name, never the key) and `remove`. The rule
the route is built around is unchanged: **no endpoint serves a key**, including
the one that writes one. The read side (`effective.channels`, and
`effective.channels_file` from the file on disk — the editor's half, because a
write is pending until restart) carries only the channel hash (public air),
whether the key decodes, its byte length and which row a send signs with. A
Meshtastic `set` under a different name is `409 name_mismatch`, not a rename: the
name ⊕ key is the on-air hash, so `rename` is its own action, warns `old → new`
for MT and says nothing for MeshCore (hash from the secret alone). `remove`
answers `tx_default_changed` and names the successor row, or says that protocol's
sends are refused until a row exists. Candidates go through the same
`Config::validate`; a refusal is a 400 that still carries `new_toml`/`diff` and
leaves the file untouched; values move with `toml_edit`, everything else keeps its
bytes. `config_api::write_toml` is the single write path: `.bak` at `0600`, and a
document holding a key loses group/other bits (`0644 → 0600`) with a `warnings`
line — a slot edit keeps its mode, a key edit must not stay world-readable. The
peer gate is `[web] key_edits` (`"loopback"` default; `"any"` needs the admin
password — the only credential — and prints a startup warning), because a key typed into a
browser over cleartext is readable on the path — which is also why the dashboard
carries a strict `Content-Security-Policy` (`script-src 'self'`, no inline script).
`rename` and `remove` carry no key at all, and every refusal leaves the file
byte-identical.

**LoRa PHY failure viewer and metrics split (2026-12-20).** The overview's
**CRC/header failures** card opens `PhyFailureDialog`, backed by the separate
`GET /api/phy/failures` ring (`phy.rs`, `web/phy_api.rs`). The scan loop keeps
the FIFO bytes it already reads, plus IRQ/signal and best-effort framing; it
never probes a header-error buffer unconditionally because fact 18's stale-frame
risk applies. The dialog shows raw/header/payload hex and labels damaged header
addresses unverified, with known-neighbour names as claims and MeshCore hashes
as hashes. `stats.crc_err` remains the combined PHY-failure counter for the
existing frame identity; `stats.hdr_err` / `MetricBucket.hdr` are the header-only
subset, and Metrics has a dedicated CRC/combined + header-only trend. Empty,
short, failed-read and malformed frames all have explicit caveats.

**The snoop feed, metrics and the air pulse landed 2026-11-28.** `/api/snoop` +
`/api/snoop/events` (`web/snoop_api.rs`) are a second ring beside the event log —
`SNOOP_CAP = 5000` **structured** rows (`server::SnoopEntry`: airframe, slot, channel
hash and name, `kind`, `decoded`, `dup`, addressing/flood path, rssi/snr, plaintext),
pushed from the MT and MC RX paths beside the log line, because "which slot heard it"
and "was it readable" cannot be parsed back out of prose. Its cursor is its own (never
`LogEvent::seq`), it has its own fan-out (`Shared::attach_snoop_live`), and
`SnoopFilter`/`Shared::snoop_rows()` live in `server.rs` so REST, WS and tests share one
filtered walk. `/api/metrics?minutes=` (`web/metrics_api.rs`) buckets the engine's
since-start counters per minute (`METRIC_CAP = 720` ≈ 12 h, sampled in `set_stats`, not
persisted — a fresh run starts a fresh series rather than subtracting one process's
totals from another's). The identity every stack depends on is **`frames == mt + mc +
crc`**: per-slot `rx` counts every hearing the PHY reported, so CRC failures are a third
term and `mt = rx − mc_raw`; an earlier `mt = rx` put a MeshCore frame in two stacks of
one column. `decoded` is event-driven (there is no engine counter for decrypts) and
`neighbours` is a gauge — the value at the end of the minute, never a delta. On the
page: `/snoop` (newest-first, slot + channel chips, an explicit "encrypted — no armed
channel for hash 0x…" rather than a blank; retention incl. "all the daemon holds" in
`localStorage` `rustrepeater.snoop.limit`), `/metrics` (hand-rolled SVG in
`TimeSeriesChart.tsx`, no chart dependency, `binMinutes` capped at 240 columns with the
column width named in the caption, both endpoint caveats printed), and the overview's
**air activity** row (`AirActivity.tsx`), which pulses a mark for a heard frame *and*
for one this radio put on air — `tx`/`mc-adv` are on-air receipts,
`tx-err`/`tx-refused` count as failures beside the TX mark, never as a transmit.
Browser-verified on live air (RX LED hot, `air-flash` 0.26 s, 24 trail marks, rows
carrying an unreadable public `0x08` because only `dmb` is armed) and on two `rustmesh-sim`
boards (TX LED hot, decoded snoop rows, charts with positioned nonzero columns).

**The pulse now turns off, the neighbours table is sortable, and the live lists
follow (2026-11-28).** Three fixes around the same rule — *the page may only claim
what the daemon told it*. (1) The overview's RX lamp was lit ~100 % of the time
because it counted the event buffer's **backlog** (including the tail `[state]`
restored) as live traffic, and `LIT_S` was longer than this air's median frame gap
(~8.5 s over 210 measured frames), so it could never be *seen* to go out. The event
provider now publishes **`liveFrom`** — the highest `seq` read out of the ring (REST
seed, WS `backlog`, post-`lag` resync, all through one `asHistory()`) that live
pushes never advance — and every pulse, count and trail mark filters `seq >
liveFrom`; `LIT_S` is 2 s. Anything that reads the buffer as "now" uses that cursor.
(2) `Neighbour` gained `hops: Option<u8>` (relays on the **last** frame: MT
`hop_start - hop_limit` via `checked_sub`, MC `Frame::path_hops()`) and
`direct_seen: u64` (last zero-relay hear, `0` = never), both `#[serde(default)]` so
old state files load — and `/nodes` gained a sort picker plus a **direct-first**
checkbox, with the subtitle naming the order instead of claiming one. A hop pair
that cannot be read stays unknown and leaves both fields alone; RSSI is the *last*
frame's level (only SNR keeps best-ever), which is what the relayed-copy test asserts.
(3) One shared `useFollowScroll({edge, newest})` drives both live lists: pinned to
the edge rows arrive at (bottom for the oldest-first console, top for the
newest-first feed — and `/snoop` scrolls the *document*, so it passes no ref),
frozen while the reader is away **and** compensated for rows inserted above, resumed
by scrolling back or by a `Follow live` button carrying the unseen count. It
replaces the console's Pause/Resume **snapshot**, which hid arriving rows — a second
truth about what the daemon logged. See *The UI* below.

**Both airframes' published default keys are armed for RX, and a slot can now pick
its own rebroadcast role (2026-11-28).** (1) A repeater that only decodes traffic
whose PSK someone pasted in is deaf to the `DEFAULTPSK` traffic that fills this
air: `rustmesh-meshtastic::crypto::default_psk` expands a 1-byte PSK exactly like
firmware `Channels::getKey` (unnamed + PSK #1 is hash `02`, `"LongFast"` + #1 is
`08`, both pinned by tests) and `rustmesh-meshcore::channel::PUBLIC_SECRET` is the group
secret every client ships (on-air hash `0x11`), with `hashtag_secret()` deriving
`sha256("#name")[..16]` for hashtag channels (`#test` → byte `0xd9`, recorded as
`key.derived: "hashtag-sha256"`). These are armed for RX behind
`[relay] default_channel` (default true) under one rule: a *published* key may be
tried against a hash no operator row covers, and an operator-supplied key never may
be. The **unnamed Meshtastic default (`02`)** stays RX-only and the one TX
exception on that airframe is a separate built-in `LongFast` row (PSK #1, hash
`08`) that `Config::tx_channels()` appends unless the file's own row already is
that channel (same name and PSK #1), so a caller can POST `channel:"LongFast"`
explicitly. **MeshCore's `Public` is no longer RX-only (2026-12-08, see the
paragraph below this one).** The remaining RX-only defaults live outside
`effective.channels` as `effective.default_channel` (the editor's half
reads the file), are suppressed when the file's own row *is* that key, and
`SnoopEntry.tried_default` is what lets the feed say "the default key didn't open
it either" instead of a bare `encrypted`.
Key *usability* errors stay **out** of `Config::validate` — putting them there
broke `every_example_config_loads` through `config.fabric.toml`'s placeholder PSK —
so they surface from `Config::mt_keyring()` at startup and as `key.ok`/`key.error`.
(2) `[relay] role` is still the plan-wide default, but `Slot.role` (the
**thirteenth** slot key) lets one radio play different parts on two airs.
`Slot::role(plan)` is the one resolver, `slots_api::canonicalise()` the one place a
spelling is normalised (both the preview and the rewrite call it), and
`role_view()`/`role_row()` answer `role: null` for MeshCore rather than printing a
role MeshCore does not have — and a `role` on a MeshCore slot stays **in the file**,
`warning:`-ed at startup, never silently erased. `handle_rx` uses the slot's role
for the dupe verdict and the rebroadcast delay, bridge shifts take `run.mt_role`,
and the banner prints `role router_late (slot)` beside `role client`. The API
answers the resolved value plus `role_source` (`"slot"`/`"relay"`) on `/api/config`,
`/api/status` and `/api/config/slots` (top level of each view row, *not* inside
`effective`, which is the physical derivation) — see *Meshtastic role* in
`docs/web-api.md`.

**A MeshCore send no longer needs a `[[mc_channels]]` row (2026-12-08, operator
report: "couldn't transmit meshcore default, it says channel not defined").** The
bench's own `config/bench-hw.toml` has never had a `[[mc_channels]]` table — every
MeshCore proof in this file is RX, relay and advert — so `engine::mc_send`, which
resolved its key solely from `cfg.mc_channels.first()`, answered *"meshcore TX has
no channel"* while the run had already armed and printed the group key every
MeshCore client ships. Meshtastic had been given a built-in `LongFast` TX row for
exactly this case; MeshCore never got its twin. It has one now, and the reason it
*may* have one is a protocol fact rather than a convenience: a Meshtastic hash is
`name ⊕ key` and the name never travels, so the published PSK is a fallback tried
against hashes it cannot name and naming it in a send would identify no channel —
whereas MeshCore's hash is `sha256(secret)[0]`, so `Public` **is** one addressable
channel (`0x11`) with a name. `Config::tx_channels()` appends the built-in `Public`
row (`builtin: true`, `index: -1`, `is_tx_default: true`) unless a file row already
*is* that key (`configured_is_public_mc`: the hash alone, since the hash is the key
alone), `engine::mc_egress(cfg, asked)` is the one resolver for both the socket and
the HTTP transport — an asked name wins, else `mc_channels[0]`, else `Public` — and
an operator row always outranks the built-in, so this widens what a send *can* do
without changing what an existing file does. `[relay] default_channel = false`
removes the fallback outright, which is the operator's off switch and is the only
case that still refuses; the refusal now says so (`…; this run can send on none`)
instead of reading like a missing-configuration bug. Two surfaces had to move with
it or they would have denied what the engine now does: `effective.channels` serves
the `Public` row (so `/tx` offers it and the `/channels` egress badge counts it) and
`effective.default_channel.meshcore.is_tx_default` answers `true` exactly while the
file has no MeshCore rows — the card that said "receive only" over both published
keys now says it per row. `remove` of the last `[[mc_channels]]` row warns that the
egress has moved to `Public` rather than promising that sends are refused. Grade:
`cargo test -p rr-daemon` 537 green, plus a live `backend = "sim"` MeshCore-only run
with no `[[mc_channels]]` — `POST /api/send {"protocol":"meshcore"}` answered
`channel:"Public", channel_hash:"11"` and the log printed
`tx mc GRP_TXT [Public] hash=11 … mode=0x20 irq=0x0001`, while the same file with
`default_channel = false` parked the request and the loop logged the refusal.

**The overview's Events card was counting other processes' work, and the relay
funnel had an uncounted term (2026-12-08, operator question: "why is events and
number TX such a delta if it's repeating?").** `GET /api/status`'s `events` is the
**cursor** — `Shared::events` is the monotonic `seq` counter `restore_log`
deliberately carries across a restart so a `?since=` poll stays valid — and
`Dashboard.tsx` printed it under the caption *"captured this run"*. The bench's
tail of its own `[state]` settles it: at `t=19 845 s` of the current run the cursor
was 57 426, while 0.155 events/s × 19 845 s is ~3 071, so **~51 900 of the 54 182
shown belonged to earlier runs** whose tails `[state]` handed forward. Reproduced
offline: a state file seeded to `seq = 54 002` restarts showing
`events: 54 002 / events_this_run: 0`, and one send later `54 003 / 1`. `Shared`
now keeps `restored` (the cursor `restore_log` found) beside `events`, answers
**`events_this_run`** on `/api/status`, and the card reads it with the caption
*log lines this run has written* — falling back to the cursor, and saying so in the
caption, for a daemon older than the field. The other half of the operator's
question was a real gap, not a misreading: under `role = client` a duplicate does
not merely fail to add a transmit, it **pulls the queued relay back out of the TX
queue** (`fw:src/mesh/FloodingRouter.cpp:52-58`), and that number was counted
nowhere — the bench's tail reads **37 hearings → 19 distinct packets → 17 relays
queued → 13 on air**, and the missing 4 were cancellations. `Stats::relay_cancelled`
(the counter, beside `dup`/`skipped`), `StatsView::relay_cancelled`, and the TX
card's four-term caption (`N failed · N yielded to another node · N duplicates · N
not ours to repeat`) close it; `docs/web-api.md` gained a *Hearing vs. transmitting*
section with the funnel table. The delta itself is correct behaviour for a
single-radio `role = client` repeater: most hearings are copies of frames already
repeated, `skip`ped ones, or CRC failures, which is why 977 RX → 244 TX is ~4
hearings per transmit on this air. Graded on the rendered page in headless Chromium
at 320/360/390/1440 px — both captions render, no horizontal overflow, no clipped
`.n`, no card overlap — plus 538 `rr-daemon` tests green, one of them new
(`a_duplicate_cancels_the_queued_relay_and_is_counted`, which also pins that a
`role = router` run keeps its relay and so reports `0` forever).

**The two identity broadcasts are now toggleable, the daemon publishes MQTT, and
it containerises (2026-11-29).** (1) `POST /api/config/adverts` (`[mc_advertise]`)
and `POST /api/config/nodeinfo` (`[nodeinfo]`) are the first routes in this codebase
where **one route is the other one's guard**: `path_hash = "auto"` stamps a MeshCore
forward with the advertising identity's own key prefix (fact 29), so disabling the
advert would silently destroy the relay's stamp — the write is refused, and the only
route that can answer that question is `[mc_relay]`'s writer, which therefore checks
it too. One module (`web/advert_api.rs`), one body shape, `plan()` the one place a
slot name is resolved; interval floors (60 s / 3600 s) and MeshCore/Meshtastic name
rules are enforced at the route *and* in `Config::validate`. `key` is a **filesystem
path**, never a key, so these routes are deliberately **not** gated by
`[web] key_edits` (the gate exists to stop a secret crossing a cleartext link, and no
secret is in the body) — but a file that no longer parses is refused **before** any
value rule, so a browser tab's stale draft reads as a parse refusal instead of
silently overwriting an operator who edited the file by hand. (2) The identity the
API answers is the identity the loop is **using** (`server::IdentityView` beside
`set_stats`, pushed from `engine::push_identity`): `/api/status` gained an `identity`
block plus `now` (the clock `next_epoch` is a countdown against), and both
`/api/config`'s and `/api/config/effective`'s `effective` block carry `nodeinfo` (the
same `identity_view`, so the two routes cannot disagree about which `[nodeinfo]` is
armed). `effective.channels_file` — the editor's half, read from the file because a
write is pending until restart — is on **`/api/config/effective` only**, because that
is the shape the `/channels` page reads. (3) `[mqtt]` publishes
`status` (retained, and the Last Will), `rx`, `tx`, `metrics` over a **hand-rolled
MQTT 3.1.1 codec** (`mqtt_proto.rs`, std only — no new dependency for a protocol this
small), from a thread that is a *reader* of the same `Shared` the web API reads; the
bus's `identity` block carries only `sent`/`next_epoch`, because a topic any LAN host
can subscribe to is not where a node's name or key path belongs. See `docs/mqtt.md`.
(4) `Dockerfile` + `docker-compose.yml` (`radio` and `sim` profiles) with the seeds as
repo files (`container/*.toml`) so `every_example_config_loads` — which now walks
`container/` as well as `examples/` — refuses to ship a seed that carries a secret.
**At the time none of that could be verified — the session had no route to the
docker daemon** — and `docs/containerization.md` said so instead of implying
otherwise. Both build paths are measured now (2026-12-14): the development
workspace's `cargo build` branch, and the published tree's `cargo install --git …
--tag …` branch, built from a clone of the published repository into an image whose
`/usr/local/bin` holds `rustrepeater` and `rmesh`. That run also corrected a claim
six shipped files were making: an `[web] admin_password_env` naming a variable that is
**not in the environment** is a refusal whose scope is the *listener*, not the daemon —
`web::start` fails, the log prints `web API disabled: …`, the radio keeps scanning, and
the container reads `healthy` for minutes because the healthcheck deliberately probes
the companion socket, with the published port answering `Connection reset by peer`. A
`[web]` table that names **no** credential is the opposite case: the API opens to
anyone who can route to it. The healthcheck cannot tell those apart, so the log line is
the only tell, and `--profile radio` with no variable is a dashboard-less container,
not a refused one.
(5) The one thing a bus publisher cannot leave to chance is **the order of its own
exit**: `mqtt::start` hands back a `Publisher`, and the scan loop's last act — after
the final `flush_state` — is `publisher.finish(GOODBYE_GRACE)` (2800 ms), which waits
for the retained `online:false reason:"clean"` PUBLISH to reach the broker *before* the
session sends DISCONNECT. Exit first and the broker sees a socket closed with no
DISCONNECT and publishes the Last Will over our own statement: an honest `shutdown`
recorded as a crash. Measured both ways against mosquitto 2.0.22 (`reason:"clean"`
after `ctl shutdown`, `reason:"connection-lost"` after `kill -9`); the same ordering is
pinned offline by `mqtt::tests::a_clean_stop_publishes_the_goodbye_before_it_disconnects`
against a stub broker that answers CONNACK and PubAck. A `[[radios]]` fabric runs one
publisher per member, each with its own topic level and — because MQTT-3.1.4-2 evicts a
duplicate identifier — its own client id; `[mqtt] client_id` is honoured only by a
single-radio run, and the fabric case warns instead of silently colliding.

**(6) A supervisor's stop is now the cooperative stop (fact 41)**: SIGTERM and
SIGINT park `engine::Stop` (`crates/rr-daemon/src/signals.rs`), so `docker stop`,
`systemctl stop` and Ctrl-C all write `[state]` and let the publisher say its
good-bye before DISCONNECT — measured **305 ms** signal→exit, inside docker's 10 s
default. A **second** signal restores `SIG_DFL` and re-raises (exit `128+signum`),
which is the escape hatch and the one thing that still skips the flush. That is what
makes the container story real rather than nominal: before it, `docker compose stop`
was a crash by fact 40's own definition. `tools/mqtt-smoke/run.sh` is the live grader
for the whole bus + identity + stop story — it needs a broker on `$BROKER`, prints
`N checks / N failed`, and pkills the daemon between phases because the CLI has no
`--pid-file`. **(7) The publisher now reports its own connection** —
`GET /api/status` answers an `mqtt` block (`server::BusView`: `configured`,
`connected`, `broker`, `client_id`, `publishes`, `since_epoch`, `last_error`, `note`)
so `[mqtt]` silence is explainable from the API instead of only from a log that
nobody is watching: the connection fields are pushed by the publisher thread at
CONNACK / failed connect / clean DISCONNECT, `publishes` is a `Shared` atomic it
bumps after each accepted row, a start that never spawned a thread answers the
row from the table itself (`bus_view_off`), and `last_error` survives a reconnect
because *why* is the operator's question. No field can carry a credential — the
table's only secret is the **name** of an env var (fact 42).

**A fixed position is a broadcast with its own timer, and the two airframes do not
carry it the same way (2026-12-05).** `[position]`
(`lat`/`lon`/`alt_m`/`interval_s`/`precision_bits`/`slot`) is armed **off** unless
the file says; `POST /api/config/position` (`web/advert_api.rs`, `Target::Position`)
is its write path and answers `restart_required` like every other config write.
What rides the air is `position.rs`'s concern, and it is not one frame: Meshtastic
sends a separate signed `POSITION_APP` (port 3) with a **new packet id each time**
(`NodeDB` dedups ids, so a restart must not re-use one — persisted in `[state]` as
`position: {sent,last_id,next_epoch}`), while **MeshCore has no position packet at
all** — the pair lives inside the signed advert's `app_data`
(`createSelfAdvert(name, lat, lon)`, deg×1e6, no altitude field), which is why
`advertise.rs::from_config` reads `cfg.position.lat_lon_e6()` when the table is on.
Two firmware facts are not optional: a **stationary** position is raised to
`default_position_stationary_broadcast_secs` (**21 960 s** = 6 h + one dedup tick),
so `FixedPosition::effective_interval_s` is the number that goes on air and the
file's smaller value is kept rather than refused; and `precision_bits` above **15**
is refused on a publicly-decryptable channel
(`MAX_POSITION_PRECISION_PUBLIC_KEY`) — per channel, not the whole run. Two bugs
took a debug session each, the same shape: the `Ok` arm of the position TX never
wrote `run.pos_state`, so `flush_state` saved `sent: 0` beside a real burst and the
*same* packet id survived to be re-sent after a restart; and the boot push passed
`position: None`, so the dashboard's card stayed absent until the first frame a run
happened to send — the position-less `push_identity` was deleted rather than kept
as a trap (facts 38's rule, one scheduler over). **`POST /api/advert`** is the
on-demand sibling of those timers (`protocol: "meshcore"|"meshtastic"|"both"`,
parked as a `Shared` request; 409 `monitor`/`survey`/`not_armed`), and
`IdentitySide.last_epoch` is what lets `/` print `last sent 12 s ago` beside
`next in 3 h 59 min` — a `null` stamp after a restart is honest, because only the
schedule persists and a run that has not sent says so instead of guessing.

**Every scheduled broadcast is configurable, the default is twelve hours, and the
dashboard can now change its own password (2026-12-09, operator ask: "add a way to
configure advert thresholds … defaults 1 every twelve hours. Position … one every 12
hours").** Three things landed, and the interesting one is the third.
**(1) One default, three tables.** `config::BROADCAST_DEFAULT_INTERVAL_S` = 43200 is
what `[mc_advertise]`, `[nodeinfo]` and `[position]` arm when the file says nothing.
It replaced three unrelated numbers that no operator had chosen — advert **7200** (2 h),
nodeinfo **14 400** (4 h), position **3600** (1 h, firmware's client-side
`default_broadcast_interval_secs`) — and the bench's own explicit `interval_s = 7200`
is untouched, because a file's value always outranks the default (that precedence is
what `every_scheduled_broadcast_defaults_to_twelve_hours` asserts *beside* the
default, so the two cannot be confused for each other). The floors stay where they
were (advert 60 s, nodeinfo 3600 s) and `MAX_INTERVAL_S` = 2 592 000 (30 days) is the
ceiling all three routes refuse past.
**(2) The range is served, never copied.** `summary()` answers
`interval_min_s` / `interval_max_s` / `interval_default_s` per table from the same
constants the routes validate against, so `ui/src/components/IntervalPicker.tsx` has no
number of its own; a picker with a hard-coded floor is a picker that offers a value the
server answers 400 to. `[position]`'s `interval_min_s` is **1** and its
`interval_floor_s` is 21 960 — deliberately different numbers, because firmware raises
a *stationary* position rather than refusing a small one, so refusing 60 s in the editor
would be wrong twice over (the write is legal, and the frame goes out on the raised
timer). `every_table_publishes_the_range_its_route_takes` pins the served value against
the route's constant, which is the only way those two cannot drift.
**(3) `effective` grew the file's half of all three tables.** `mc_advertise_file` /
`nodeinfo_file` / `position_file` describe the file; the plain keys describe what this
run armed; after a cadence write they **disagree until restart**, and an editor reading
the armed half would show the operator the same 12 h they started with — a dead button
with a green checkmark. `channels_file`/`mqtt_file` already worked this way; the
identity tables had not, and this was the bug the picker exposed.
`the_identity_halves_separate_the_file_from_the_armed_run` pins all three values that
disagree at once (file 3600 / armed 43200 / on-air 21960). Verified on air: a
`[mc_advertise] interval_s = 60` run put adverts at `t=0.000s` and `t=60.002s` with
`ts` 60 apart and `mode=0x20 irq=0x0001` on both (fact 32's receipt), `[nodeinfo]
interval_s = 3600` fired at t=28 s, and `[position] interval_s = 60` armed as
`every 21960 s` and still transmitted at t=0.106 s. **(4) `POST /api/config/password`**
— see the auth paragraph above — is the reason `ui/src/components/PasswordCard.tsx`
exists: setting a password used to require a shell on the radio's host, which is
exactly what an operator holding a phone does not have.

Modular refactor + protocol-layer crates (`rustmesh-meshtastic`, `rustmesh-meshcore`,
`rustmesh-radio`) and the `rmesh` one-shot tool are done and pushed. **Phase 2
started:** first finding — CAD appeared absent (fact 13; **retracted
2026-11-27, it was our own SetFS byte**), so Phase-2 multi-slot scan used a
time-sliced RX dwell (PLAN §1.3-17); a CAD_RX scanner is now possible. 2b multi-slot
engine + 2c MeshCore RX codec are landed (`rustmesh-meshcore`: framing, dedup
hash, AES-128-ECB group channels; MC air facts in PLAN §4). MC relay TX
stays opt-in (`[mc_relay] enabled`, and `path_hash` is mandatory — fact
20); it is now verified on air (see below). **`[mc_relay] same_slot` landed
2026-11-25:** `mc_egress_slots` used to exclude the ingress slot outright, which
made a **one-radio MeshCore repeater impossible** — every real MC repeater is
single-radio, so the stamped copy has to leave by the air it came from. Off by
default, because that direction is the classic storm shape; with it on, our own
copy comes back as `mc dup` (the packet hash is recorded the instant we hear a
frame), so the loop stays bounded. MC params
are now live-confirmed bidirectionally (params 2026-11-24, and 2026-11-25 10:28Z
with a real client both ways — their `dmb` text decoded `mac=ok` at SF7, their
phone displayed our `mc-send`): 910.525 MHz /
SF7 / BW62.5 / CR5, sync **0x1424**, preamble **32**, **LDRO off** —
MeshCore's shipped region preset (the same net ran SF11 earlier that day:
facts 16/17; long-form radio doc `docs/low-level-radio.md`).
Phase-2 infra
landed: companion socket `f153ce2` (newline-JSON status/packets/send +
`rmesh ctl`), state persistence `fd1a9d2` (seen-cache + event-log tail,
atomic flush, restore at start), MC RX-side relay helpers `ecc1734`
(seen-ring dedup + advert logging in the engine; flood loop-guard
helper). User-side RX/TX confirmation is DONE live on both airframes; the
CLI is now symmetric per protocol (`mt-send`/`mc-send`,
`mt-listen`/`mc-listen`, presets in `args::Proto`) and README.md documents
usage. Per-slot duty accounting, `[neighbours]`, opt-in `[mc_relay]` and
advert logging landed (`803c544`); device selection + the UNTESTED `rustmesh-spidev`
backend (`c3f881a`); the `devices`/`probe` detectors (`579aeec`). **Scope decision 2026-11-25
(operator):** the normal deployment is **one radio scanning multiple presets**; a
second physical radio is a nice-to-have and is **out of scope** — the fabric stays
in the tree (offline + `rustmesh-sim` tested) with nothing further scheduled against it,
which also removes the last roadmap item that needed hardware we do not own.
**A one-radio MeshCore repeater is now tested end to end** (2026-11-25,
`engine::tests::a_one_radio_meshcore_repeater_repeats_on_the_air_it_heard_stamped`):
a `backend = "sim"` daemon with one MeshCore preset, `[mc_relay] same_slot` and
`path_hash = "auto"` against a seed file the test writes, a peer group text injected
on that preset, and the copy graded by byte equality with
`forward_for_relay(frame, keys.path_hash())` — which is itself pinned to two real
repeaters' captured copies. That is the deployment shape this bench can physically
be, and until now only its pieces were tested. Its expected log lines are the ones
we want to see on air: `mc GRP_TXT … slot meshcore-us` then
`mc fwd GRP_TXT -> slot meshcore-us len=38 hops=1 stamp=<our node id>`.

**MeshCore TX IS NOW PROVEN RECEIVED** (2026-11-25, fact 31): thirty seconds after
the sync-word fix the bench advertised as node `7d1b09` and both other repeaters
re-forwarded our advert (`11 01 b4 …`, `11 01 35 …`, payload verbatim) — so our
MeshCore TX reaches the net and shipped firmware accepts our signature. The bench runs
one MeshCore preset with `[mc_relay] enabled+same_slot+path_hash="auto"` and
`[mc_advertise] interval_s = 900`, `adverts = true`, and the engine prints
`mc tx-witness` whenever a peer stamps on top of us.

Phase-3 work is now single-radio multi-preset quality: RX coverage across slots,
dwell tuning per preset family, MT relay + `[mc_relay]` + `[mc_advertise]` armed
together on one slot plan, and `rustmesh-spidev` on real hardware (an SBC hat *is* the
one-radio scenario). **Phase 3
started:** multi-radio fabric — `[[radios]]` + `radio = "<name>"` on slots,
`Config::per_radio()` derives one single-radio Config per radio so the proven
scan loop runs N times unchanged; `fabric.rs` = one task per radio + one bridge
task over bounded non-blocking channels; `bridge.rs` = the cross-radio policy
(4 guards, digipeater hop rewrite, MC cross-radio opt-in). Policy and fabric are
verified offline and by live smoke test with the 2nd adapter absent; **two
physical boards on air together is deferred, not remaining work (scope decision
above).** **MC relay TX is now
verified ON AIR** (2026-11-24, `[mc_relay] enabled`+`path_hash` window): three
`mc fwd GRP_TXT hops=1/2`, slot 1 `tx=3 tx_ms=942 tx_err=0`, each copy exactly
1 byte longer than its ingress frame (fact 20), predicted byte-for-byte by
`replay --relay` first. A 31-min passive capture then proved the net mirrors us
(`🦊 Corruptedstack Rep` advert `node=b40142`, `mc dup … len=38` copies of every
`len=37` text) — and why a *client* never sees those copies: the packet hash
excludes the flood path, so its own `wasSeen` gate drops them. **`rustmesh-sim`
landed** (fact-free lab backend): a `LoraBus` whose far end is another simulated
SX1262 on a named in-process `medium`, selected ONLY by `backend = "sim"`
(`[radio.sim]`/`[[radios.sim]]` = `medium`/`node`/`speed`), never auto-detected,
loud `SIMULATED` banner; it keeps the arming/sync/RX-Done-gating rules so the
fabric test means something. That unblocked the end-to-end fabric test: two
simulated boards run the real `fabric::start_stop`, a frame injected at `up`
leaves `down` hop-decremented + `relay_node`-stamped with the payload verbatim,
and both then dedup the copies that come back (one TX each). The MeshCore fabric
tests run on two boards on **different frequencies** (the air model matches
frequency, so a copy cannot be heard back): `mc_shift = true` emits one byte
longer with our path hash appended, `mc_shift = false` emits nothing, and with
`[mc_relay] path_hash` unset the copy is **dropped** rather than put on air.
Clean teardown is
now cooperative, not a signal: `engine::Stop` is read at the top of the scan loop
(one handle shared by a fabric) and both `rmesh ctl shutdown` and
`--seconds <n>` set it (`Stop::request_after`), so the loop leaves via its normal
exit path and still does the final `flush_state` — which is why an unattended
capture is bounded with `monitor cfg.toml --seconds 25200`, not `timeout(1)`.
**Advert identity landed 2026-11-25** (fact 23): `rustmesh-meshcore::identity` signs and
verifies MeshCore adverts (our verifier accepts a *live captured* repeater advert,
which cross-validates the layout and the curve against shipped firmware),
`rmesh mc-advert` originates one from a `0600` seed file, and `[mc_advertise]`
schedules them in the daemon — strictly increasing timestamps persisted in
`[state]` (a peer drops a re-advert that is not newer), monitor mode refuses them
even when configured, and a `[[radios]]` fabric must name `slot` so one identity is
not advertised N times.
Verified offline end-to-end twice: `tools/mc-advert-oracle/check.sh` (MeshCore's own
ed25519 accepts our advert and a live captured one, and rejects a 1-bit-tampered
copy), and a `backend = "sim"` daemon run of `[mc_advertise]` that created the key
0600, put the advert on the simulated air at 723 ms, logged `mc advert node=…
ts=… len=116 airtime=…`, showed it on `ctl packets`, and after a restart inside
the interval did **not** advertise again (state: `last_ts`/`next_epoch`/`sent=1`).
The bench's identity is node `7d1b09`, name **"rustrepeater bench"** (confirmed
with the operator), key `~/.config/rustrepeater/mc-identity.key` — and that is now
also the *default* path for both `mc-advert` and the daemon; a relative default
had written a private key into the repo root. **CONFIRMED ON AIR 2026-11-25 21:15Z**:
after a physical replug, `rspike` printed 6× `[PASS]` (TxDone in 563 ms), a 30 s
`mc-listen` at the standard preset heard nothing (`rx=0 phy-err=0` — not even a
preamble; fact 21, silence is not evidence), and one `mc-advert` as node `7d1b09`
name **"rustrepeater bench"** made a **new node appear in the operator's MeshCore
app**. That is shipped MeshCore firmware accepting one of our frames as an
identity — signature verified, contact stored, name rendered — which is precisely
what a forwarded flood copy can never show (facts 20/23). The radio had been off
the bus since a clean disconnect at uptime 8068 s; see fact 26 for why that is not
a driver bug.

**The MeshCore relay gap is explained (2026-11-25 evening, fact 32).** Our forwarded
copies had never been received *anywhere* while our own texts and adverts are copied by
both repeaters, and the reason is a mode bug, not the wire format: the relay queue
issued `SetTx` straight out of the RX dwell (the scan loop re-arms RX every iteration,
and the queue re-tuned only on a *slot change*), this clone ignores SetTx from RX, and
`tx_frame` still returned `Ok(())` because the airtime guard, not TxDone, is its
completion condition (§1.3-16). `tx_frame` now does `standby_rc()` first like RadioLib,
the queue re-asserts the slot's frequency and LoRa parameters through `tune_for_tx`, and
`rustmesh-sim` refuses SetTx from RX so the rule has a failing-test proof. `rspike` 6x
`[PASS]` afterwards. The witness for the fix on air is `tools/mc-node-watch` (a second
MeshCore node's WebSocket companion bridge at `<witness-host>:8765`, read-only): it records
every frame that node's radio receives, flood path included, and it is the instrument
that measured zero `path=7d` copies before this fix — including our own texts and both
repeaters' copies of the same frames, which is what ruled out timing, stamp value and
     CONFIRMED ON AIR 2026-11-26 08:32Z: three relayed third-party texts, each
     `on air ... mode=0x20 irq=0x0001 f=15017d...` and the node at `<witness-host>`
     logged two `path=7d` records; the operator's app counted 3 repeats. The
     standing config now runs `[mc_relay] contention = true` (fact 32's follow-up
     on timing).

Remaining Phase-2 items are listed in PLAN.md §4 (spidev on real hardware,
yayrf-sim cross-check needs the absent repos — `rustmesh-sim` covers inject→expect
meanwhile): the round-robin
MT+MC verify and "MC decode inside the live scan loop" are DONE — one scan loop
relayed MT frames and decoded MAC-ok MC group texts in the same run. **3c
landed:** `replay` now drives the bridge for a `[[radios]]` config (dry, so the
decision is the product; `engine::ingress_frame` + `Config::radio_slot_of` are the
two hooks that made it the same code path as the live loop). Its first
real-capture run showed the default channel guard was too strict for this bench:
the air is all public channel (`ch=08`) while `[channel]` is `dmb` (`0x78`), so 42
offers → 0 grants, all `channel`; the guard is now
`[bridge] mt_require_channel` (default true) and with it off the same capture
gives 31 grants / 15 ledger dedups (full 592-frame capture: 402 offered, 295
granted, `seen=105`, and the two live MC adverts declined `wrong_proto` because
`mc_shift = false`). **Overnight passive capture** (7 h, monitor,
`tx=0` throughout): 589 Meshtastic + 3 MeshCore frames banked, 130 nodes, 73
CRC-failed frames — and MeshCore came back on the **SF7** slot at 07:54Z and
09:54Z (SF11 slot: nothing all night, fact 16 again). Two of those three frames
are a live repeater advert and its stamped copy, now
`examples/airframes-live.hexl` (hand-curated, unlike the `gen-frames` output in
`airframes.hexl`) and green under `cargo test` as
`live_capture_fixture_is_green`. **Both airframes are now peer-confirmed by a
real device (2026-11-25):** a Meshtastic bot on the private `dmb` channel answered
our `ping` and addressed our node id (fact 22), and a MeshCore client rendered our
text while its app counted the two repeater copies as one bubble (fact 20 — both
repeaters now named: `0xb4` Corruptedstack Rep, `0x35` Deadc0de).
That overnight capture also
caught a rot bug: `examples/config.scan.toml` had a duplicate `dwell_ms` and did
not parse at all, so `Config` now has `every_example_config_loads`, which parses
**and** validates every committed example.


**PHASE 3 IS DONE except `rustmesh-spidev` (backlogged, no hat on the bench).**
Single-radio multi-preset quality landed 2026-11-27:
- **3a RX coverage is quantified, honestly.** New `coverage.rs` computes each
  slot's usable window (`dwell − airtime` of a 128 B frame), the plan cycle
  (`Σdwell + 15 ms/switch`), and `coverage% = window/cycle`; `relay_run_stop`
  prints the table at startup and WARNs when a slot's window is 0 (dwell shorter
  than the frame it expects ⇒ blind whatever the switch order). It is a model,
  not a sim hit-rate: the loss is structural (a frame starting in the last
  airtime of a dwell is lost), and a longer dwell trades one slot's share for
  another's — the point is to *state* the number, not to claim it away.
- **3b dwell is derived per family, and `rx_timeout_s` is wired.** `Slot.dwell_ms`
  is `Option<u64>`; unset ⇒ airtime(128 B) + 250 ms headroom, floored at 500 ms
  (SF11/250 ⇒ 2250 ms, SF7/62.5k ⇒ 1047 ms). The old flat 1500 ms was blind for
  SF11 Meshtastic. `[relay] rx_timeout_s` (default 10 s, `0` = infinite) now arms
  finite RX windows; the scan loop re-arms in the idle branch **standby-first**
  (SetRx from RX is ignored by this clone, the fact-32 mode rule) so the radio is
  never left deaf after its window expires.
- **3c the combined plan is armed and verified.** MT relay + `[mc_relay]` +
  `[mc_advertise]` on one scan plan (`examples/config.combined.toml` template;
  operator's real secrets in gitignored `*.local.*`), with MT 909.375/SF11/250
  and MC 910.525/SF7/62. The offline harness needed one fix to grade it:
  `replay` now resolves `path_hash = "auto"` from an existing identity file
  (read-only; it never creates a key), so an `auto` config's MC forwards are
  exercised offline. A local combined config replays green: MT relay queued,
  `mc fwd GRP_TXT`/`ADVERT … stamp=7d1b09`, echoed copies dedup. **On air**
  (90 s + 130 s runs): both slots scan (`sw=0x24B4` and `0x1424` on the banner),
  coverage table prints `cycle=3327 ms … 7.5%/slot @128 B`, and the signed advert
  leaves from the MC slot with `mode=0x20 irq=0x0001` (a real 121 B / 760 ms
  burst) while the plan scans the MT slot too. No peer copy of the advert was
  heard in the 120 s combined window — expected: in the single-slot standing run
  every advert was witnessed (`mc tx-witness ADVERT … path=35`) ~2.8 s after TX,
  but under the 2-slot scan that copy can land on the MT dwell, and silence is
  never evidence (fact 21). Repeating the two separate relay proofs (MT on the
  dedicated 909.375 air, MC on the SF7 net) belongs to the operator's phone.
  **3d the CAD scanner landed and is verified on air (2026-11-27).**
  `[relay] scan = "cad"` replaces the time-sliced dwell with yayrf's shape:
  `cad.rs` sizes one probe per slot (RadioLib's 4 symbols above SF9, halved
  costliest-first until the cycle fits the shortest preamble — MT 2 + MC 2 ≈
  54 ms under MC SF7/62.5's 65.5 ms), `cad_visit` runs `SetCadParams 0x88` +
  `SetCAD 0xC5` from `CadStart::Current` with **RXEN HIGH** (the FEM RX enable
  is low outside RX/TX — a CAD with it low latches detections on the noise
  floor: 75 hits, 0 frames), and a hit arms the proven `set_rx()` (CAD_RX
  `0x01` stays the dead end it is on the bench). A hit's short header window is
  extended to the frame's full airtime once `IRQ_HEADER_VALID` latches, and a
  hit is armed with an **8-symbol probe timeout + `SetStopRxTimerOnPreamble
  Detect 0x9F`**: a real preamble stops the timer and keeps listening, while a
  false alarm (2 symbols at SF11 false-alarms often) costs ~65 ms instead of a
  whole header window. On air, monitor, two slots: `scan cad: symbols [2, 2]
  cycle 54 ms … fits`, and two dmb texts (`--ch-index 5`, ch hash `0x78`)
  decoded as `dec portnum=1 "cad scan alpha"` / `"cad scan beta"`, each heard
  2–3 times including hop-decremented repeater copies. Offline: `rustmesh-sim` now
  models both CAD exits and treats an injected frame or a peer mid-TX as
  detection (`cad_is_not_modelled_yet` is gone), the engine has a sim CAD-scan
  test, and `examples/config.cad-scan.toml` is the template. **CAD is the
  default receive mechanism since 2026-12-22** (operator ask: work like yayrf
  out of the box — yayrf has no dwell mode at all); `scan = "dwell"` is the
  explicit opt-in for time-sliced RX, and `POST /api/config/relay` writes the
  key from the dashboard. A single-slot plan is unaffected either way: one air
  needs no switching, so the radio is received on it continuously.
  **LBT on TX matches yayrf's `TxScheduler` (fact 36)**, opt-in as
  `[relay] lbt = true`: one CAD on the egress slot before a queued relay,
  busy defers the item (120/240/360/480 ms retries) and forces it after
  `lbt_force_ms` (4000 ms) of continuous busy. `rustmesh-sim` has a
  foreign-carrier hook and `lbt_decide` is unit-tested; on air the CAD
  clear path wraps a real relay TX (`on air … irq=0x0001`).
  `rustmesh-spidev` on real hardware is the only Phase-3 item left and is explicitly
  backlogged (PLAN §4).

## Commands

`monitor` really is RX-only from 2026-11-24 on (`main.rs::is_monitor`): the
single-radio dispatch ignored the mode and ran the relay loop, so every bench
log before that labelled "monitor" — including the Phase-2 on-air evidence
above — actually transmitted relays. The header now prints `[monitor]` and the
per-slot table stays `tx=0` while traffic is heard, which is how to prove it.

```sh
cargo fmt --all && cargo clippy --workspace   # must be clean before commit
cargo clippy --workspace --all-targets -- -D warnings   # `-D` goes AFTER `--`: before it
                       # cargo answers `error: unexpected argument '-D' found` and exits, which a
                       # `| tail` reports as a clean run — the usage error IS the whole output
cargo test --workspace                        # codec/dedup/queue/scheduler tests
cargo run -p rustmesh-spike                         # full bring-up; expect 6× [PASS]
cargo run -p rustmesh-spike -- --modes | --tcxo | --scan | --hyb
cargo run -p rustmesh-spike -- --noise 30      # GetRssiInst in RX: is the opcode live, and is the floor plausible? (fact 43)
cargo run -p rustmesh-spike -- --scan-probe      # survey-grid feasibility on air (fact 44); RR_SCAN_SCALE=0.5 halves it
cargo run -p rr-daemon -- survey cfg.toml --seconds 3600  # passive survey run: never transmits, /api/scan answers the grid
                       # (`--resume run` is what the dashboard's Start a scan adds: the window
                       #  closes and the same PID execs back into the repeater — fact 45)
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.toml  # RX only ([monitor] in header)
cargo run -p rr-daemon -- monitor cfg.toml --seconds 3600   # bounded capture: self-stops and flushes (not `timeout`)
cargo run -p rr-daemon -- tx-test crates/rr-daemon/examples/config.toml
cargo run -p rustmesh-cli -- mt-send "hello mesh"                       # Meshtastic TX
cargo run -p rustmesh-cli -- mc-send --mc-secret 'name=<b64>' "hello"   # MeshCore TX
cargo run -p rustmesh-cli -- mc-advert --name "bench" --verify-only          # build+verify, no TX
./tools/mc-advert-oracle/check.sh                       # would a MeshCore build accept us?
./tools/mc-ecdh-oracle/check.sh                         # does our ECDH match firmware's C?
cargo run -p rustmesh-cli -- mt-listen --channel <n> --psk '<b64>' --seconds 30
cargo run -p rustmesh-cli -- mc-listen --mc-secret 'name=<b64>' --seconds 30
cargo run -p rustmesh-cli -- ctl status | packets | nodes | send | shutdown   # daemon socket
cargo run -p rustmesh-cli -- ctl advert --protocol meshcore|meshtastic|both   # parked, sent between dwells
                       # spellings are the full words (`bad_protocol` refuses `mc`/`mt`); `ctl --port N` when [server] port is not 7791
cargo run -p rustmesh-cli -- ctl scan-start --minutes 20 | scan-stop   # stop relaying, walk [survey], come back
cargo run -p rustmesh-cli -- <cmd> --help                               # all flags
cargo run -p rustmesh-cli -- devices              # radios present + how to pick one
cargo run -p rustmesh-cli -- devices --all-usb    # every USB device, CH34x ids annotated
cargo run -p rustmesh-cli -- probe                # + reset each radio: does it answer?
cargo run -p rr-daemon -- devices cfg.toml --probe   # same, probe EVERY radio cfg names
cargo run -p rr-daemon -- passwd cfg.toml  # hash an admin password into [web] admin_password_hash
                       # (no config = print the hash only; reads a pipe, or --password)
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.cad-scan.toml  # CAD-probe scanner
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.fabric.toml  # [[radios]] → N tasks + bridge
cargo run -p rustmesh-cli -- ctl --port 7791 status       # per-radio socket (base port + radio index)
cargo run -p rr-daemon -- run crates/rr-daemon/examples/config.sim-fabric.toml  # 2 sim boards + bridge, NO hardware
cargo run -p rustmesh-cli -- ctl --port 7792 send "hi"    # sim: up TX → "down" hears → bridge shifts back
cargo run -p rr-daemon -- replay cfg.toml capture.hexl --relay   # offline inject→expect; a [[radios]] config drives the bridge too
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.web.toml  # + HTTP/WS API on [web] listen
curl -s localhost:8080/api/status | jq            # same payload as `ctl status` (examples/config.web.toml sets no password, so this is unauthenticated)
curl -s -u admin:secret localhost:8080/api/status | jq   # the one credential, as HTTP Basic (`-u :secret` — empty user — is the same account)
curl -s -X POST localhost:8080/api/config/password -H 'content-type: application/json' -d '{"password":"first-secret"}'   # first password: no `current` to confirm, arms the running listener, restart_required false
curl -s -u admin:old -X POST localhost:8080/api/config/password -H 'content-type: application/json' -d '{"current":"old","password":"new-secret"}'   # a change needs `current`; the old password is refused from this response on
curl -s "localhost:8080/api/packets?since=1400"   # cursor read; `truncated` says if the ring wrapped
curl -s localhost:8080/api/config | jq '.data.redacted'   # the file, secrets redacted, paths listed
curl -s -X POST localhost:8080/api/config/apply --data-binary @new.toml   # writes + restart_required
curl -s localhost:8080/api/config/presets | jq '.data | {applies, caveats}'   # menu data: physical params only
curl -s localhost:8080/api/config/presets | jq '.data.regions'   # the region menu a picker filters by (derived from the rows)
curl -s localhost:8080/api/config/slots | jq '.data.starters'      # one-click plans resolved for THIS file
curl -s 'localhost:8080/api/snoop?n=20' | jq '.data | {cursor, retained, heard}'   # every heard frame, as fields
curl -s 'localhost:8080/api/metrics?minutes=180' | jq '.data.summary'   # per-minute deltas of the same counters
curl -s localhost:8080/openapi.json | jq '.paths | keys'  # the contract (a test keeps it true)
curl -s localhost:8080/api/status | jq '.data.identity.position'   # lat/lon/alt, both airframes' scales, next_epoch
curl -s -X POST localhost:8080/api/advert -H 'content-type: application/json' -d '{"protocol":"both"}'   # one now
curl -s -X POST localhost:8080/api/config/position -H 'content-type: application/json' -d '{"lat":48.8584,"lon":2.2945,"alt_m":35}'   # writes the file
curl -s localhost:8080/api/status | jq '.data | {now, identity}'   # who this radio transmits as, and the clock its next_epoch counts down against
curl -s -X POST localhost:8080/api/config/adverts -H 'content-type: application/json' -d '{"action":"disable"}'   # writes enabled=false, answers restart_required (refused if path_hash = "auto")
curl -s -X POST localhost:8080/api/config/nodeinfo -H 'content-type: application/json' -d '{"action":"set","long_name":"bench","short_name":"BCH","interval_s":43200}'   # 43200 = the default for all three broadcast tables (12 h)
docker compose --profile sim up --build      # lab profile: no device access, web on 127.0.0.1:8081
docker compose --profile radio up --build    # the real radio: needs ./config/config.toml + RR_ADMIN_PASSWORD (the seed names it as [web] admin_password_env; unset = the run continues with the web API switched off and `web API disabled:` in the log, while the healthcheck still reads healthy because it probes the companion socket)
mosquitto_sub -h 127.0.0.1 -p 1883 -v -t '#'   # both trees: msh/… and rustrepeater/meshcore/…
                       # (1883 is the MQTT default; this bench has no broker there —
                       #  the captures were taken against `mosquitto -p 18841 -v`)
BROKER=127.0.0.1:18841 tools/mqtt-smoke/run.sh   # live bus/API/stop checks (needs a broker)
```

The dashboard can start a scan too (`POST /api/scan/start`, `POST /api/scan/stop`):
the same parked request, plus the one thing only the HTTP side does — writing the
default `[survey]` grid into a file that has none, through `config_api::write_toml`
and only for the keys the request named. A `run` started from a file with no
`[survey]` refuses the CLI verb with `no_survey` for exactly that reason. A scan
that was stopped by a **signal** does not resume the repeater (fact 45): `docker
stop` asks for the process to end.

`[mqtt]` does **not** need `[web] listen` (an earlier note here said it did, which is
wrong): the scan loop builds `server::Shared` for the companion socket anyway and hands
that same view to the publisher, so `[mqtt]` with only `[server] port` publishes. A
A credential missing from **both** the environment and the file is the case that
disables it — `password_env` wins while its variable is set, and an unset one falls back
to a stored `[mqtt] password` (fact 42, amended 2026-12-11) — and it says so out loud:
grep for `mqtt publisher disabled`, not just `mqtt:`, when a run publishes nothing. It
also warns (once per connection) when a `[[radios]]` member has
no name of its own, because `[mqtt] client_id` is fabric-wide and MQTT-3.1.4-2 makes
the broker drop one of two connections that share an identifier: the symptom is
`broker closed the connection … a drop this soon after CONNECT is usually the
identifier` and **zero** rows on the bus, not an error at startup.

The HTTP API (`[web] listen`) is a *reader* of `server::Shared` and a writer of the
same parked requests the companion socket uses; it never touches the radio, so a
`backend = "sim"` run is an honest smoke test of it (`rustmesh-sim` emits no RF). A
monitor run refuses `POST /api/send` with 409 — at the endpoint and again in the
scan loop. `docs/web-api.md` is the endpoint reference.

## The UI

`ui/` is the dashboard — Vite + React + TypeScript, hand-rolled CSS design system
(`ui/src/styles.css` for the tokens — **both palettes** — and the shared
primitives; each page's own rules live in `ui/src/styles/<page>.css`, imported by
the component that owns them),
lucide-react icons, no component kit, no router library
(eleven nav items over the history API: `/` `/events` `/scan` `/metrics` `/nodes`
`/map` `/tx` `/slots` `/identities` `/channels` `/config`; `/snoop` is the old
Packets deep link, `/log` opens Raw log and `/spectrum` opens Live → Spectrum,
none a separate nav item).
**Identities are named rows and slots select them** (2026-12-12, semantics fixed
2026-12-13): an identity is an **entity** — every enabled `[mc_advertise]` /
`[nodeinfo]` / `[position]` table (implicit entity, `id` = the kind string) and
every `[[identities]]` row (its own `id`). A declared row does **not** cover or
replace its kind: `identity_entities()` is every enabled table **plus** every
enabled row, **built-in tables first**, and that order is load-bearing, because
the *first* entity of a kind is the identity this radio originates as (`run.my_id`
is that nodeinfo key's node number) and the one `[mc_relay] path_hash = "auto"`
stamps repeats with. The first version let one **disabled** added row shadow its
kind, so the dashboard's *Add identity* click (which creates it off — a MeshCore
advert with no name is refused by every peer) silently took the bench's own node
id and its flood-path stamp away, and because `Config::validate` still keyed the
`auto` and `[retry]` overhear checks off `mc_advertise.enabled` while the route
armed the *row*, **every** add and remove on the deployed file answered
`path_hash = "auto" … but [mc_advertise] is disabled`. Adding is now purely
additive; to hand a row the run's identity, turn the table off, which is what
`remove` on `mc_advertise`/`nodeinfo`/`position` writes (`enabled = false`, never
a deleted block). `Config::mc_advert_armed()` is the one question for *"does
anything stamp us?"*, so disabling one of two armed adverts is allowed and the
write that leaves **none** is the refusal that stays. `add` honours `enabled` and
answers the row it generated (`mc_advertise-1`, not `null`); `kind: "position"`
is accepted **once** (`[position] enabled` counts, a second is 409); and
`mc_advertise` / `nodeinfo` / `position` are ids in this API, so a declared row
may not take one. MeshCore's `isValidName` rule now lives in
`rustmesh_meshcore::identity::name_problem` and `Config::validate` applies it to **both**
identity halves (it ran only on `[mc_advertise]` before, which is why the route
accepted `a[b]c` and a hand-written row was never checked) — the peer **strips**
those characters, so a name the air would rewrite can never be written at all.
**Assignment is owned by the slot**: `Slot.identities` is a list of entity **ids**,
but a slot carries **ONE** entity (2026-12-14, the operator's decision): the
`/slots` picker is a single select, and `Config::validate` and the draft check
refuse a second value by name (`slot "x" carries 2 identities (…) — a slot
carries one`) — egress resolves by kind and the editor cannot show two; the
picker still **moves** an id off its first carrier, and the select is a
**prompt until a choice** (2026-12-20 night, operator ask: no "none" value,
no dead entry): a stored draft carrying an id the daemon no longer offers for
that slot's airframe is **healed on load** — to the file's own assignment for
the slot when that is offered, to unassigned otherwise — and a carried id an
open page stopped offering shows the prompt while the draft keeps it, so the
write's refusal (`… it was removed or renamed; pick another for this slot, or
add it again on /identities`) still names the fix. `/slots` is therefore the
only place an assignment is
edited, and a removed slot simply drops its identities.
The identity is then **dormant, not invalid**: no dangling `[mc_advertise]
slot = …` refusal, no "Not applied". Old files keep their table-owned `slot`
keys working until any slot has an explicit `identities` list, at which point
the slot lists are authoritative and the old keys are ignored. `GET
/api/config/effective` resolves `mc_advertise.slot` / `nodeinfo.slot` /
`position.slot` from `Config::identity_egress`, so an unassigned identity
answers `slot: null`. `/identities` edits only the definitions and states
`carried by slot X` read-only (no picker, no slot write); `Send now` only
queues (`POST /api/advert`) and never claims a transmit. The Overview renders a
read-only `IdentitySummary` that links back to the definitions. The one non-local asset is
the map's basemap: `/map` uses **Leaflet + OpenStreetMap raster tiles**, so the CSP
in `web/assets.rs` names `https://tile.openstreetmap.org` in `img-src` and the page
says out loud that the tiles come from there and are OSM's terms. **The same
responses answer `Referrer-Policy: origin-when-cross-origin`, never
`no-referrer`: their CDN refuses a referer-less tile request with HTTP 200 and a
valid "Access blocked" placeholder PNG, so the browser reports no error, Leaflet's
`tileerror` never fires, and the map only fills with grey tiles — which is what
the operator saw. A test in `assets.rs` pins the header and
`docs/osm-tile-usage.md` §1 carries the measurement.** It is Leaflet and
not a charting library because Leaflet draws markers in **SVG by default**
(`circleMarker`), which is what the design rules allow; it does not request images.
It is **embedded into the daemon binary**
(`crates/rr-daemon/build.rs` copies `ui/dist` into `OUT_DIR`; `web/assets.rs`
serves it), so a daemon install is a single binary with no node toolchain:
`cargo run -p rr-daemon -- monitor cfg.toml` with `[web] listen` serves the
SPA at `/` (browser `Accept: text/html`) or the JSON index (curl), unknown
extensionless paths fall through to `index.html`, unknown `/api/*` answers a
JSON 404. `ui/dist` and `ui/node_modules` are build artifacts — never committed;
a missing `ui/dist` yields a placeholder page (API unaffected).

```sh
cd ui && npm ci && npm run check:tokens && npm run build   # tokens, then tsc -b && vite build → ui/dist/
cd ui && npm run dev               # Vite on 5173, /api proxied to the daemon
```

Rules: the page reads only the API (`/api/*`, `/api/events` WS); the one credential
lives where its lifetime belongs — the admin password in `sessionStorage`
(`rustrepeater.auth`, so a closed tab forgets it) — and travels as an
`Authorization: Basic` header or as `?auth=<base64 admin:pw>` on the WS handshake,
same origin only. There is no `localStorage` token any more and no `Bearer` path:
`api.ts` has exactly one reader of the credential, so a request can never present
something other than what this browser signed in with, which is also what makes a
refusal attributable (`noteUnauthorized(offered)`); the config editor is a
paste-a-candidate-TOML box (never a round-trip of the redacted file) and apply answers
`restart_required`, never a live reload — the single exception is the password, which
`PasswordCard` writes and adopts in the same round trip (`auth.setPassword`) because a
page that changed the credential and kept offering the old one would log itself out;
the gate renders on **one** fact — the daemon refused the credential this page sent
(fact 47) — so a browser that answers for itself is never handed a second sign-in,
and every refusal maps to the same gate. It records the refusal without erasing
what the browser holds, because a mistyped password must not silently discard one
that used to work; *Logout* drops it and shows the gate.
The `/channels` editor
asks for a key once (`type="password"`, no autofill, no `localStorage`, cleared
on submit and unmount) and never renders one back, because no endpoint serves
one. Tests: none — the
build is `tsc -b && vite build`; UI logic is verified by the curl/WS smoke test
against a `backend = "sim"` run, and now also by a real browser round-trip
(Brave over the LAN, `[web] key_edits = "any"`) that added, renamed, rekeyed,
regenerated and removed channels with an empty console.

The two **live read surfaces share one scroll behaviour** (`ui/src/hooks/useFollowScroll.ts`):
`/events` (`edge: "bottom"` — oldest-first, its `.event-list` is its own scrollbox)
and `/snoop` (`edge: "top"` — newest-first, and `.snoop-list` has no height so the
*document* scrolls, which is why it passes no ref). A view at the edge follows; a
view the reader scrolled away is frozen *and* held still by compensating rows added
above it; returning to the edge resumes. `seen` only advances while following, so
the `Follow live` button's count is an honest "N new while you were reading".
`/nodes` sorts on the server's rows (which are newest-`last_seen` first) with a
picker over six keys and a direct-first checkbox that partitions on `hops === 0`;
`rustrepeater.nodes.sort` / `.direct` hold it. Neither page has a control that hides
rows: the console's old Pause kept its own frozen snapshot of the buffer, which is a
second truth about what the daemon logged.

**The console's live strip (2026-11-30, operator ask).** `/events` opens with
five counters — `events` (with a per-minute rate), `heard` (`rx-*`), `decoded`
(`dec-*`), `on air` (`tx`/`mc-adv`/`nodeinfo`, the receipt-only rule of fact 39)
and `failed` (`tx-refused`, `tx-err`, `*-err`; attempts, never transmits) — plus
an arrival plot. `ui/src/live.ts` is the single definition of those kinds and of
the filter: `e.seq > liveFrom`, the same one `AirActivity` uses, so the REST
seed, the WS backlog and the daemon's restored `[state]` tail are excluded, and
the header says how many rows in the list are therefore history. The plot bins
the live rows by **daemon** `ts` into at most 56 columns and prints each
column's width and the peak; it never mixes in the client clock. Clear empties
the buffer *and remounts* the strip, so the counters and their clock restart
together; a page left open on a quiet air keeps ticking with zeros rather than
inventing traffic. Layout moved from a `100vh - px` height to a flex column:
`.console-wrap` fills the viewport minus its padding and `.event-list` is
`flex: 1 1 0; min-height: 240px`, so the strip can wrap at 700 px without
pushing the list off-screen. Browser-verified against a `backend = "sim"`
daemon: three TX receipts made three bars and `events 3`; a reload seeded three
rows and counted none of them; Clear reset to zero; the next two receipts were
counted; a MeshCore send with no `[[mc_channels]]` table turned the
`failed` cell red at 1.

**The sidebar owns the run, not a page (2026-12-03).** `RunControls`
(`ui/src/components/RunControls.tsx`) sits under the nav: the mode badge, one
button that switches `monitor ⇄ run` through `POST /api/mode` (a parked
`restart::Target::Mode`, so the loop leaves cooperatively and re-execs — the same
mechanism a scan start uses), and `Stop daemon…` with a confirm step. Shutdown
used to live in the Transmit page's right column, which made ending the daemon a
control of a page about one message; it is a property of the *run*. The page
proved a bug this round exposed: `web/config_api.rs::summary()` hardcoded
`"monitor_only": false`, so every config view claimed "relay run" in a monitor
run. `summary(cfg)` is a *file* view and cannot know the mode, so the run fact is
set by the handlers (`effective_payload`, `get_config`) from `Shared` as
`run_mode` (`run|monitor|survey`) and the derived `monitor_only`.

**The sidebar slimmed to three things (2026-12-04, operator ask: "too crowded,
needs scrolling").** (1) The run card prints **no sentence**: the badge is the
mode word — `RELAYING` / `MONITORING` / `SCANNING` (was `run`/`monitor`/`survey`)
— and the explanatory clause moved to its `title`. (2) **Stop daemon left the
sidebar** for the two pages that own a run: Overview and Config render
`<RunControls destructive />` in their page head, and the More sheet keeps the
destructive copy for phones (`.page-head .run-card` is `display: none` under
760 px). The mode switch and Restart stay everywhere. (3) **`Forget credential`
is `Logout`** (`InstallApp.tsx::Logout`, formerly `ForgetCredential`): it
subscribes to the auth store so it appears the moment a credential is held and
disappears when it is dropped, instead of rendering a dead button. (4) The
**live metrics strip** (`SidebarMetrics.tsx`, `styles/sidebar-metrics.css`) is
`/api/status` (5 s) + `/api/noise` (10 s) in the columns convention: six
counters on one wrapped line of `term value` chips (`RX`, `MT/MC`, `TX`, `CRC`,
`Duty`, `Nodes`) rather than six rows, then a per-slot `floor / gap / use` table
with the slot name as the row header and every unmeasured value an em dash. It
is **hidden under 1200 px** — a narrow window has neither the width nor the
vertical room, and `/metrics` carries the same numbers.

**First run is a checklist, not a wall (2026-12-03).** `FirstRun.tsx` reads
`/api/config/effective` and shows three steps — arm a channel key, set the scan
plan, leave RX-only — each linking to the page that owns it, and disappears once
all three are true. The auth gate also stopped blocking a daemon that configures
no credential: `gateOpen()` asks `observeNeeded(effective.authenticated)` rather
than inferring "a gate appears whenever nothing is stored", which put a modal in
front of every page of a loopback bench with no credential to type.

**`/scan` answers "what airs are here" (2026-12-03).** `GET /api/scan` carries
`presets[]` — every firmware/MeshCore preset row joined to the survey table by
`(kind == protocol) ∧ (sf,bw equal) ∧ |row.freq − preset.freq| ≤ bw_khz·500` (the
±BW/2 CAD skirt of fact 44) — with `verdict` `heard` (a framed decoded),
`detected` (CAD hits, nothing decoded), `quiet` (visited, nothing detected) or
`unsampled`. `presets_note` repeats the join rule and says `quiet`/`unsampled`
are this run's sampling, never proof a preset is unused. The page offers
**Use in a slot** per row, which writes `rustrepeater.slots.prefill` and lets
`/slots` pick it up once (and clears it), so finding an air and using it are
one click apart.

The `/slots` page is one edit surface. It holds the scan plan as structured
drafts (the thirteen slot keys, optional keys absent not empty) in `localStorage`
(`rustrepeater.slots`), shows the server-computed diff and per-slot view, and
writes through `POST /api/config/slots` itself — one call, `restart_required` in
the answer. **Preview is `dry_run` on that same route** (2026-12-14): the
candidate is validated by the same `check`, so the refusal it shows is the
refusal Apply would give, but the file, the `.bak` and the run are untouched —
before the flag existed, Preview POSTed the write route and wrote the file,
which made the sticky bar's "nothing is written until Apply" false. Drafts never
silently become the file: the draft is dropped on a
successful write, because the file on disk is then the draft, and reloading
re-reads the file. Above the slots sits **Start from**, one button per starting
plan from `slots.starters` (`Meshtastic LongFast`, `MeshCore US standard`,
`Meshtastic + MeshCore`); a click fills the drafts with that plan's slots through the same
`presetPatch` a picked preset uses, so the derived keys stay cleared and the
daemon fills them in. There is deliberately no stored-plan/named-group surface:
an operator asked for "an easy click", not a second noun to manage.

**The other edit surface is `/channels`**, and it is the only page that ever
handles a secret. It reads `effective.channels_file` (the file's table: hash,
`key.ok`, bytes, `is_tx_default`) and offers five writes against
`POST /api/config/channels`: Add (an upsert that appends a block; Meshtastic is
one `[channel]`, so a second is refused in the panel), Set key… (a write-only
`password` field whose value lives only inside the mounted dialog), Generate
(two-step, because it replaces a key peers may be using), Rename… (name-only; the
Meshtastic copy says the hash moves, `old → new`, and the MeshCore copy says it
does not) and Remove (two-step, naming the successor egress or that the
protocol's sends are refused until a row exists). Every action goes through one
`write()`, one outcome notice and one refetch; `new_toml`/`diff` are deliberately
not rendered, because the page must not paint server text that contains the key
line on the assumption the server masked it. A 403 `not_loopback` notice repeats
the server's remedy (`ssh -L …`, or `key_edits = "any"`).
**`use_aead` rides `set`** (gap 10, 2026-12-08): a Meshtastic channel's cipher is
a checkbox inside the key dialog, never a second write path — and it is
`Option<bool>` all the way down, so an *absent* flag on a rekey leaves the file's
line alone instead of writing `false` over it. Set-only and Meshtastic-only, and
both refusals name the reason (MeshCore has no AEAD channel; a rename or remove
does not touch a cipher). The row list badges an AEAD hash `AEAD`, because the
header byte alone cannot say it and a peer that guesses wrong cannot open the
channel. `set` is the only action that can carry it. `transport_codes` (gap 11)
is **read-only in the GUI**: `mc_relay.transport_codes` is served as hex pairs
with an empty array (never absent) when nothing is declared, and the config page
prints `scopes <list>|none`; writing it is still `POST /api/config/apply` or a
hand edit, because a list-of-pairs editor for one rarely-used setting is more
surface than it is worth. An empty table still relays a **wildcard-scoped**
flood (`codes[0] == 0`), because `findMatch` maps it to the flood-allowed
wildcard region — the first gate refused it too, which silently stopped
relaying scoped clients' frames on air until it was corrected 2026-12-10.
A specific scope is relayed only when the table names its **first** code;
`codes[1]` is the sender's return-region hint and never gates a forward.
**The MeshCore relay switch is a write, on `/config` (2026-12-10).**
`POST /api/config/mc_relay {"enabled":bool}` moves that one key through the one
write path and answers `restart_required`; `McRelayToggle.tsx` shows the **file**
value (the armed run's value until restart is a badge away), so a page cannot
present the armed value as the edit. The route refuses to arm a copy with no
stamp: no `path_hash` plus an enabled `[mc_advertise]` writes `"auto"` beside the
bit and says so in `warnings`, and a one-slot plan with `same_slot = false` gets a
warning naming `same_slot` (the route never makes a direction decision).
**Meshtastic mute is a role now, not just `monitor` (2026-12-10).**
`client_mute` is the fourth `[relay] role` / slot-role spelling
(`ROLE_CHOICES`), ported from `FloodingRouter::isRebroadcaster()`
(`:167-170`) and the upgrade gate that is false for it (`:74`): a muted slot
hears, records the seen entry, and stops before the queue — unlike `monitor`,
which keeps no relay state at all. `rustmesh-meshtastic::identity::role_number` maps it
to firmware's `CLIENT_MUTE = 1`, so nodeinfo reports mute rather than client. The
`/slots` picker is server-driven (`role_choices`), so the option appears without a
UI code change; graded by `a_client_mute_role_hears_the_frame_and_airs_nothing`
against a `role = "client"` contrast.
**The published default keys are a separate read-only card**
(`effective.default_channel`, from `config_api::default_channel_view`), because they
are armed but not editable: it names each built-in RX row, the hash it answers,
which protocol's rule that hash follows (Meshtastic tries a key for *any* hash it
is not claimed by, MeshCore answers *one* hash), whether the file's own row already
is that key (then the row is suppressed rather than doubled), and how to drop the
whole behaviour. The unnamed Meshtastic default (`02`) and MeshCore `Public` stay
RX-only; the one TX exception is the separate built-in `LongFast` row (PSK #1,
`0x08`) in `effective.channels`, which `/tx` offers as an explicit selection and
`POST /api/send` accepts as `channel: "LongFast"`. `/snoop` uses the matching flag:
a frame no key opened says `encrypted — the default key didn't open it either` when
`tried_default` is set, which is a different fact from "nothing is armed for hash
0x…".

**`GET /api/config/presets` is that page's menu data** (`web/presets_api.rs`):
the curated tables from `rustmesh_meshtastic::presets` and `rustmesh_meshcore::presets`, every
row cited line-by-line to `references/firmware` (`MeshRadio.h` for SF/BW/CR,
`RadioInterface.cpp` for the band edges and the slot formula) or to MeshCore's
docs and meshmonitor's picker, served as one envelope with `applies` — the five
keys an editor copies — and a per-airframe `caveats`. The rule both tables are
built around is the one this project already lives by: **a preset is the physical
layer only.** `preamble`, `sync_word` and `ldro` are not fields anywhere, because
the daemon derives them from the protocol and the SF and freezing a derived value
is fact 30's deaf-MeshCore bug; choosing a preset therefore *clears* those three
draft keys plus `dwell_ms`, so a dwell tuned for SF11/250 cannot survive a move to
an SF7 slot and leave it blind. `verified` separates the three airs this bench has
received itself (`longfast-us`, and the MeshCore net at both SFs it has run:
`us-ca`, `us-ca-legacy-sf11`) from the cited ones, and each table leads with its
verified row so a picker's default is measured air, not transcribed air. `bw_khz`
stays integer kHz like the config file, so a 62.5 kHz row carries `62` and its
`note` states the real bandwidth in words. It also carries `regions` (the menu a
picker filters by, derived from the rows). `starters` is **not** served here: it
lives on `GET /api/config/slots` because a starter is only valid for a file. The
presets-side tests still pin that every preset id a starter could name exists.

Design rules (see `ui/src/styles.css`): **two palettes, one token contract** —
`--x` in `:root` (dark) and `[data-theme="light"]`; no gradients, no
border+shadow pairs; body copy stays within 65 `ch` (`.n`, `.notice`,
`.page-head .sub`, `.page-foot`); two type families max (sans + mono); emphasis
is weight, never italic; one accent (`--teal`); state is never carried by color
alone — counters, badges, and text accompany every tinted value; spacing is in
multiples of 4 px; every interactive target is at least 44 px; press feedback is
`scale(0.96)`; transitions are transform/opacity only, ≤300 ms, entry ease-out,
and `prefers-reduced-motion` is honoured globally. The one deliberately unusual
rule: hover filter transitions (`filter: brightness` on `.btn`) stay — they are
state hover, not motion. One trap that bit here: **the shared stylesheet's
single-word classes are global**, so a local element must not borrow one — the RSSI
histogram gave an empty bucket `.empty` and inherited the padded "nothing here"
placeholder block, which measured 88 px inside a 44 px strip and drew over the
caption. Empty buckets are `.none` now.
**A collapsed `<details>` is only hidden by the UA sheet, so any `display` on its
content unhides it.** `.intv-body` and `.pw-body` both set `display: flex`, which
overrides `details > :not(summary) { display: none }`, and the result was every closed
interval picker painting its ten preset buttons plus Write as a row of empty bordered
boxes under the summary (837 px of visible content in a closed element, measured). Both
sheets now carry `details:not([open]) > .X-body { display: none }`. The reason this is a
rule and not a one-off: `grep -rn "<details" ui/src/components/` finds twelve files that
could take the same shape, and the symptom is invisible to `tsc`, to
`npm run check:tokens` and to a text dump — it is only visible in a rendered page, which
is why the closing check here is a DOM hit-test over all eleven routes
(`paintedWhenClosed: []`), not a read of the stylesheet.

**The palettes are rust now (2026-12-13, operator ask: "dark and light theme
that is more rust like").** Both palettes were re-hued as *weathered iron*:
warm charcoal-brown dark surfaces (`--bg #16110d`), a rust/iron-oxide accent
(dark `#f08a52`, light `#9c4221`), warm paper light surfaces, warm-hued greys,
and the logo tile/favicon/PWA icons regenerated from the same SVG (rust arcs on
a warm-brown tile, amber sun kept). The accent token **keeps the name
`--teal`** — it is the contract's accent slot and the value is the theme's;
`badge.teal` / `tone="teal"` class names went with it, deliberately. Protocol
identity colours did **not** move: Meshtastic keeps a patina green
(`--map-mt #3ecfb2` — the colour rust leaves on copper, and unmistakably not
the accent) and MeshCore keeps violet, because the two airframes must stay
distinguishable on `/map` and in chips. Light amber moved to `#7a5400` (the
warm `--surface-2` is darker than the old cool one, so the old `#8a5c00` fell
to 4.3:1). Every pair was pre-verified numerically and then re-measured on the
rendered page in both themes over CDP (`/`, `/config`, `/nodes`, `/events`:
zero sub-AA entries; the two audit hits are a `disabled` button — WCAG-exempt —
and the empty-state glyph's stylesheet `opacity: 0.35`). The fixed-colour
sites that travel with a palette change, all updated together: `index.html`'s
two `theme-color` metas, `theme.ts`'s runtime meta, the manifest splash,
`sw.js`'s offline shell, `build.rs`'s placeholder page, `MapPage`'s Leaflet
fallbacks and the six PNG icons (maskable recipe re-measured from the old PNG:
512 `#16110d` canvas + logo rendered at 358 px centred).
**Light, dark and auto landed 2026-12-06 (operator ask).** The dashboard had one
palette ("dark surfaces only"); it now has a light one beside it, and three
preferences — **Auto** (default: follow the OS), **Dark**, **Light** — stored per
browser in `localStorage` `rustrepeater.theme`. The rule that made it cheap is that
**a theme is a token swap**: `styles.css` gained the derived-role tokens a literal
audit said were missing (`--well`, `--sidebar-bg`, `--hover`, `--chrome-bg`,
`--chrome-bg-2`, `--scrim`, `--scrim-soft`, `--accent-line`, `--accent-rule`,
`--accent-glow`, `--accent-spark`, `--accent-tint-row`, `--accent-line-soft`,
`--selection`, `--on-accent`, `--warn-line`, `--danger-line`, `--danger-rule`,
`--danger-glow`, `--on-danger`, `--ok-ink`/`--ok-ink-dim`, `--warn-ink`,
`--err-ink`/`--err-ink-dim`, `--diff-add-ink`, `--diff-del-ink`, `--log-ink`,
`--blue-line`/`--blue-rule`/`--blue-soft`, `--violet-line`/`--violet-soft`,
`--map-mt`, `--map-mc`, `--shadow-up`), every page sheet was rewritten onto it
(`npm run check:tokens` in `ui/scripts/check-colors.mjs` fails the build tree on a
raw hex outside the palette block), and the light values were then *measured*, not
eyeballed: an AA sweep over every rendered text node on all eleven routes in both
themes found `--teal` at 4.3:1 and `--amber` at 4.1:1 on the tinted cards and
`--dim` at 4.0:1 in the 9.5–11 px chrome labels, so those three tokens moved to
`#0c7164` / `#8a5c00` / `#57627c` (5.2 / 4.8 / 5.4:1 on `--surface-2`). The same
sweep then ran on the dark palette and moved its greys too — `--muted`
`#8a94a8 → #9aa6bc`, `--dim` `#5d6a80 → #8a96ac` — because the 9.5–11 px chrome
labels `--dim` paints were 3.2:1 on a card and 3.4:1 in the sidebar, i.e. below AA
on text a literal audit never saw in a rendered page. Rule to keep: **contrast is
measured on the rendered page in both themes, not inferred from a token table**.

Three halves that must not drift apart, and one that cannot be merged:
- **Pre-paint**: `ui/public/theme-init.js`, a *blocking* classic script in `<head>`
  (`index.html`), writes the attribute before `<body>` exists. Without it a light
  machine paints the dark palette until the deferred module graph arrives — the
  exact flash a light theme exists to avoid. It is a file and not an inline block
  because the CSP is `script-src 'self'`; an inline block would need a `sha256-`
  hash recomputed on every edit, and a stale one fails closed to a dark flash.
  `web/assets.rs` pins the contract (a test asserts the file is in the bundle, that
  it names the same `rustrepeater.theme` key and the same `prefers-color-scheme`
  query, that `<head>` loads it *without* `defer`/`async`, and that the document
  declares `content="dark light"`), and it is `no-cache` like the other fixed-name
  shell files.
- **Runtime**: `ui/src/theme.ts` — the storage key's owner, `setTheme`/`initTheme`,
  and one writer of `documentElement.dataset.theme` + `.style.colorScheme`. It
  replaces `index.html`'s two media-tagged `theme-color` metas with the single
  resolved one (a script cannot edit a media-tagged meta, and an installed window
  must not keep a navy bar over a white page). A pinned choice ignores an OS flip;
  only `auto` repaints. The OS answer is a live `matchMedia` subscription, not a
  stylesheet, because a media query cannot be *switched off* by an explicit choice.
- **Control**: `components/ThemePicker.tsx` (`ui/src/styles/theme.css`) — three
  segmented buttons with `aria-pressed`, chosen state carried by word + weight +
  rule, never tint alone; the sidebar's copy is the compact three words in its foot
  (beside Logout/Install — browser facts live where the session ends), and the More
  sheet carries the full card with the resolved answer printed in words.
- **The one thing that cannot follow a token**: Leaflet writes SVG attributes, not
  CSS, so `MapPage`'s `circleMarker` colours are read off the document
  (`getPropertyValue("--map-mt"/"--map-mc")`) once per rebuild and the marker
  effect depends on `useResolvedTheme()`, so a flip after mount re-reads instead of
  leaving one theme's markers on the other theme's tiles.
- Worker and no-build fallbacks follow the **OS**, not the operator's preference:
  a service worker cannot read a page's `localStorage`, so `sw.js`'s offline 503
  and `build.rs`'s placeholder page use `@media (prefers-color-scheme: light)`
  and say so rather than pretending to know the override.
- `theme-color`/`color-scheme`: two media-tagged `theme-color` metas for the
  pre-bundle frame, `color-scheme: dark light` so the UA's own controls follow, and
  the manifest's splash stays one dark value (a PWA has exactly one, and a second
  manifest is the only way to move it — not worth a second document for one
  splash screen).

**The wording sweep landed 2026-12-09 (operator ask: "audit the entire UI,
wording and sentences … nothing is wordy").** `docs/ui-audit.md` is the audit;
the rules it settled are now the repo's copy contract, and `tools/ui-copy-lint.mjs`
counts them (before: 5 page-footers / 37 strings over 25 words; after: 0 / 13):
**one sentence per element** (head summary ≤12 words, tooltips ≤15);
**a rule is stated once per page** (ChannelsPage said "a key is write-only" seven
times, SlotsPage said "nothing is written until Apply" five — each now lives in
one place, the sticky Apply bar carrying the slots one); **the page-footer
reader-note paragraph is deleted** (it existed on five pages, ~35 sentences);
**nulls are short chips** (`not measured`, `unknown`, `off`), a full sentence
only where the user is blocked — with the two documented exceptions kept
deliberate (IdentityCard's node-id absence line ≤10 words, ThemePicker's
resolved word); **multi-term funnel captions zero-collapse** (the TX card
printed `0 failed · 0 yielded to another node · 0 duplicates · 0 not ours to
repeat` at zero; it now says `nothing on air yet`, and the full funnel appears
only when a term is nonzero). The audit's two confirmed render bugs are fixed:
`server_port: null` rendered **`127.0.0.1:null`** on /config (the row now
omits the companion socket when there is none) — and the same null in the
Overview's `Reachable at` row (`0.0.0.0:8099 · companion 127.0.0.1:null` →
the companion clause is dropped) — and the CAD row printed
**`131.1000010351562 ms`** (`format.ts::msTrim`). The radio-name rule: a
nameless config's derived radio is `"a"`, which rendered as `a · relaying` in
the Overview subtitle and as an `a · primary` chip on /slots; both omit the
name at ≤2 chars. What must NOT change is the audit's *What works well*:
daemon refusals shown verbatim, "written, not applied" semantics, honesty
notes (silence-is-not-evidence once per page, names/positions are claims once,
the OSM third-party-tiles line once on /map, `tried_default` ≠ "no armed key").

Two more conventions this round settled, both learned from the operator reading the
real screen at 900 px:
- **A disclosure carries a word, never a lone glyph.** `.page-help`'s summary is a
   `?` disc *plus the word* `Help` inside one pill on the title line (`.ph-title`,
   and `[open]` takes the full line so the body reads under the heading); card-level
  help is `.inline-help` with a `+`/`−` marker and a sentence summary (`About this
  card`). The old `.help-note` glyph styles are deleted — grep finds no user, so do
  not bring them back.
- **A card's numbers live in columns, not in a run-on.** The noise brief is a
  six-column `table.nb-table` with `table-layout: fixed`, numeric columns flush
  right, and the spark filling its cell; `.cfg-row` is the same idea for the config
  facts (`minmax(9rem,14rem) minmax(0,1fr)`, value on one left edge). Values the
  daemon did not measure render as an em dash at `--dim`, never 0.
- **The page head reserves room for its summary.** `.page-head > div:first-child`
  is `flex: 1 1 26rem` and `.page-head .sub .mono` is `white-space: nowrap`, because
  a control cluster on the right otherwise squeezed `05:10 PM` into an orphaned
  "PM" line and pushed the Help pill onto a third row.
- **A closed disclosure's summary must name what it edits, and a control to
  change a setting must never be gated on that setting already being on.** The
  operator's "is it possible to change broadcast/advert and position from ui? I
  can't find it" had two causes, neither of them a missing feature — all three
  tables already had `POST /api/config/{adverts,nodeinfo,position}` and an
  `IntervalPicker`. (a) `Dashboard.tsx` gated `PositionCard` on
  `data.identity?.position`, which is the **armed** schedule, so a file with no
  `[position]` (or `enabled = false`) got no card, and that card is the only
  surface that writes the table: the door to the feature was locked from inside
  it. It now shows whenever the daemon answers either half of the table, and the
  row heading moves with it so it never dangles over a `null` card — with the
  card unarmed, the `sent` chip became an empty padded box because only its
  *content* was conditional, not the chip. (b) Every picker's `<summary>` read
  "every 12 h" with no noun, so three closed pickers looked identical;
  `IntervalPicker` now prints `advert`/`nodeinfo`/`position` first, derived from
  the `table` prop it was already given rather than a new prop a caller can lie
  with. And `/config`, the page an operator reads while looking for "advert",
  printed one read-only `MeshCore advert …` number with no pointer: it is now one
  `Broadcasts` row covering all three tables plus a `btn sm ghost` to the page
  that writes them.
**The phone shell and the PWA landed 2026-12-03 (operator ask).** The wrapped rail
of eleven 44 px nav pills under 760 px is gone: that width now gets a **phone
shape**, behind one shell table (`ui/src/nav.ts` — `label` for the sidebar,
`short` for a tab) so the three surfaces cannot disagree about what exists.
(1) **One 54 px sticky header row** — logo, wordmark, one status dot plus word,
and one `…` glyph that opens the sheet. No rail, no second row, no wrapped pills.
(2) **A painted bottom tab bar** over three sections — Overview, Live, Nodes —
plus More. `--tabbar-h` (`58px + env(safe-area-inset-bottom)`) is reserved
as `.main-inner`'s bottom padding, so no page's last card sits under the bar, and
the sticky Slots Apply bar is lifted to `bottom: var(--tabbar-h)`. A route outside
the three tabs lights More, which is also the "where am I" answer; `/snoop`
resolves to the Live tab through `tabOf`.
`safe-area-inset-{top,bottom,left,right}` are padded once each, and
`viewport-fit=cover` in `index.html` is what makes them non-zero in an installed
window. The active tab is a word at full weight **and** a rule above the glyph —
never tint alone.
(3) **The More sheet** (`components/MoreSheet.tsx`): every section as a
two-column grid of 46 px cells, then `RunControls destructive` (the sheet is the
phone's only Stop), then the install block, then **Logout**. A run action parked
from the sheet closes it (`onQueued`),
and closing returns focus to the control that opened it. `role="dialog"`/`aria-modal` over a scrim — the auth gate and
the packet viewer already use that shape, so this is a third user of one
convention, not a second one. Escape and the backdrop close it, `body.sheet-open`
freezes the page under a finger, and it closes on every navigation
(`useEffect(…, [route])`). `run.css` no longer `display: none`s the card at this
width: the shell hides the sidebar copy and the sheet shows it full width, so
"switch to relaying" is reachable from every phone page — which the old rail never
offered.
(4) **The PWA** (`ui/public/manifest.webmanifest`, `ui/public/sw.js`,
`ui/src/pwa.ts`): `display: standalone`, `start_url: "/"` with `scope: "/"`, 192
and 512 `any` icons plus a 512 maskable one (from `favicon.svg`, 358 px inset on
`#0B0F16`), and four shortcuts. The worker **never touches `/api/*`** — a cached
status document read as "now" is exactly the lie this UI's rules forbid — it is
network-first on navigations, cache-first on hashed `/assets/*`,
stale-while-revalidate on named static files, and answers a readable 503 if a
navigation finds no shell. Registered after hydration (`registerServiceWorker`,
`main.tsx`), skipped in dev; the daemon serves the two fixed-name PWA files
`no-cache` with `application/manifest+json` on the manifest (`web/assets.rs`,
measured: `200`, `manifest+json`, `no-cache`), pinned by two tests — the document
parses and every icon it names resolves through `serve` with one maskable, and
both files revalidate. (5) **Two grid traps this pass fixed, both of them the same bug in
different clothes:** a `1fr` track is `minmax(auto, 1fr)` and its automatic
minimum is the track's *min-content*, so five tab labels and a 320 px slot card
both pushed the document 16 px sideways at 320 px. The tab bar's
`grid-auto-columns` is `minmax(0, 1fr)` and `.slot-grid`'s floor is
`minmax(min(320px, 100%), 1fr)`; a full-width sweep over `/` `/events` `/snoop`
`/scan` `/metrics` `/nodes` `/map` `/tx` `/slots` `/channels` `/config` at
320/360/390 px now measures `scrollWidth == clientWidth` everywhere (it found
`/` at 320 px before the fix: 336 vs 320). Re-tapping the **lit** tab scrolls to
the top of its page — the scroller is asked for, not named (`.main` on a desk,
the document on a phone).
`useInstall()` holds the browser's own
`beforeinstallprompt` open for one button in the sheet and the sidebar foot; the
page never invents an install promise. Safari's route (Share ▸ Add to Home Screen
/ File ▸ Add to Dock) and the hard gate — **a service worker is refused on plain
`http` outside `localhost`, so a LAN dashboard cannot be installed until it is
behind `https`** — are stated in words, not designed around. Browser-verified at
390×844 over CDP (Chrome for Testing 150, signed in with the admin password, mobile+touch emulation):
tab routing and the lit tab (`Live` from `/events` and from `/snoop`), the sheet opening over
every page with all eleven sections and the run card, a sheet section navigating
and closing it, Escape and backdrop close, focus returning to the opener, back
button keeping the lit tab in sync, and the Slots Apply bar measuring
`top: 655 / bottom: 786` against a tab bar at `786` with the bar itself under the
pointer. Desktop 1440×900 unchanged, sidebar's own `Install app` present. Also
measured: `isSecureContext` true on `127.0.0.1`, false on `http://<bench-host>:8110`,
where the sheet states the https/LAN boundary instead of offering a dead button.

**The mobile install prompt was missed, and the fix is eager wiring (2026-12-24,
operator: "I see 'no install prompt yet.' on mobile").** `useInstall()` wired its
`beforeinstallprompt` listener on the *first subscriber*, and on the phone the
only subscriber is the More sheet's `InstallApp`, which mounts only when the
sheet opens — so the one-shot event fired while the sheet was closed and the
store never saw it (headless Chrome over CDP on a sim daemon at 390×844 proved
it: `beforeinstallprompt` fired, the worker was active, and the sheet still said
"no prompt"). The listener is now wired at module load (`wireOnce()` called at
the bottom of `pwa.ts`, before the page's `load` event, which is when Chromium
checks installability), so the event is captured whether or not the sheet is
open and the Install button appears the moment it fires. The no-prompt fallback
is no longer "No install prompt yet": a Chromium secure-context browser with no
event yet gets the honest menu route (`browser menu ▸ Add to Home screen`), and
the manual branch names the platform (iPhone/iPad Share ▸ Add to Home Screen;
Mac Safari File ▸ Add to Dock; other browsers menu ▸ Add to Home screen).

**Identity generation and one Live screen landed 2026-12-13 (operator round:
"revamp the identity section … easy to generate an identity from the UI …
merge snoop and events … airframes renamed Mesh Protocol").** The two halves:

- **`/identities` has a generator.** One card picks the **Mesh protocol**
  (`Meshtastic nodeinfo` / `MeshCore advert`), takes the protocol's name fields,
  and `Generate identity` runs `POST /api/config/identities` with
  `"action":"generate"`. The route creates or adopts the key through the
  schedulers' own loaders (`load_or_create_keys` / `load_or_create_key` — no
  second key format), writes the row enabled, and answers
  `identity {node_id, public_key, path_hash, key_path, created}`. MeshCore's
  nameless-advert rule blocks Generate before a key exists; a position has no
  key and is refused by name. The public facts are also served read-only per
  entity, so a card reads `node !…` after a restart. `key` stays a path and the
  key path lives under a closed **Advanced — key path** (a closed `<details>`
  paints nothing; the `details:not([open])` rule is in `identities.css`). The
  page's own help is one sentence: *A slot carries each identity. Writes apply
  themselves.* A generated row is dormant until `/slots` assigns it, and the
  generator's `Assign on Slots` button is the next click.
- **Events, Snoop and Spectrum are one Live screen.** `ui/src/components/LivePage.tsx`
  owns one page head and a three-button switch, **Packets** (`SnoopBody`, the
  default), **Raw log** (`EventsConsoleBody`) and **Spectrum**
  (`SpectrumAnalyzer`); the old wrappers remain for a standalone mount, but the
  consolidated screen embeds the bodies so no page renders two titles. `/events`
  is the canonical Packets route, `/snoop` is the old deep link and also opens
  Packets, `/log` opens Raw log, and `/spectrum` opens the RX-only analyzer.
  `tabOf()` in `nav.ts` makes all of them light the one **Live** nav item and
  the one phone tab. The analyzer's socket and status poller exist only while
  its view is mounted. Each open tab has its own one-run action — **Start RSSI
  sweep**, **Start CAD sweep**, or **Start power histogram (experimental)** —
  without a confirmation step or config write; the header retains **Stop analyzer**.
  RSSI/CAD partial snapshots update the current trace and replace the current
  sweep's waterfall row in place; completed sweeps append at the bottom so fixed
  rows scroll history upward. Experimental scans have a selected-center time
  waterfall, an MHz center-frequency activity map (click or arrow keys to select;
  center-level activity only), and a bounded center-activity table with **Use**
  actions; rows are keyed by sweep ID, method and center so one cycle's centers
  cannot collapse.
  Experimental history defaults to 4096 center rows so a selected-center
  waterfall does not flap as old cycles are evicted. Partial snapshots are
  marked `partial`, have no completed cursor, and never enter the completed
  history. The bodies keep every control:
  kind chips, live strip, follow-scroll, clear, re-sync, protocol/kind/decrypted
  filters, retention, ring facts and the packet viewer.
  `events_this_run`/`liveFrom` rules are unchanged. The copy stays short: one
  summary per view and one short help line.
- **The Overview's slots now show their identities.** The separate
  **Configured identity** card is gone. `SlotCard` renders the entities
  assigned to that slot (`off` / `not armed` / `on`, label, name, node id); an
  unassigned configured identity sits in a **Not on a slot** card beside the
  slots. `GET /api/config/effective` supplies the configured slot and key-derived
  node id; `/api/status`'s `identity.items` supplies the armed truth. On
  `/slots`, carried identities are removable chips and another is added through
  a **select** (`Add identity…`), because a radio may know many entities — a
  wrapped rail of one toggle per entity stops being readable.
- **Remove on a slot-carried identity was fixed.** Removing an entity that a
  slot still named left a dangling `identities = […]` reference, so validation
  refused the candidate and the card stayed. `POST /api/config/identities`
  `remove` now detaches the id from every `[slot]` / `[[slots]]` table before
  validating. The page also stopped falling back to legacy cards when
  `/api/config/effective` answers an empty `identities` array: `[]` is a real
  "none left", while `undefined` remains the old-daemon fallback.
- **Notifications were left alone** (the operator corrected the earlier
  "change notifications" request): identities still use the shared
  `Config updated` / `No changes` confirmation box; this round did not add
  per-action notice titles.
- **Graded:** `cargo test --workspace` **943 passed, 0 failed**, clippy
  `-D warnings` clean, `npm run check:tokens` and `npm run build` clean, and
  CDP browser checks at 1440×900 and 390×844 on a `backend = "sim"` run:
  identity generate → Remove made the generated card disappear; the new
  `/slots` select assigned `nodeinfo-1`; Overview then read
  `Meshtastic nodeinfo · … · !…` inside that slot. `/events` opened Packets,
  `/log` opened Raw log, `/snoop` opened Packets; all three lit Live; no
  horizontal overflow. Screenshots (the session's scratch directory):
  `ui-identities-after.png`, `ui-overview-identities.png`, `ui-live-events.png`,
  `ui-live-frames.png`, `ui-live-frames-phone.png`.

- **`--screenshot` in a headless browser races hydration** and photographs a blank
  page; capture UI evidence over CDP (`Page.captureScreenshot`) after the page has
  mounted. **The headless browser needs no paired browser** (verified 2026-12-11):
  when the `browse` server's Brave is offline, run any Chrome for Testing or
  Chromium build (`chrome --headless=new --no-sandbox --user-data-dir=<tmp>
  --remote-debugging-port=<port>`) and drive raw
  CDP from Node (built-in `WebSocket`, no dependencies) — `Target.attachToTarget`
  + `flatten`, wait `Page.loadEventFired` + the SPA's mount, then
  `Page.captureScreenshot`. Fresh profile = no logins; authenticate the dashboard
  with the `?auth=<base64>` handshake param or CDP input events. The full recipe lives in
  the operator's own agent notes, not in this repository.

A fabric replay prints `bridge would shift <radio>:<slot> -> …` per grant and a
`bridge replay: N frame(s) offered, M shift(s) granted <reason>=n …` tally: that
is how a two-radio pairing gets checked against a real capture before anything
goes on air. `[bridge] mt_require_channel = false` lets a Meshtastic frame cross
onto an egress armed with a *different* channel — a verbatim digipeat needs no
key, which is how you bridge the public channel (`0x08`) whose PSK you do not
hold. Default is `true` (same channel only).

`shutdown` is how a bench run ends now (`server.rs` sets `engine::Stop`, the scan
loop leaves at the top of its next iteration and does its final `flush_state`);
since fact 41 SIGTERM and Ctrl-C park that same stop, so a signal flushes too —
what skips the flush is a **second** signal (or `kill -9`), which is the escape
hatch for a wedged run and exits `128+signum`. `backend = "sim"` is **lab-only**:
nothing auto-detects it, a config
has to name it, the banner prints `SIMULATED`, and `rustmesh-sim` never emits radio —
it exists so the multi-radio fabric is testable on a host with one CH341 (or
none). `speed` compresses wall clock only; airtime is still computed and gated.

Device selection (two radios on the bench): `--usb <bus:addr|port=<path>|
serial=<s>>` on any rmesh command and on the daemon (`monitor cfg.toml --usb
port=3-2`), or `[radio.usb] port = "3-2"` in config. bus/address move on every
replug/reboot — **port path is the stable one**; ambiguous/unmatched opens
print the adapter list. `rspike --usb <sel>` probes one board. SPI: `[radio]
backend = "spidev"` (+ `[radio.spi]` device/chip/pins) or `rmesh --spi
<node> --pins reset=..,busy=..,irq=..` — compiles, never tested on hardware.

The CH341 on the dev host is VID:PID `1a86:5512` (currently bus 3, address
3 — bus/address change on every replug/reboot, the tools auto-scan;
`lsusb` to confirm).

**A containerised run is not the repo bench's identity** (2026-12-11): a deployed
container creates its own identities in its volume
(`/var/lib/rustrepeater/{mc,mt}-identity.key`) unless a file or a bind mount names
them, so it signs as a **different node** on both airframes — and its MeshCore
flood stamp, which is the leading byte of its own public key (fact 29), is
therefore not `7d` either. Read `GET /api/status`'s `identity` block before
grepping the air for a stamp: a `path=7d` witness search on a deployed run's air
finds nothing **by construction** (fact 21). The repo bench's own identities are
unchanged: Meshtastic `!150d024b` (`config/mt-identity.key`) and MeshCore
`7d1b09` (`~/.config/rustrepeater/mc-identity.key`), which is what `rmesh
mc-advert` signs with.

## Verified hardware facts (do not re-debug)

All in PLAN.md §1.3; highlights that bite hardest:

 1. **CS toggle per command + IN-echo drain are mandatory** (§1.3-15):
    CS=GPIO0 must go low→high around every 0xA8 stream packet (commands
    latch on the rising edge; our stack never touched CS → nothing ever
    latched), and the CH341 echoes every EP2 OUT on IN — unread echoes
    stall the bridge. The old "LSB glitch / bit-bang odd opcodes" theory
    is RETRACTED; the bit-bang routing is retired (2026-11-22) — all
    commands go through the CS-bracketed 0xA8 stream path now.
 2. **Unaddressed Get* reads WORK but need meshtasticd-exact framing**
    (§1.3-16): bracket with `[11 00 00]` filler and clock EXACTLY
    `out+read+1` IN bytes — longer clocks wedge MISO (that, not
    "unimplemented opcodes", was the earlier wedge). Data at `miso[2]`
    (`[stale, status, data...]`); GetRxBufferStatus 0x13 read2 →
    `[payloadLen, bufPtr]`; GetPacketStatus 0x14 read3 → rssi=−raw/2,
    snr=dB×4. Do NOT use the 0x076D/0x0904/0x0440 register mirrors —
    stale/irrelevant on this clone.
3. **Mode bits are `status & 0x70`** (0x20 RC, 0x30 XOSC, 0x40 FS,
   0x50 RX, 0x60 TX), not `>>5`.
4. **TCXO is mandatory** here (SetDio3Tcxo 0x97, voltage code 0x02,
   ~100 ms settle) — without it SetTx/SetRx/Standby(XTN) are ignored.
5. **Never gate on calibration** (0x89/0x98): fails on this unit and
   aborts TX. openhop works because it (accidentally) never runs it.
 6. SPI reads are fine in RX mode when meshtasticd-framed (§1.3-16);
    meshtasticd polls GetIRQ in-RX. Our stack readies standby-first too.
7. GetVersion (0x01) unimplemented on this chip; use GetStatus mode bits.
8. **RX gain reg 0x08AC resets to power-saving (0x94) on every standby** —
   deaf RX unless boosted (0x96 + retention 0x029F=01 08 AC) before *every*
   SetRx; `set_rx()` does it. RC64 errata (0x08B5 |= 0x01) in bring-up too.
9. Bench is in the **US**: LongFast = **906.875 MHz** SF11/250/CR5
   (openhop's checked-in 869.618 config is stale — do not trust it).
10. RX-timeout IRQs arrive as 0x0263 (Timeout glued to stray
   TxDone/RxDone/HdrErr/CrcErr bits) on this bridge — treat Timeout by
   masking bit 9 first, and do not count 0x63 alone as RF activity.

 11. **SF quirk RETRACTED** (§1.3-13/15): write the true SF byte
     (`sf_bias = 0`); the byte−1 theory was mis-derived airtime. Airtime
     fingerprint still useful: SF11/255B ≈ 3.7 s + ~310 ms CH341 poll
     overhead. BW bytes standard (0x05=250k). PA/ramp must be RadioLib's
     exact `[04 07 00 01]` + `[22 04]` (`set_pa_hp22`). RXEN (GPIO1) is
     the FEM RX-enable: LOW during TX, HIGH in RX — not "hold high".
     Shadow-register readback is NOT reliable — fingerprint airtime.
 12. Channel crypto (CTR nonce, XOR hash, Data proto) is **cross-validated
     byte-exact against corruptedmesh/meshmonitor + Node.js**; don't
     re-audit it, extend it. Local PSK config: `examples/config.local.toml`
     (gitignored, contains the user's dmb channel PSK).
 13. **CAD works — fact 13 was our own wrong command byte** (retracted
     2026-11-27). The 2026-11-22 probe sent `0xC1` as SetCAD, but `0xC1`
     is **SetFS**; SetCAD is **0xC5** and SetCadParams **0x88** (RadioLib,
     openhop LoRaRF and yayrf's proven driver all agree). The old
     `enter_cad` also had the params in the wrong order. With the
     datasheet bytes, `rspike --cad 10` on the bench reports
     `cad_done=50/50, detected=10, avg_visit=101 ms` at SF11/250 with 8
     symbols — CADDone/CadDetected were never stripped. See fact 35.

 14. **Sync word is register 0x0740, and this clone HONOURS its writes**
     (§1.3-18 revised 2026-11-24). It is NOT part of SetPacketParams.
     Reset value is **0x1424**; writes stick (`0x0740 <- 14 24` / `24 B4`
     / `34 44`). Meshtastic uses sync byte 0x2B -> **0x24B4**; stock
     MeshCore/RadioLib private byte 0x12 -> **0x1424**. The old
     "sync-locked to 0x3444 / writes ineffective" verdict was wrong — the
     broken MC link was `open_radio` hardcoding 0x24B4 (MT's sync) for
     MC slots. Public byte 0x34 -> **0x3444** is equally writable; nothing
     on this clone is sync-locked.
 15. **Clone HONORS the LDRO bit** (SMP byte3, §1.3-19): openhop control
     at SF11/250 — LDRO-forced-on heard only preamble+hdr-err (0x0024)
     vs 26 decodes with LDRO-off. Our `ldro_auto()` encoding (byte3=1
     when symbol ≥16 ms) matches openhop's `LDRO_ON=0x01`.
 16. **MeshCore local net = the region standard preset, SF7/62.5k** (revised
     2026-11-24 evening; **confirmed bidirectionally 2026-11-25 10:28Z against a
     real client** — their node's `dmb` group text arrived on this preset
     `mac=ok` at RSSI −20 dBm / SNR +12.0 dB, and their phone then rendered
     *our* `mc-send` frame. That is the first proof a MeshCore **client** accepts
     our frames at SF7; the earlier receipt proof was an SF11 net). A three-slot
     scan heard `meshcore-us` SF7 rx=6 → mc=6, two MAC-ok `dmb` decrypts
     ("corruptedstack T114: Ok/Test", RSSI −22 dBm, SNR +12.25 dB, four
     duplicates deduped) while the SF11 slot on the same frequency heard
     nothing. Earlier the same day the identical
     codec path decoded this net at SF11/62.5k LDRO-on (7 GRP_TXT, 6 MAC-ok,
     RSSI −22..−28 dBm / SNR 7.25..8.5 dB) and the user's device received our
     sync=0x1424 + LDRO-on TX — so the net's SF is a *user setting* that has
     changed under us more than once; print the slot a frame arrived on, never
     assume, and see fact 21 before blaming the link for silence.
     Both decodes used sync 0x1424. RadioLib 7 has `ldroAuto = true`, so LDRO
     follows the SF (on at SF11/62.5k, off at SF7/62.5k), and MeshCore passes
     `RADIOLIB_SX126X_SYNC_WORD_PRIVATE` (0x12 -> **0x1424**). The old
     "LDRO-off / sync 0x3444" openhop capture stays retracted (see fact 17).
 17. **MeshCore's region *standard* preset is SF7/BW62.5, where the preamble
     is 32** (2026-11-24, upstream source; now the tool default, and fact 16
     confirms the local net runs on it):
     `docs/faq.md` — "USA/Canada (Recommended) preset is 910.525MHz, SF7,
     BW62.5, CR5"; `RadioLibWrappers.h` — `preambleLengthForSF(sf) { return
     sf <= 8 ? 32 : 16; }` and `setParams()` calls `updatePreamble(sf)`, so
     the **preamble belongs to the SF** (16 at SF11, 32 at SF7) — never a
     constant. Sync stays **0x1424** (the sync byte is not part of a region
     preset; MeshCore passes `RADIOLIB_SX126X_SYNC_WORD_PRIVATE` in
     `CustomSX1262.h`) and auto-LDRO is **off** at SF7/62.5k (2.05 ms
     symbols); SMP fingerprint `8B 07 03 01 00`, packet params
     `8C 00 20 00 <len> 01 00`. `rmesh` and the daemon both derive the
     preamble when it is unstated and move it when the SF changes; an SF11 net
     stays one flag away (`--sf 11` / `sf = 11`). Everything
     (freq/SF/BW/CR/preamble/sync/LDRO) is a flag or a per-slot config key —
     the preset is a starting point only.
 18. **An RX-buffer read is only meaningful after an RX-Done** (2026-11-24):
     SX1262 SRAM on this clone survives the soft reset a new process does, and
     the last TX frame is still sitting at the buffer offset, so a listener
     that reads `GetRxBufferStatus`/`ReadBuffer` without gating on
     `IRQ_RX_DONE` will "decode" the previous run's own transmissions. Proof:
     the openhop reference listener replayed our earlier `mc-send` frames
     byte-for-byte (3 distinct, then repeats) at a frozen rssi −115 / snr
     −9.75 — an SNR below the SF7 demod floor. `engine.rs` and `rmesh listen`
     gate on RX_DONE, which is why they correctly said rx=0 while the
     reference driver "heard" 20 frames. Keep the gate; treat an
     implausible-for-the-SF SNR or a byte-identical repeat as an artifact.
 19. **A MeshCore advert carries its sender's identity before the data**
     (2026-11-24, live + upstream `Mesh.cpp:404`/`:252`): payload =
     pub_key(32) | timestamp(4 LE) | Ed25519 signature(64) | advert data(≤32).
     Parsing flags-first reads `pubkey[0]` as the flags byte, which is how real
     adverts decoded as `adv repeater … name=None` while our (prefix-less)
     fixture decoded names fine. Node id = **pubkey prefix** (`copyHashTo`:
     "hash is just prefix of pub_key") — never the flood path (a zero-hop advert
     has none; a relayed advert carries the relay's hash). Group texts carry no
     identity at all. Signature is not verified: names/positions are claims.
     Build test adverts with `relay::build_advert`, and put the real layout in
     any fixture. See `docs/low-level-radio.md` (advert payload).
 20. **A forwarded MeshCore flood must carry our path hash** (2026-11-24,
     `Mesh::routeRecvPacket` + `Packet.h`): the copy is the heard frame with our
     hash **appended to the flood path** and the count bumped. `path_len =
     ((hash_size-1)<<6)|count`; shipped builds use a **1-byte** hash, so each
     relay adds one byte, and `MAX_PATH_SIZE` is 64. `relay::forward_for_relay`
     does the stamp; `[mc_relay] path_hash` is required by `Config::validate`
     because a verbatim copy is a storm generator (no repeater can see we
     repeated it, and the hop count never ages). Only the leading byte is used on
     a 1-byte mesh. Dedup is untouched: the packet hash is type+payload only, so
     stamped copies still dedup (bench: `len=38` copy of our `len=37` frame →
     `mc dup`). Upstream loop-detect strictness = one sighting of our hash.
     See `docs/low-level-radio.md` (flood relaying).
     **Corroborated by someone else's repeater** (captured 2026-11-25 09:54Z,
     `examples/airframes-live.hexl`): node `b40142`'s advert `11 00 …` (134 B)
     came back seconds later as `11 01 35 …` (135 B) — header untouched,
     `path_len` `00`→`01`, hash `0x35` as the path entry, payload byte-identical
     including the timestamp. Our engine logged `mc dup flood len=135` and stayed
     off the air, which is the designed answer. Keep that pair as the fixture:
     it is upstream behaviour we did not write. That capture also tells us which
     path bytes are already spoken for here — `0x35` is in use by a live
     repeater. **Reading that as "pick an unused byte" was the mistake corrected
     by fact 29**: the stamp is not a label we choose, it is our public-key
     prefix. Collisions are still a 1-in-256-per-entry accident with a benign
     failure (a dropped forward), and that is a test:
     `the_flood_loop_guard_fires_on_a_real_repeater_copy` runs that captured copy
     both ways.
     **Both repeaters on this net are now identified by path byte**: `0xb4` is
     node `b40142` ("Corruptedstack Rep", the advert in the fixture) and `0x35`
     is a second one the operator calls "Deadc0de" — seen stamping the *same*
     group text seconds apart (`15 00 4d…` → `15 01 b4 4d…` → `15 01 35 4d…`,
     payload byte-identical). The operator's app showed **one bubble with a repeat
     count of two** for that text, which is the client-side half of fact 20: the
     MeshCore node gates on the same type+payload hash we do, so copies are
     counted and never re-displayed. It also meant an un-advertised relayer was
     invisible by name — and, per fact 29, our `0xa7` stamp identified *no node at
     all*, which is the leading explanation for the operator never seeing a third
     repeat from this bench even while it was forwarding.

 21. **Check the peer's frequency before diagnosing a dead link** (2026-11-25;
     and check *our own* slot config first — fact 30 put this one in reverse):
     one-sided MeshCore results — our frames "not seen", the net heard only as
     adverts — were at least partly explained by the operator's own node
     still sitting on **915 MHz** from an earlier test, while the net and this
     bench were on 910.525. MeshCore gives the sender no feedback about that: the
     app shows nothing, the local node is happy, and our listener is correct. So
     the order of diagnosis is (a) can we hear *them* (`mc-listen`, and
     `--debug-phy` to tell "wrong SF" from "nothing transmitting"), (b) confirm the
     preset with the human, (c) only then suspect PA/ramp, sync or framing. A
     second symptom of the same class: after we TX, our own echo listen heard
     nothing even though the client received the frame — a MeshCore node is not
     obliged to repeat, and a repeater that advertises on a 2 h timer may simply
     not be up. Silence on our side after a transmit is not evidence.

 22. **A peer's reply is the only real proof our Meshtastic TX is understood**
     (2026-11-25 10:45Z, first time this has happened): `rmesh mt-send --channel
     dmb --psk <dmb psk> "ping"` from node `f00d1a2b` on channel hash `0x78`
     (906.875 MHz SF11/250) made the channel's bot (`40893fb6`) answer, and our
     own echo listener decoded it: `from=40893FB6 … ch=78 dec portnum=1
     "@!f00d1a2b 🏓PONG [RF]\nSNR:12.5 RSSI:-55"`. Two things follow. (a) The bot
     addressed *our* node id, so a real Meshtastic node received and decoded our
     header + AES-CTR payload — the cross-validation of fact 12 confirmed by
     firmware, not just by other decoders. (b) The SNR/RSSI in its text is the
     **bot's** view of our signal, which is a free link-budget measurement. The
     same window also showed the MT digipeat semantics live: the reply arrived
     with hop_limit decremented `6/7 → 5/7 → 4/7` across three repeaters, and our
     own frame came back once as a loopback copy (`from=F00D1A2B hop=2/3`). To
     re-prove TX decodability, use a bot that answers — a repeater echoing our
     frame proves only that someone heard bits, not that anyone parsed them.

 23. **A signed advert is the only MeshCore TX a peer can attribute to us**
    (2026-11-25, proven offline against MeshCore's own ed25519 **and then on air**:
    one `mc-advert` and the operator's app listed node `7d1b09` "rustrepeater
    bench"). Group texts carry no identity, and a forwarded flood copy has the
    *same packet hash* as the original, so every node that already heard it drops
    our copy via its `wasSeen` table — which is why "the companions don't see the
    repeat" is structural, not a bug, and why no clean frequency fixes it (the
    sender always dedups, and a repeater echo only proves bits arrived). An advert's
    packet hash has never been seen anywhere, `Mesh::onRecvPacket` verifies its
    signature before storing *or
    forwarding* it, and a repeater that forwards it puts *its own* path hash on our
    frame: that copy coming back is the deterministic witness. Layout facts that
    bite: message = `pub_key || ts(u32 LE) || app_data`, no padding; `app_data[0]`
    flags where `ADV_TYPE_REPEATER = 2` and `ADV_NAME_MASK = 0x80`, so a named
    repeater advert with no position is `0x82` (the live Corruptedstack advert is
    `0x92` = name+latlon+repeater); a name is mandatory (`onAdvertRecv` rejects a
    nameless one) and `isValidName` forbids `[] \ : , ? *`; a re-advert needs a
    **strictly newer** timestamp or it is dropped as a replay, so `last_ts` is
    persisted in `[state]` and the next is `max(now, last+1)`.
    `tools/mc-advert-oracle/check.sh` compiles the ed25519 from
    `references/meshcore` (not vendored) and runs a node's own verify over our
    bytes: ours VALID, a live captured advert VALID (control), a 1-bit-tampered
    copy REJECTED. It grades the frame, not the radio.

 24. **Do not diagnose through the peer's own device port** (2026-11-25): opening
    the T-Deck's `/dev/ttyACM0` asserts DTR/RTS, which on an ESP32-S3
    USB-Serial-JTAG is EN/IO0 — it **reboots the node** (that is where a
    `reboot reason: Unknown` in its log came from). A no-modem-line open
    (`O_NOCTTY|O_NONBLOCK`, no `TIOCMBIS`) does not reset it, but its console CLI
    answers `unknown command` to `ver`/`stats-*`/`help`, so it exposes nothing
    useful; TCP `:5000` answers no companion frame in any framing tried; and the
    `[WS] listening port=8765 (plain)` bridge accepts a WebSocket handshake but
    replies to nothing. The instrument for "did the net accept us" is the
    **operator's app** (a new node appearing, a repeat count), plus what our own
    receiver hears. Silence on our side after a transmit is not evidence (fact 21).

 25. **Do not assert that a simulated frame was heard** (2026-11-25, fabric e2e
    flaked 1 run in 12): at `speed = 50` a 5 s dwell is ~100 ms of wall clock and
    two boards triggered by the same frame transmit milliseconds apart, so a board
    can be legitimately deaf for the other's copy — a half-duplex radio is deaf
    while it talks, and `rustmesh-sim` models that. Assert what is *causal* (it
    transmitted, therefore it heard) plus the invariant (exactly one transmit,
    dedup holds), and when a test needs a repeat, **re-offer** the frame instead of
    assuming one landing was heard. Poll predicates must be `>=`, never `==`: an
    exact count can be stepped over between polls, and then the wait burns its
    whole budget and fails a run that was actually fine.

 26. **A bare `USB disconnect` with no error line is the cable or the power, not
     the stack** (2026-11-25): the bench lost the MeshToad and reported it as
     `usb 3-2: USB disconnect` at uptime 8068 s. Two seconds later the GPS on the
     neighbouring port (`3-1`) dropped, and 21 s after that the T-Deck (`3-3`) —
     three ports of one back-panel cluster inside 21 s, only the one that was
     physically replugged came back, and the GPS stayed absent for the rest of the
     day. `dmesg` had **zero** `device descriptor read`, `not accepting address`,
     `over-current` or xHCI errors all session. Our own failure modes look
     different: the driver's wedge was busy-timeouts *while still enumerated*, and
     a transport bug shows as an error-bearing enumeration. So the order of
     diagnosis for "the radio disappeared" is (a) is a *group* of ports gone — then
     the wiring or a hub was disturbed, (b) `ls /sys/bus/usb/devices/` and `lsusb`
     for `1a86`, and remember `rmesh devices` printing "no devices matched
     0x1a86:0x5512" *is* an absent device, not a regression, (c) only then suspect
     software. One real hardware cause to keep in mind: the SX1262 PA at +22 dBm
     pulls a current spike, so a marginal cable or unpowered hub can brown out the
     CH341's USB interface mid-TX with exactly this clean-disconnect signature — if
     it ever happens *during* a transmit rather than while the bench is being
     touched, the fix is a powered hub or a shorter, thicker cable.

 27. **An advert payload is not an air frame** (2026-11-25, found in the field by
     its length): `identity::Keys::advert()` returns the MeshCore **payload**
     (`pubkey|ts|signature|app_data`). What goes on air is the **packet**:
     `[(payload_type << 2) | route] [path_len] [payload]`, i.e.
     `build_flood_frame(PT_ADVERT, &payload)` → `11 00 …`. Handing the payload to
     `tx_frame` puts `pubkey[0..2]` in the header's place — the type nibble
     becomes something else and `path_len` claims a 27-entry flood path, so every
     peer drops it in silence. Symptom, and nothing else: the daemon's advert was
     **119 bytes** where `rmesh mc-advert`'s was **121** for the same name. The
     unit test did not catch it because it indexed the pubkey at `[0..32]`, which
     is the header once the frame is correct — a test written against the bug.
     So: every TX path builds its frame through `build_flood_frame`, and a test
     that inspects a frame goes through `Frame::parse` the way the scan loop and
     the peer do, never a hardcoded offset into the payload. `rustmesh-sim` cannot catch
     this class at all — it moves bytes and does not parse MeshCore — so the
     length comparison against the CLI, or the oracle, is the check.
 28. **Compare a TX against the tool that already works before trusting a new
     path** (2026-11-25): the daemon and the CLI signed identical adverts and only
     one reached the net. Two independent implementations of the same intent, run
     against each other, found in one number what no amount of unit testing found.

 29. **A MeshCore flood-path hash is the repeater's public-key prefix, not a
     label we choose** (2026-11-25, the reason "nobody ever sees our repeat"):
     `Mesh::routeRecvPacket` appends `self_id.copyHashTo(...)`, and
     `Identity::copyHashTo` is `memcpy(dest, pub_key, len)` — "hash is just
     prefix of pub_key". A repeater's 1-byte stamp is therefore its node id's
     leading byte, and a peer resolves a path entry with `Identity::isHashMatch`,
     which compares that entry against `pub_key`. Stamping a byte we invented
     (`0xa7`) still produces a frame every node forwards and counts — dedup is
     `sha256(type‖payload)`, path excluded — but it matches **no identity**, so a
     client that counts or names repeats can never show us. The live pair proves
     the rule: `b40142`'s advert pubkey starts `b4 01 42` and its copy of a group
     text carries path byte `0xb4`; the same text carries `0x35` from the other
     repeater. Fix: `[mc_relay] path_hash = "auto"` derives the stamp from the
     `[mc_advertise]` identity (`Keys::path_hash()`, same bytes as the node id —
     `0x7d` for node `7d1b09`), `Config::validate` refuses `auto` with no identity
     to derive it from, and `engine` warns when hand-written bytes disagree with
     the identity. Also pinned by a test that **grades our forward against
     someone else's**: `forward_for_relay(original, [0xB4,0,0])` and
     `[..., 0x35,0,0]` reproduce the two captured copies byte-for-byte, so if a
     repeat goes unattributed the suspect is the *value* of the stamp, never the
     framing. Two corollaries worth keeping: a repeater can only be attributed if
     it also advertises (fact 23 — we do now), and **a node never repeats its own
     frames** — the packet hash is recorded on transmit, so to watch our repeat
     fire, the *operator* has to send the text.

 30. **A MeshCore slot left on Meshtastic's sync word is deaf, in both
     directions, and looks exactly like a quiet net** (2026-11-25 — the real
     reason the operator never saw a third repeat): `Slot::sync_word` defaulted to
     `0x24B4` regardless of protocol, and every working MeshCore config in the
     tree had set `sync_word = 5156` (0x1424) by hand. The standing run's config
     omitted it, so the bench scanned MeshCore air with a sync word MeshCore never
     transmits. The SX1262 filters RX on register 0x0740, so a non-matching sync
     gives **rx=0, crc_err=0, not even a preamble** — the signature of silence,
     which is what we kept reporting, right up to the moment the operator's app
     was counting two repeaters copying their frame while our counter stayed at
     zero. Same register on TX, so a MeshCore peer cannot receive us either: that
     is why `rmesh mc-advert` (whose preset sets 0x1424) put a node in the
     operator's app while the daemon's adverts, byte-identical and accepted by the
     oracle, went unmentioned. The 2026-11-24 relay evidence is unaffected — that
     config named the sync word. Fixes: the default follows `protocol` (like
     `Slot::preamble()` already did), `Config::validate` **refuses** a slot whose
     sync word cannot receive its own airframe, and
     `examples/config.mc-scan.toml` scans the MeshCore presets (910.525/915 MHz ×
     SF7/SF11 + a BW125 probe) as a monitor with `[capture]`, whose banner line
     `meshcore … sw=0x24B4` is what surfaced this. Ordering rule to keep: **"the
     air is silent" requires that we have proved we can hear something** — a
     loopback (`tx-test`'s `[PASS] loopback echo`) or a peer the net confirms.
     Then the differential is which air, not whether we are alive.

 31. **A peer's copy of our own advert is the MeshCore-TX witness this bench can
     make alone** (2026-11-25, live ~30 s after fact 30's fix): we transmitted a
     121-byte advert as node `7d1b09` and **both** repeaters put it back on air —
     `11 01 b4 7d1b09…`, `11 01 35 7d1b09…`, payload verbatim. `Mesh::onRecvPacket`
     verifies an advert's Ed25519 signature before it stores *or forwards* it, so a
     copy proves receipt **and** accepted identity. The engine reports it as
     `mc tx-witness <TYPE> hops=… path=… — repeated on by <stamp>`, printed *before*
     dedup because a copy shares the packet hash of the frame it came from (fact 20);
     `mc dup` now names type/hops/path, because these two landed as `mc dup flood
     len=122` and said nothing. Two rules follow. (a) "our TX was not received" may
     only be claimed when no witness appears **and** the air is proven live (fact 21).
     (b) The missing third repeat is now known to be **client-side**: our copy is
     structurally identical to the two foreign copies that do count, and at the pinned
     SHA a duplicate group text is dropped by `_tables->wasSeen()` before it reaches
     the chat layer (`Packet::calculatePacketHash` = SHA256(type||payload), path
     excluded), so whatever increments the app's repeat badge lives below this
     library (MeshFDK/MeshCoreApp, not vendored). Do not re-audit the wire format for
     this symptom; ask the operator what the badge is counting instead.
     **SUPERSEDED by fact 32** the same evening: our forwarded copies were not on
     the air at all, so there was never a badge question to ask. What survives here is
     the witness mechanism, rule (a), and the observation that our framing is
     byte-identical to a foreign repeater's.
 32. **A transmit issued from the RX dwell never leaves this chip, and `tx_frame`
     cannot tell you** (2026-11-25 — the explanation the MeshCore relay mystery was
     waiting for). SetTx is valid only from STBY_RC/STBY_XOSC. `enter_rx(u32::MAX)`
     runs at the end of every scan-loop iteration and the relay queue re-tuned only
     when the *slot changed*, so on a one-radio bench a queued MeshCore forward wrote
     the FIFO and issued SetTx **from RX**: the chip ignores it, no preamble goes out,
     and because this clone never latches TxDone (§1.3-16) the airtime guard expiring
     made `tx_frame` return `Ok(())`. Our own frames and adverts go through
     `emit_frame`, which does standby→freq→params first, and both repeaters copy
     those — which is how one radio came to have "proven MeshCore TX" next to a
     relay nobody had ever received. The split is exact and it is not about content:
     our copy's header, stamp and length are byte-identical to a foreign repeater's
     (fact 20's fixture). Three fixes, each wanted on its own: `tx_frame` calls
     `standby_rc()` before any TX register (as RadioLib does) so no caller can send
     from RX; the queue re-asserts the slot's frequency and LoRa parameters through
     `tune_for_tx`, the call `emit_frame` already made; and `rustmesh-sim` refuses SetTx
     from RX, which turns the rule into a test —
     `rustmesh-radio::tests::a_transmit_from_the_rx_dwell_reaches_the_air_because_tx_frame_leaves_rx`
     fails the moment the standby is removed (verified by removing it). Afterwards
     `rspike`: 6x `[PASS]`, TX one-shot TxDone in 562 ms.
     **How to confirm it on air, and what does not count.** It needs a *third-party*
     text (a node never repeats its own frames, fact 29): the operator sends on
     `dmb`, our log shows `mc fwd ...` then `on air slot ... prio=Relay`, and
     `tools/mc-node-watch` prints `RX GRP_TXT ... path=7d` — an independent node
     holding our copy. Two tempting substitutes are invalid. A `path=7d b4` chain
     cannot form, because both repeaters hear every original and drop our copy at
     their own `wasSeen` gate without stamping it (fact 20). And the bench does not
     reliably hear its own air — `tx-test` now reports "no echo heard (normal if the
     antenna is radiating into free space)" — so the 2026-11-22 `[PASS] loopback
     echo` was probably someone else copying us, not self-loopback. Silence after a
     transmit is still not evidence (fact 21).
     **CONFIRMED ON AIR 2026-11-26 08:32Z, and the instrument that proved it.**
     `tx_frame` now returns a `TxReport`: GetStatus sampled immediately before SetTx
     (reliable there — the chip is still in standby) and the IRQ word read after the
     burst window closes. A real burst latches TxDone (`0x0001`) even on this clone,
     so `irq=0x0000` against the register `tx_frame` cleared just before SetTx is the
     fingerprint of a transmit that never happened, and `mode != 0x20` before SetTx
     is the fingerprint of a chip that was somewhere else. Both print on the
     `on air` line next to the first 8 frame bytes. Three relayed third-party texts
     showed `mode=0x20 irq=0x0001 f=15017d...` every time, the witness node logged
     `path=7d` records, and the app counted 3 repeats. **The residual flakiness is
     the receiver's, not ours**: at `.162` every repeater's copy lands ~2 of 3 times
     (b4 2/3, 35 2/3, ours 2/3 — identical), so the app shows 3 repeats only when it
     catches all three, roughly 1 message in 3. **Timing**: the peers' copies leave
     +0.0..+0.84 s after the original (measured at our antenna); the fixed
     `forward_delay_ms = 1200` left ours at +1.22 s — the slowest on the air, and
     only 70 ms ahead of the latest foreign copy in one capture — so the standing
     config now runs `[mc_relay] contention = true`, the grid shipped firmware draws
     from. The earlier "grid test also negative" was the app badge grading a TX path
     that (fact 32) never left the chip; the grid was never the suspect. Witness-side
     corrections that came with it: the two bytes after `0x88` in a record are SNR
     (quarter-dB int8) and RSSI (dBm int8) — MeshCore's own companion codec calls
     this `LogRxData` — not a record id plus an unidentified byte; `0x83` is the
     companion push `MsgWaiting`, not junk; and the watcher is now supervised
     (reconnects, stderr captured) because an instrument that exits quietly turns
     "no `path=7d`" into a lie — the previous one died mid-capture at 23:59 and
     07:15, and the 07:04 relays flew unwitnessed.

 33. **A rebroadcast is a role-derived delay, not a flat 200 ms** (2026-11-26;
     the MT relay path now implements firmware's `DeviceConfig` roles). `[relay]
     role` picks the rebroadcast window: `router` (early, `random(0, 2 * CWsize) *
     slotTime`), `client` and `router_late` (late, `2 * CW_MAX * slotTime +
     random(0, 2^CWsize) * slotTime`), with CWsize derived from the SNR the frame
     arrived with (`map(trunc(snr), -20, 10, CW_MIN=3, CW_MAX=8)`). A frame with no
     measured SNR (offline replay, a failed `GetPacketStatus` read) takes the
     unweighted path — utilization 0 → CW_MIN — so `random(0, 2^CW_MIN) * slotTime`
     for every role. Dupe handling: ROUTER never cancels a pending relay; CLIENT
     cancels it (another node already rebroadcast it — repeating would storm the
     net); ROUTER_LATE keeps it but pushes it out to the late window end
     (`clampToLateRebroadcastWindow`, which reads the queued packet's own SNR).
     `rebroadcast_verdict` now also rejects id-0 packets outright
     (`NextHopRouter::perhapsRebroadcast`). A fixed `[relay] backoff_ms` pins the
     delay as an escape hatch (lab configs); committed examples use the model
     (`role = "client"`, the default). Documented deviations: the Arduino `map`
     clamp, no CLIENT_BASE (no favorited-node rule), no `transport_mechanism` in
     our header decode (the LoRa-only guard in `perhapsCancelDupe` cannot be
     implemented — the dupe handling applies to every decodable broadcast frame),
     no hop-upgrade path (`removePendingTXPacket`), no `isRepeated` re-relay, and
     same-air bridge shifts carry no SNR (the egress radio never heard the frame,
     so a SNR would be invented). MeshCore is unchanged: its forward delay keeps
     the fixed-or-contention grid model, falling back to 200 ms (constant) when
     `[relay] backoff_ms` is unset. The cost of the default-client path is real:
     at SF11/250 with a good SNR, the late window is ~0.7 s floor and up to ~12 s;
     a repeater that wants the early window sets `role = "router"`.

 34. **RX coverage is structural, and the dwell is derived per preset family**
     (2026-11-27, Phase 3). Two facts the bench now states instead of discovering
     the hard way. (a) `coverage.rs` models a slot as heard only if a frame
     *completes* inside the dwell: usable window = `dwell − airtime`, cycle =
     `Σdwell + 15 ms/switch`, coverage = `window/cycle`; a dwell below the frame
     airtime is 0 % (the startup banner WARNs). For the two-slot combined plan at
     a 128 B frame that is `cycle=3327 ms`, window `250 ms` per slot, **7.5 %**
     each — the honest read of time-sliced RX. Smaller real frames score better
     (a ~60 B MT text at SF11/250 is ~1.04 s ⇒ ~36 % for the same dwell), which
     is why the dwell default assumes 128 B and prints its coverage rather than
     hiding it. (b) Dwell is **derived, not a flat 1500 ms**: `dwell = airtime(128 B)
     + 250 ms headroom`, floored at 500 ms — 2250 ms at SF11/250 (MT) vs 1047 ms
     at SF7/62.5k (MC). The flat old value was *blind* for the SF11 slot (a
     1500 ms window cannot hold a 2.0 s frame); with the derived values both slots
     have a nonzero window. `[relay] rx_timeout_s` is now consumed (default 10 s;
     `0` = infinite): the chip drops out of RX on its own and the idle branch
     re-arms **after `standby_rc()`** — SetRx from RX is ignored by this clone,
     exactly the fact-32 mode rule — so a finite window cannot leave the radio
     deaf. `replay` also resolves `path_hash = "auto"` from an existing identity
     file (read-only, never creating a key), so the combined shape is gradeable
     with no radio. On-air smoke 2026-11-27: both slots armed (`sw=0x24B4` /
     `0x1424`), coverage banner correct, advert TX `mode=0x20 irq=0x0001` on the
     MC slot; a peer's copy (~2.8 s later in the single-slot run) can fall on the
     other dwell in a 2-slot scan, and silence is still not evidence (fact 21).


 35. **CAD works; `CAD→set_rx` is the hand-off, and the "~36 ms fixed
     cost" was our own TCXO delay** (revised 2026-11-27).
     Fact 13's "CAD is absent" is retracted: the old probe sent `0xC1`
     (SetFS) instead of SetCAD `0xC5`, and `enter_cad` had the
     SetCadParams fields misordered. After the fix
     (`0x88`+`0xC5`, standby first, `[symbols, detPeak, detMin,
     exitMode, timeout24]`) the bench gives `cad_done=50/50` and real
     detections. Three findings that shape the scanner:
     - **`CAD_RX` (exit_mode `0x01`) is not usable here.** The chip
       enters RX itself, bypassing this clone's `0x88/0x11/0x0736` RX
       re-arm: mode becomes `0x50` and no RX_DONE ever follows (verified
       twice, `SetTimerOnPreamble 0x9F` added). What works is yayrf's
       "CAD decides" half only: CAD with exit `0x00`, then on
       CAD_DETECTED call the known-good `set_rx()`; the bench decoded
       2 of 3 detections (`[PASS] CAD->SetRx delivered a decodable
       frame`). So the scanner may use CAD as the *trigger*, not as the
       receive path.
     - **The fixed visit cost was self-inflicted.** `rspike` called
       `set_dio3_tcxo_voltage(0x02)`, whose bytes wrote a **21.5 ms**
       TCXO start (`00 05 60`) while its doc comment claimed 5 ms.
       CAD visit time tracks the *programmed* delay one-for-one: at
       SF7/62 one symbol was 31 ms before and 12 ms after restoring the
       verified 5 ms value (`00 01 40`), and 5.5 ms at 0.25 ms.
       `open_radio` already wrote `00 01 40`, so the daemon never paid
       the "36 ms"; the lab probe did. The helper now sends the 5 ms
       value, and `--cad-cost` prints the real model.
     - **The two-slot scan fits.** Measured full visits (retune from the
       other slot + standby prelude + CAD params + CAD, median of 3,
       5 ms TCXO): MT SF11/250 `n=1 28 ms`, `n=2 36`, `n=4 51`;
       MC SF7/62 `n=1 16 ms`, `n=2 17`, `n=4 21` (`CadStart::Current`
       is ~1 ms cheaper than `StandbyRc`; `StandbyXosc` is never
       better). MT(2 sym)+MC(2 sym) ≈ **53 ms**, inside MeshCore SF7's
       65.5 ms preamble minus a 3 ms margin (62.5 ms). yayrf's 4-symbol
       SF≥9 default does *not* fit (≈68 ms), so the planner must halve
       the costliest slot to 2 symbols. That makes the yayrf-shaped CAD
       scan viable on this bench with the daemon's TCXO delay.
       `CadStart::{StandbyRc, StandbyXosc, Current}` +`enter_cad_from`
       expose the prelude, and `rspike --cad-cost` / `--cad-tcxo`
       measure it; `RR_FREQ` moves a probe run off the primary channel.
     - `rustmesh-sim` now models CAD (2026-11-27): exit `0x00` latches
       CADDone/CadDetected and returns to standby, `CAD_RX` `0x01`
       enters RX and never delivers a frame (fact 35's dead end),
       and an injected frame or a peer mid-TX is detection. The
       scanner path (`[relay] scan = "cad"`) is covered by an engine
       sim test, so the offline suite means something.
     - **The scanner is on air**: `[relay] scan = "cad"` (opt-in then;
       **the default since 2026-12-22**, operator ask: work like yayrf out
       of the box) reads `CadStart::Current` + 2 symbols
       on SF11 and 2 on SF7, RXEN high, exit `0x00` then `set_rx()`.
       On a two-slot monitor run the banner printed
       `scan cad: symbols [2, 2] cycle 54 ms … fits` and both dmb
       texts (`ch=78`) decoded, repeats included. Two fixes without
       which it did not work: (a) **RXEN must be high during CAD**
       (else the FEM is off and the chip detects noise: 75 hits, 0
       frames); (b) a hit must be armed with a **short 8-symbol probe
       window + `SetStopRxTimerOnPreambleDetect 0x9F`**, then extended
       to the frame's full airtime once `HEADER_VALID` latches —
       otherwise a 2-symbol false alarm pays a whole header window,
       and a truncated header window cuts real SF11 frames before
       RX_DONE.

 36. **LBT on TX is yayrf's scheduler, and a busy channel defers rather than
     talks over it** (2026-11-27, opt-in `[relay] lbt = true`). Before a
     queued relay leaves, one CAD on the egress slot (RadioLib's symbols
     for the SF — 4 above SF9, 2 below) answers "is the air free". Busy
     requeues the item with a 120/240/360/480 ms retry (`getCADFailRetryDelay`);
     a channel continuously busy past `lbt_force_ms` (default 4000 ms, yayrf
     `CAD_FAIL_MAX_MS = 4s`) is transmitted anyway (`TxForce`). A clear CAD,
     a forced TX, or any other transmit ends the episode. A CAD *command*
     error logs and transmits — a probe failure is not evidence of a busy
     channel. Companion `ctl send` and scheduled adverts still leave at once
     (operator/identity traffic) and reset the episode like `on_tx_done`.
     Off by default so an existing deployment's air behaviour does not
     change silently; `config.cad-scan.toml` and `config.combined.toml`
     enable it. Testability was the design constraint: `lbt_decide` is a
     pure function (retry spread and 4 s force pinned by tests), and
     `rustmesh-sim` gained `Medium::set_channel_busy`, the foreign-carrier hook
     that makes a CAD busy answer without a real transmitter — the engine
     test proves a queued relay is deferred at 40 ms and then forced past
     the cap. Do not put `set_channel_busy` into a production path: it is a
     harness lie that only CAD is allowed to see.

 37. **"Am I still in RX?" is a question for the chip, not for the clock**
    (2026-11-29). RX is armed with a *chip-side* timer (`SetRxTimeout` ticks in
    `enter_rx`, from `[relay] rx_timeout_s`), so the chip goes back to standby by
    itself and stops hearing, and nothing about `Instant::now()` says so. The
    loop's own window test (`rx_armed_at.elapsed() >= rx_timeout_ms`) is a
    different clock, and between them the radio could be mute for the rest of a
    window the loop still believed was open. Under `[radio.sim] speed` that is
    not theoretical: `speed` compresses the **chip's** timers and not the host's,
    so a simulated board armed for 10 s was deaf 19 seconds of every 20 — which
    is why a second sim board in a fabric test reported `rx = 0` while `rustmesh-sim`'s
    own two-board test passed. On hardware the same gap is every unrequested exit
    from RX — an expired timer, a mode that never took, a standby after a failed
    read — and fact 32's rule is that a mode is something you read, not something
    you remember. The loop now asks the chip: `radio.is_rx_mode()` (GetStatus,
    mode bits `status & 0x70 == 0x50`, §1.3-3), under four constraints so it
    cannot damage the proven RX path — it runs only on a poll with **no frame
    event pending** (it must never delay a buffer read), it is rate-limited to
    once per `RX_MODE_PROBE` (200 ms) against a loop that otherwise reads GetIRQ
    every 20 ms (a GetStatus costs a busy-wait, so an eager probe lengthens the
    dwell it is measuring), it needs **two** agreeing non-RX readings
    (`RX_AWAY_READS`) because one odd readback is not evidence (§1.3-11), and a
    read that *fails* is not evidence either, so that case falls back to the
    clock. Re-arming goes through `standby_rc()` first — the fact-32 mode rule,
    SetRx from RX is ignored. The elapsed-window test stays as well: it is also
    the periodic refresh of the RX gain boost that every standby drops (§1.3-8).
    `rustmesh-sim` expires an armed RX window for real and answers `is_rx_mode` false
    afterwards, so the rule has an offline test
    (`a_radio_that_left_rx_is_armed_again`).
 38. **Every transmit path must move every view that describes it** (2026-11-29):
    the `[nodeinfo]` branch of the scan loop called `engine::push_identity` after
    it transmitted, the `[mc_advertise]` branch did not — so a bench that
    advertised on a 15-minute timer kept answering `sent = 0` and the *previous*
    `next_epoch` on `GET /api/status` until something else pushed, which is a
    page that lies about the one thing a scheduled identity is supposed to prove.
    Both branches now end in the same
    `push_identity(cfg, shared, nodeinfo, advert)`, whose two `Option`s *are* the
    armed/disabled answer (a table that is enabled but has no scheduler — a
    monitor run, a fabric radio whose slots belong to another board — is still a
    row, with `armed: false`). Same shape as `set_stats`: the engine tells, the
    API never infers. The same run also needed the loop to honour **both** stop
    handles: the top of the scan loop read `shared.stop_requested()` (what
    `rmesh ctl shutdown` parks) *or* the `Stop` it was handed, because a caller
    that supplies a view of its own (a test, a future embedded start) must not
    end up with a run nobody can stop.
 39. **A `tx` row on the MQTT bus is a receipt, never a decision** (2026-11-29).
    `<root>/tx` publishes the three kinds the engine logs *after* a burst
    (`tx`, `mc-adv`, `nodeinfo`) — the same list `AirActivity.tsx` calls `isTx`,
    and now pinned by a test that scrapes `engine.rs` for `push_tx("<kind>", …)`
    in the `Ok` arms and asserts the list both ways. The first version of the
    filter also allowed `tx-mt`/`tx-mc`/`bridge`, which are the engine's
    *decision and drop* lines ("relay queued", "mc fwd skip", "bridge drop → duty
    budget"): a would-be transmit on a bus that claims transmits is the exact
    dishonesty this project's UI rule forbids. The `chip` field on a row is the
    fact-32 receipt (`mode`/`irq`) copied out of the line verbatim, and it is
    **absent, never `0x0000`**, when the line carries neither — every on-air path
    writes one today, so an absent one means a path that read no register.

 40. **A retained Last Will is the only evidence of a killed publisher, and a clean
    stop has to beat process exit to say anything else** (2026-11-29, mosquitto
    2.0.22). `kill -9` the daemon and the broker still answers `GET <root>/status`
    with `online:false reason:"connection-lost"` — the will rode in the CONNECT,
    retained, on that topic. Nothing else in that payload is true any more, so it
    states no counters at all: a value frozen at the last poll would be read as
    "still this". The ordering that matters: `rmesh ctl shutdown` parks the stop,
    the scan loop leaves at the top of its next iteration, `flush_state` runs, and
    then `Publisher::finish(GOODBYE_GRACE)` = **2800 ms** — the loop waits for the
    publisher's last act, a retained `online:false reason:"clean"` PUBLISH, *before*
    the session sends DISCONNECT. Without that wait the process exits first, the
    broker sees a socket closed with no DISCONNECT, and puts the will over our own
    statement: an honest run recorded as a crash. Measured on the test broker — the
    retained document after `shutdown` is `reason:"clean"` with `"note":"the daemon
    published this before it stopped, and cleared its own will"`; after `kill -9` it
    is `reason:"connection-lost"`. Two corrections to how this was first read:
    `mosquitto_sub` has **no `-1`** in 2.0.22 (`Error: Unknown option '-1'`) — read a
    retained value with `-W 1` or `-C 1`; and the "a cleanly-disconnecting subscriber
    erased it" mechanism did **not** reproduce (every subscriber CONNECT says *No will
    message specified*, and the retained will survived repeated reads), so that
    mechanism is unconfirmed. The rule to keep: read with `-W`/`-C`, and prefer
    `shutdown` for any run you want an honest trail from (the same reason it is how
    to get the `[state]` flush — see the `shutdown` note in Commands).

 41. **A supervisor's stop was a crash: SIGTERM now parks `engine::Stop`**
    (2026-11-29). Nothing in the tree handled a signal (`libc::signal`,
    `tokio::signal`, `ctrlc`, `signal_hook` — all absent), so SIGTERM took the
    default action and the process died **102 ms** after `docker stop` began:
    no `flush_state`, no `Publisher::finish`, so the broker answered
    `reason:"connection-lost"` for a run that was stopped on purpose. Fact 40
    described the ordering but assumed someone would ask politely; a container
    host only ever asks with a signal, so that whole mechanism was unreachable in
    the deployment it was written for. `signals::install(&stop)` (rr-daemon) puts
    a `SIG_ACK` handler on SIGTERM and SIGINT that only stores the signum in an
    atomic, plus one watcher thread that parks the same `engine::Stop` the socket
    verb parks — signal-safe because nothing is allocated or locked inside the
    handler. Measured after the fix: **305 ms** to exit, log lines `signal 15 —
    stopping cooperatively…` then `stopping on request`, the `[state]` file
    written, retained status `reason:"clean"`. Inside docker's default 10 s and
    systemd's 90 s `TimeoutStopSec`, so neither needs tuning (the unit sets 15 s
    only to make a wedged run quicker to kill). **A second signal restores
    `SIG_DFL` and re-raises**, so Ctrl-C twice leaves immediately, exits 130, and
    skips the flush — the escape hatch an operator with a wedged run needs, and
    the reason the handler does not simply block the signal forever. Ctrl-C now
    flushes, which reverses the old AGENTS.md caveat ("Ctrl-C skips the flush"):
    what skips it now is a *second* signal or `kill -9`.

 42. **A bus publisher has to answer "is it publishing?" from the inside** (2026-11-29).
    `GET /api/status` carries an `mqtt` block (`server::BusView`) whose whole purpose is
    to separate *"no `[mqtt]` table"* from *"[mqtt] is configured and the broker is
    refusing us"* — those two look identical in a log nobody is watching. The rule that
    makes it honest is **who writes it**: the connection fields (`connected`, `broker`,
    `client_id`, `since_epoch`, `last_error`) are pushed by the **publisher thread
    only** — at CONNACK, at a failed connect, and at a clean DISCONNECT — because a
    reader cannot know what the thread is between; `publishes` is the one exception, an
    atomic on `Shared` that the publisher bumps once a PUBLISH has been written
    (`Shared::note_bus_publish`). When `mqtt::start` never spawns a thread (disabled, no
    `url`, or no credential in either the environment or the file) it answers the row itself:
    `bus_view_off(&Mqtt, radio, fabric)` takes the table, not a bool, so a **refused**
    start is `configured: true` + `last_error` naming the credential that is missing —
    and it names
    the broker, client id and topic root the file asked for, derived through the same
    `broker()`/`client_id_for()`/`root_for()` calls `Session::new` makes, because a row
    that says "this run wants a bus" beside an empty broker reads as "no broker was
    configured" about a file that names `mqtt://broker.lan:1883`. `connected` and
    `since_epoch` stay `false`/absent: no thread saw a CONNACK. An absent table is
    `configured: false` with the
    sentence `"[mqtt] is absent or has enabled = false: this run publishes nothing"` — a
    TOML file with no `[mqtt]` deserialises to exactly the same `Mqtt::default()` as
    `enabled = false`, so the view cannot tell those apart and must not pretend to. Two
    details that are easy to get wrong: `last_error` is kept **through** a reconnect
    (the operator's question is *why*, and a retry that clears it answers nothing —
    `since_epoch` is what says how long the current state has held), and a live `note`
    names the reconnect delay the thread is actually sleeping (`retry_delay`), so the
    page cannot promise a reconnect later than the code will attempt. `publishes` is
    **frames the broker's socket accepted**, not broker-acked: a QoS 1 PUBACK may still
    be outstanding, and a PUBLISH whose write failed is not counted (default `[mqtt]
    qos` is 0), which the docs and the field name say. Measured against mosquitto 2.0.22
    in three states — connected (`publishes` climbing), broker down (`configured: true,
    connected: false, last_error = "127.0.0.1:1 refused the connection — is the broker
    running?"`), broker back up (connected **and** still carrying the old `last_error`)
    — plus the no-table case; `tools/mqtt-smoke/run.sh` grades connected, refused and
    absent. No field in this view can ever carry a password or a token: the table's own
    credential is the name of an **env var**, and no web credential — the admin
    password in any of its three forms, nor the bearer token that used to be a second
    one — is in this struct at
    all — the same rule that keeps a node's name and key path off the bus, because a
    state anyone on the LAN can `curl` is not where a secret belongs.
    **The dashboard row this feeds is a `Fact` in the overview's existing Runtime-policy
    table** (`Dashboard.tsx::busNote`) — no new card, no new CSS — and it assembles only
    the parts the daemon answered: broker · client id · root · QoS, uptime only with
    `since_epoch`, the frame count spelled *"frames written to the broker … written, not
    acknowledged"*, `decoded text goes on the bus` only when `plaintext`, the retained
    `last_error` labelled `last failure this run recovered from` while connected, and
    `no broker address was resolved` when `broker` is absent. With no `mqtt` block the row
    is not rendered at all. Grading it needed three harness rules learned the hard way:
    **one web port per phase** (a shared port let a phase read the *previous* phase's
    daemon, whose cooperative stop takes up to a dwell), **events not sleeps** at phase
    boundaries (poll `connected`, poll the broker's port — the reconnect backoff is
    1/2/4/8 s, so a fixed sleep is either flaky or slow), and **a unique `[mqtt]
    client_id` per invocation** — a straggler publisher from an earlier phase under the
    same id evicts the new one (MQTT-3.1.4-2) and puts a `recovered from` note under the
    `connected and publishing` heading, which reads as a daemon that both is and is not
    connected. One daemon with one broker makes exactly **one** CONNECT, verified against
    the broker log.

 43. **`GetRssiInst` (`0x15`) is real on this clone, and its answer is only a
     level while the chip is in RX** (2026-11-29, `rspike --noise 30`). 30/30
     reads on idle 906.875 MHz air were plausible and stable (raw `0xac`–`0xb0`
     = −86…−88 dBm); the three reads taken once the chip had left RX answered raw
     `0xff` → −127 dBm. So the failure mode is not "opcode absent" (the 2026-11-22
     fear) but "read in the wrong mode" — fact 37's rule with a new value: the
     *reading* is only valid in the mode you checked for. Consequences kept in
     code: `get_rssi_inst_raw` returns the byte, `rssi_inst_plausible`
     (−125…−20 dBm) decides, and an out-of-band read is **no sample** and is
     counted, so `/api/noise` degrades to `source: "unavailable"` plus a rejected
     count instead of a floor of 0 dBm. Measured floors through the daemon:
     −84 dBm (MT SF11/250) and −98 dBm (MC SF7/62.5k), ~36 dB and ~28 dB above
     the arithmetic thermal floor — noise figure plus environment, and nothing
     here separates the two. Long-form: `docs/low-level-radio.md` §13.

44. **The survey grid's physics, measured on air** (2026-12-01, `rspike
    --scan-probe`, third run — the first run's arm code was right about the
    hardware but wrong about its own bookkeeping, and the second run's rate
    window never closed; see the probe's own comments). The MT air was busy
    ~16% of the 90 s control window and every number below is from that run.
    - **CAD sees its own air mid-payload.** 11 real frames (10 MT decodes +
      1 CRC-fail) classified on the SF11/250 own-combo; hits began
      +242…+1142 ms after frame start against a 131 ms preamble — a
      2-symbol CAD window fires during the payload, not only at preamble.
      Hit fraction 13.9% ≈ busy 16.2% ≫ preamble share 6.6%, which is the
      fingerprint of payload-triggered detection.
    - **Cross-combo CAD is blind, at every shape tested** (SF7/250,
      SF11/125, SF11/62, SF7/62, SF9/125 against the SF11/250 air): target
      hit rates ≈ the quiet side's false alarms, zero decodes, and no
      at-arm separation (tgt 0–3 vs qui 0–4 arms ≥ floor+10 dB). LoRa CAD
      correlates chirp slope (BW/2^SF) and no two grid combos share one.
      **A survey must probe every (freq, SF, BW) combo itself.**
    - **detPeak is the false-alarm lever, and real frames survive it**
      (quiet side, 2-symbol CAD, SF11/250): sf+13 → 14.4%, sf+16 → 2.4%,
      sf+19 → 1.6%, sf+22 → 0.8% per visit; **the busy target at sf+19
      still answered 8.6% vs quiet 1.6%** (5.4×) — measured on live air,
      not inferred. sf+16 is the survey default (9× fewer false arms than
      sf+13, still catching frames); sf+19 costs ~half the detections.
    - **False-alarm floors per combo** (per visit, sf+13): SF11/250 14%,
      SF9/125 23%, SF7/250 4%, SF11/125 18%, SF11/62 17%, SF7/62 5%.
      These are the survey's fixed cost per visit; baseline rows measure
      them live.
    - **At-arm RSSI separates strong frames from false alarms cleanly**:
      real frames armed at −17…−26 dBm, false alarms at the −86…−88 dBm
      floor. At floor+10 the separation catches strong frames only
      (tgt 8 vs qui 3); weak frames (−86…−88 copies) need the outcome.
    - **The energy map is SF-agnostic and cheap**: GetRssiInst sweep =
      67 ms/frequency → a 902–928 MHz pass at 250 kHz steps ≈ 7 s, and the
      busy MT air ranked first (906.750 MHz, −23 dBm). Absence of energy is
      not emptiness (fact 21) — it is an ordering hint, never a verdict.
    - **OPEN: BW62.5 arm reads are 100% rejected.** Every SF7/62 and
      SF11/62 arm's GetRssiInst answered raw `0xff` (18/18 and 34/34) while
      BW125/250 arms read fine. Cause unresolved; fact 43's rule already
      handles it (rejected = no sample, counted), so the survey's level
      evidence degrades on 62.5 kHz rows but decode evidence still works.
    - The glue gate held under fire: 43 target-side arms on false alarms
      all landed as honest `t/o`, and the quiet side decoded **zero** in
      every phase — a quiet decode would have meant the gate leaked.
    - **A coarse grid point can detect an air it cannot demodulate** (the
      first trial's lesson, 2026-12-01): the survey sat on the 250 kHz-step
      points 906.75/907.0 while the MT air's center sat at 906.875 — the
      exact midpoint — and decoded **zero** across ten minutes of air the
      `mt-listen` check proved live (3 frames/min). CAD detects through the
      skirt (±BW/2 still answers), the demodulator does not. That is why the
      engine survey grew the **refinement tier**: a coarse row that keeps
      detecting (≥3 hits) or a frequency the energy map ranks ≥ floor+8 dB
      earns a fine lattice walk — `bw/4` steps out to ±step/2, which always
      contains the midpoint — and those points record their own rows. The
      probe's own sweep labels knew this (`← MT air (off-center)` at
      ±125 kHz); the survey had to learn it the hard way.
    - Survey rows persist in `[state]` (`survey:` key) and a restarted run
      restores them — a survey accumulates across bounded runs.
    - **The trial verdicts, graded 2026-12-01 (900 s run, step 125 kHz,
      detPeak sf+13, 3730 rows):** the survey DETECTED the live MT air at
      its own grid point and DECODED one of its frames —
      `906875000/11/250/meshtastic: 7 visits, 2 hits, 1 decoded` — while the
      ±125 kHz skirt rows got hits with **zero decodes** (906.75: 2 hits/0
      dec; 907.0: 3 hits/0 dec), fact 44's split confirmed live: detection
      reaches ±BW/2, demodulation needs the center. With `step = 125` the
      air sits ON a grid point, so the coarse arm itself is the decoder;
      the operator's `step_khz` is the practical lever for any air. The
      demod question at ±BW/4 (the fine lattice's farthest point) stayed
      unmeasured — the fine tier fired and recorded rows, but this trial
      could not grade it because the air no longer needed it. Overall
      2007 hits / 16368 visits = 12.3%, the sf+13 false-alarm floor
      dominating — which is exactly what the baseline rows price. The
      engine's rotation behaved as designed: it moves a combination only
      on detecting arms that produced no frame artifacts (the wrong-sync
      signature), never on an arm that latched partial decodes (the
      frequency skirt — rotating on it would hand the fine tier a wrong
      sync word).
    - **The sim's park model now mirrors this physics** (2026-12-01,
      `657fd48`): parked/InFlight frames carry the sender's airframe
      frozen at inject time; `hearable()` gives CAD detection the ±BW/2
      skirt and demodulation ±BW/4; a skirt-only pull latches the
      header-error artifact and re-parks the frame; `0x9F` holds a window
      while a matching park is queued (the preamble is audible before the
      frame arrives). The pull's `airframe: mine` stamp was the bug that
      made every pull a full delivery — the survey sim tests were grading
      a lie until it was removed.
    - **The demod skirt is measured** (2026-12-01, `--demod-skirt`, direct-armed
      RX at the MT air's center, ±BW/8, ±BW/4, 60 s each, air live — center
      decoded 8): ±BW/8 demodulates **fully** (29 frames, zero partials);
      ±BW/4 is **asymmetric** — the +62.5 kHz side never completed a frame
      (8 header errors, the fact-44 partial signature), while the −62.5 kHz
      side sometimes did (4 full + 3 partials) — an AFC pull that only
      works one way. The reliable demod skirt is **±BW/8**, so
      `survey_fine_offsets` steps at `bw/8` (9 points per refined row) and
      the sim's `hearable(demod)` limit is `bw_khz * 125`. The probe's
      first two runs were wasted by an offset bug (kHz×250/8 landed the
      arms at 914/922/891 MHz, then ×1000 again at 938/875/969 MHz) — the
      fixed run is the evidence; 844.375 MHz decoded 6 MT-shaped headers in
      the ×1000 run, which is a *different* air, not this band's.

45. **A mode switch is an `exec` in the same PID, and a signal means "end", not
    "pause"** (2026-12-02, the mechanism behind "start the scan from the GUI").
    `restart::Target` is one enum with two shapes: `Same` (re-exec the same argv —
    the `/slots` restart button) and `Mode{mode, secs, resume}` — which is what
    `POST /api/scan/start` and `rmesh ctl scan-start` park. Both leave through the
    *cooperative* exit the socket `shutdown` already used (`engine::Stop` →
    `flush_state` → `Publisher::finish`, fact 40's ordering), and only then does
    `restart::apply` `exec` — so systemd's `Restart=` never fires, the supervisor
    sees one continuous process, and the `[state]` file the child restores was
    written by the parent. Measured on `backend = "sim"`: `run` → start → `survey
    <file> --seconds 1200 --resume run` in the **same pid**, `mode:"survey"` inside
    ~5 s; a 60 s window closed itself and the relay banner came back; `scan-stop`
    returned to `run` in ~5 s. Three rules that are not obvious from the code:
    - **A signal must not resume.** Fact 41 made SIGTERM the cooperative stop; for
      a *scan* that is a fork in the intent — `docker stop` asks for this process to
      end, so re-execing into the repeater would keep the container alive until
      SIGKILL. `signals::stopped_by_signal()` is consulted before the resume, which
      prints `not resuming 'run'` and exits. A window that closes on its own, or an
      API `stop`, is what resumes relaying.
    - **`--resume` belongs to `survey` alone.** A repeater resuming *from* a
      repeater is a loop with nothing to come back from, so `run --resume` is
      refused at startup instead of being ignored.
    - **The web view lags the switch by a dwell**, because the loop notices the
      parked request at the *top of its next iteration*: `/api/scan` answers the old
      `mode` for up to `rx_timeout_s`. `start` therefore answers `switching: true`
      and the page holds its pending state until `mode` moves away from the mode the
      request was made in — clearing it when `mode` equals the *awaited* mode was the
      first version, and the browser caught it dropping the message one dwell early.

    The other half of the feature is a file write, because `[survey]` is config: the
    route materialises the grid through `config_api::write_toml` (the one write path)
    but **only the keys the request named**, re-reads the file as its own base (the
    `apply` rule — a running config's text is not the operator's file), and refreshes
    the `can_start` flag from the file it just read, since `dispatch`'s `no_survey`
    gate reads what the engine pushed at startup. `same_text` ignores whitespace *and*
    `_`, or `band = [906_000_000, …]` would count as a change every time it is
    rewritten.

46. **A −74 dBm plateau covers 898–926 MHz on this bench, and it is not coming
    in through the antenna** (2026-12-03, `rspike --noise` with the bandwidth
    actually programmed). It is the explanation for the survey rows that read as
    "activity with nothing decoded", and it invalidates a level read as evidence.
    Measured, SF7/BW125, 120–500 samples per point:
    - The level sits at **−74 ± 1 dBm on every frequency from ~898 to ~926 MHz**
      — inside the band and outside it (900 MHz: yes; 928, 930, 932: no; 820, 860,
      880: no, floors −115…−119). A level that does not vary with frequency is not
      an air, and 914.875/915.075 are not special inside that range.
    - **Driving RXEN low makes it dominate, not disappear**: at 912 MHz with the
      FEM RX enable off (antenna off the LNA, §1.3-11) 98/100 samples read −74/−73
      versus 26/100 with it on; 928 MHz is unchanged either way. So the plateau is
      generated at or after the front end — conducted, not radiated.
    - What a **real** air looks like beside it: 906.875 MHz has a −87 dBm floor and
      12 discrete bursts peaking at −20 dBm. The plateau has no such structure.
    - Consequence for `GET /api/scan`: the CAD false-alarm floor is *this*, and it
      is SF-dependent. Measured live on the designated quiet frequency across two
      runs — **SF7/62k 4.3–5.6 %, SF9/125k 17–22 %, SF9/62k 24 %** per visit — and
      every 915 MHz row sat at or below its own floor. `GET /api/scan` now answers
      that per preset (`floor_pct`, `floor_visits`, `above_floor`) from the run's
      **own** baseline rows rather than a quoted constant, because the floor is a
      property of the receiver: another antenna or front end moves it. The page
      badges a row `within noise floor` and says so in the heading when no row
      clears, because "N presets showed something" counted false arms beside
      decodes as one fact.
    - **The verdict is a count, not a rate comparison — and both counts are
      thin** (the live run caught the first version twice). (a) 3 hits in 13
      visits against a 5.6 % floor is a 23 % rate, and comparing 23 % to 5.6 %
      calls that evidence — but 13 visits predict 0.7 arms and cannot tell 0.7
      from 3. (b) The fix's first version then graded a baseline that had not
      false-armed yet: 0 arms in 18 visits is a 0 % floor and a threshold of 0, so
      *one* hit anywhere cleared it. Zero observations bound a rate at ~3/n, not
      at 0 (the rule of three). So the floor enters as its upper bound,
      `(floor_hits + 3) / floor_visits`, and a row clears only when
      `hits > expected + 3√expected` against that; pinned by tests running the
      same hits at 13 and 400 visits, and a zero-arm baseline beside them.
      `above_floor` is `null` (never `false`) when no baseline cycle at that shape
      has completed — unknown is not "no". `floor_pct` still prints a *measured*
      0.0, because that is an observation with a denominator.
    - The **level chip on a survey row is not a frame level**: `last_rssi_dbm` is
      `SurveyListen::rssi_dbm`, one `GetRssiInst` read taken immediately after
      `enter_rx` with **no settle delay**, while `survey_energy_map` deliberately
      waits `SURVEY_SAMPLE_SETTLE_MS` (60 ms) because "the AGC needs a moment to
      stop chasing its own tail" (`probe_noise`'s own comment, and §1.3-8's gain
      boost written on entry). So it reads as the arm's noise floor, not as the
      signal that caused the arm — which is why it is harmless beside a
      `within noise floor` badge and misleading on its own. The frame's own level
      *is* measured (`SurveyListen::frame_rssi`, from `GetPacketStatus`) but only
      reaches the `rx-survey` log line; it is not in `SurveyRow` and no endpoint
      serves it. Wiring it through is a feature, not part of this fact.
    - **A null from this stack is never evidence about non-LoRa air**: `set_gfsk`
      exists in `rustmesh-sx1262` and is called by nothing — every path in the daemon,
      the CLI and the survey arms LoRa only. A wideband hash on the band would be
      invisible to every instrument here except as a level.
    - Instrument fixes that came out of this, each wanted on its own:
      `probe_noise` **never programmed the bandwidth it printed** (`RR_NOISE_BW`
      only changed the thermal-floor caption, so every walk ran at the bring-up
      SF11/250 — fixed, and `RR_NOISE_SF` added); `RR_NOISE_RXEN=0` drives the FEM
      enable low, which is the only way this bench can tell a conducted level from
      a radiated one. With a probe that genuinely arms BW62.5, the reads are
      plausible (20/20 in-RX at four frequencies), so fact 44's open item
      ("every BW62.5 arm answers `0xff`") does **not** extend to the `--noise`
      path; it stays open for `--scan-probe`, which arms differently.
    - What it does *not* explain: the plateau is a level, and CAD needs a chirp.
      The 24–36 % SF9 hit rate is what the plateau costs the detector, but the
      one phy-err seen in 25 minutes of continuous RX across the 914/915 MHz
      points (18 listens; the one at 914.875 SF11/250, `irq=0x0056`, rssi −70) is
      a real LoRa edge — one in 60 s, which fact 10 already warns can be a timeout
      with stray bits glued on. Those 18 listens covered both quoted frequencies
      and the two Meshtastic US centres (914.875, 915.125) at SF5–SF12, BW62–250
      and all three sync words, and decoded **zero** frames; the positive control
      was the MT air at 906.875, which heard **42 frames** in the same session.
      (The MeshCore control at 910.525 heard nothing in its 100 s — fact 21: that
      is the net being quiet, not the receiver being deaf.)

47. **A `WWW-Authenticate` challenge is a second login screen** (2026-12-03, the
    operator's "I get a browser basic auth box and then the page asks after").
    `web::unauthorized` used to answer every `/api/*` refusal with
    `WWW-Authenticate: Basic realm="rustrepeater"`. That is not a hint: a
    `fetch()` that receives it makes the browser open its **own** credentials
    dialog, and this dashboard already ships a sign-in page — so the operator
    entered the password into the browser's box, the page then asked for the same
    password again (its own store held nothing), and the browser's half cached a
    credential the page cannot clear. The fix is to **stop challenging**: the
    daemon still *accepts* Basic a client offers on its own (`curl -u`, a cached
    credential, a script), it just never *demands* it. The schemes are named in
    `x-auth-methods` and in the body's `auth_methods`, both derived from
    `Api::credential_claims()` — the same list `/openapi.json` publishes — so a
    machine client loses nothing it read before. Two tests pin it (a password-only
    listener answers `x-auth-methods: Basic` and no challenge, and a stale
    `Authorization: Bearer …` is refused as a scheme this listener does not hold —
    the second test read `Bearer, Basic` until the bearer token was deleted on
    2026-12-09, which is the same fact one round later).
    The UI half was the other half of the same complaint, and the browser caught
    two bugs the tests could not:
    - **The gate keyed on the wrong fact.** `gateOpen` was "the daemon asks for a
      credential **and** this browser holds none", so a browser that was already
      answering for itself (a cached Basic credential) got a wall anyway. The gate
      is now one fact: **the daemon refused us** (`noteUnauthorized`), with the
      `authenticated: false` exemption kept so a credential-less loopback bench
      still never shows a doorless modal. A fresh visitor to a guarded daemon gets
      a 401 from the first poll and the gate with it — one prompt, later.
    - **A refusal must be attributed to the credential that earned it.** With the
      gate on "refused", a wrong password followed by the right one stayed locked:
      a poll still in flight carried the *old* password and its late 401 reopened
      the gate. `noteUnauthorized(offered)` now ignores a refusal of a credential
      the store no longer holds (`api.ts` passes what it sent). Verified in a real
      browser: gate → wrong password → gate still → right password → unlocked and
      `live` → *Logout* → gate again.
    - **The live stream keyed on `token` alone**, so a daemon guarded only by
      `[web] admin_password_hash` (the token it keyed on does not exist) unlocked the page and left the
      event stream dead — the sidebar sat on `reconnecting` forever. `useEvents`
      now keys seed + handshake on `auth.header()`, the credential actually put on
      the wire. Verified against a password-only daemon: sign in with the password
      alone and the dot goes `live`.
    `auth.dismiss()` ("close the gate while holding nothing") and `AuthApi.kind()`
    are deleted: the first contradicts a refusal-based gate, the second had no
    caller. `auth.forget()` sets the refusal itself, because the next request will
    earn one and the operator just asked to be locked out.


48. **An unplugged adapter is its own error class, and a chain walk does not
    find it** (2026-12-07, the operator's "still showed connected" report —
    the CH341 pulled while the daemon ran). Three things had to be true before
    the run could survive a replug, and the middle one was not obvious:
    - **The transport must classify the loss.** A libusb `NoDevice` is not a
      timeout and not a generic io failure: `rustmesh-ch341` now has
      `Error::Disconnected`, `classify_transfer` maps `NoDevice`/`NotFound` to
      it, and it carries through every layer as `BusError::Disconnected`
      (`rustmesh-sx1262`), preserved by `rustmesh-radio`'s `keep()` (`.context()` keeps
      the cause; the old `anyhow!("{e}")` flattened it into a string and the
      class was gone). `rustmesh-sim` models the same thing: `Medium::pull(node)`
      makes every bus call answer `Disconnected` and `open` refuse (there is
      no device to open), `replug(node)` puts it back — the claim is released
      on pull because the kernel releases the interface on unplug, and a
      generation counter keeps a replaced bus's `Drop` from freeing a claim
      that is not its own.
    - **The scan loop must stop pretending.** The 20 ms GetIRQ poll is the
      loop's heartbeat, and its error arm used to swallow *every* error, so an
      unplugged board made the run spin on a dead chip forever while
      `/api/status` answered a healthy `radio` and the log stopped growing.
      Every radio-touching error arm now runs `check_link` first: the loop
      stops touching the chip, publishes `radio-lost` (event + view), and
      retries `open_radio` every 1 s from the loop's top. A queued relay or a
      broadcast that died mid-flight goes back to its queue/schedule; the
      startup arm is loss-aware too (a replug between `open_radio` and the
      first command is the same loss, and the run must not die over it).
    - **The class must be matched by variant, not by walking the chain.**
      Measured: the error chain has **one** element — the driver's
      `rustmesh_sx1262::Error::Bus(..)` wrapper — because thiserror's
      `#[error(transparent)]` delegates `Display` but registers no `source()`,
      so `is::<BusError>()` is false at the only link that exists. `lost_in`
      therefore matches `BusError::Disconnected`, `Error::Bus(Disconnected)`
      and `rustmesh_ch341::Error::Disconnected` directly. A chain-walk-only matcher
      compiles, looks right, and never fires — the first version of this fact
      was exactly that, and the sim test caught it in one run.

    The published half is `server::RadioLinkView` (`Shared::radio_link`,
    pushed by the loop at each transition, read by `/api/status`, the MQTT
    `status` row, the run card and the dashboard's Runtime-policy table):
    `state` `up`/`lost`, `since_epoch`, `last_error` kept **through** a
    successful reconnect (a board that flapped overnight is still explainable
    in the morning — the `BusView` rule), `reconnect_attempts`, `note`. The
    rule it exists for: a daemon whose adapter was unplugged must not look
    *connected*, and the corollary is that it must not die either — the API,
    views and bus keep answering while the chip waits. Pinned offline by
    `engine::tests::an_unplugged_adapter_is_said_out_loud_and_a_replug_restores_the_run`
    (pull → `lost` published + `radio-lost` logged + run alive; replug → `up`
    + `radio-back` + RX re-armed, `last_error` kept).

49. **A repeater's relay rule must not contain a broadcast test, and our
    trace answer was a second request** (2026-12-09, the operator's
    "traceroutes are still not working … I could see the tr message go out, and
    come back"). Two independent defects, both found by one capture
    (`meshmonitor` 4472551–4472553, 2026-12-09 00:53Z: a trace originated by a
    **rustrepeater deployment** to another node on the same channel). That
    deployment is not this checkout's bench: a container makes its own identities
    in its volume, so its node id and its MeshCore stamp are its own. What the
    capture is: a **reference** for a working trace, because the
    unicast legs in it were relayed by *other* nodes (`route` grew `[dmbs]` →
    `[dmbs, csbot]`) while our node was the trace's **originator** — so it does
    not record our own relay behaviour, and the two defects below were still found
    by reading firmware and a peer's frames, then checking our code against both.
    (The two Meshtastic identities in this tree are `!150d024b`
    (`config/mt-identity.key`, what `bench-hw.toml` signs with) and the sim
    bench's, generated under whatever scratch path that run names.)

    - **`rebroadcast_verdict` required `h.is_broadcast()`.** Firmware's condition
      is `!isToUs(p) && !isFromUs(p)` (`fw:src/mesh/NextHopRouter.cpp:266`) and
      contains **no broadcast test**. A repeater relays a unicast — that is the
      only way a traceroute travels at all, because `TraceRouteModule::launch`
      sends `p->to = node` (`:735`) and `setReplyTo` sends
      `p->to = getFrom(&to)` (`fw:src/mesh/MeshModule.cpp:268`): **both legs are
      unicast.** So this bench silently declined every private message and every
      trace on the net, in both directions, while every gap-27 rewrite in the
      tree stayed perfect and unreachable. The capture settles that a relay does
      forward a unicast: 4472551 and 4472552 share one packet id and `to = 🦊`,
      and `route` grew `[dmbs]` → `[dmbs, csbot]` between them. Fix: drop the
      clause, and add `to == BROADCAST_NO_LORA` (`1`) to the early `Skip`
      (`NextHopRouter.cpp:261-262`) — the one destination the broadcast test had
      been accidentally protecting, which the audit's fine print had called "no
      change needed". The `next_hop` byte is still honoured separately by
      `relay_requested_elsewhere` (`:273`), so we do not flood a frame explicitly
      addressed to another node's last byte. Graded by
      `a_unicast_trace_for_another_node_is_relayed_not_skipped`, **verified to
      fail with `rx=1, aired=0`** when the old clause is restored.
    - **`offer_trace` swapped only the payload**, so the answer kept the
      request's `want_response = true`, its `dest`, `bitfield: 3`, and set no
      `request_id`. `Router::handleReceived` re-derives `want_response` from the
      bitfield (`fw:src/mesh/Router.cpp:1088`), so an answer with that shape *is*
      a new request as far as firmware is concerned: **the node we answered would
      be obliged to answer our answer**, and the exchange has no terminating
      condition. A reply's `Data` is built fresh:
      `allocDataProtobuf` encodes into a zeroed packet from `allocForSending`
      (`fw:src/mesh/ProtobufModule.h:43-55`, `fw:src/mesh/Router.cpp:372-386`)
      and `setReplyTo` then adds only `request_id`. `crypto::data_reply` does
      exactly that, and 🦊's 4472553 is the pinned reference (`request_id:
      4219615896`, `bitfield: 1`, no `want_response`, no `dest`). This also made
      the *relay* direction wrong: `rewrite_trace` chooses `route` vs `route_back`
      on `request_id == 0`, so our answer was being extended as a request.

    The general rule, and the audit-method lesson: **compare the condition set,
    not the code we wrote.** A stricter-than-firmware gate reads as correct in a
    review and only fails on air; silence after a transmit is still not evidence
    (fact 21) — it took a peer's capture, not our counters, to see that `skip`
    was counting traces. The cross-radio bridge deliberately keeps its
    broadcast/flood gate (`engine::ingress_frame`): a unicast is now repeated on
    the radio that heard it and goes no further, because shifting private traffic
    between two of our own radios is a policy the operator has not asked for.
    **Both are witnessed on air now** (2026-12-21, the operator's own traceroute, a
    node never repeating its own — fact 29). The first fix, by the addressing that
    proves it: `rx from=A20A12D0 **to=F67F8F28** id=DFBB80D2 hop=4/7` — a *unicast*
    carrying a traceroute — was queued for relay with its hop decremented and its
    route rewritten (`relay queued slot=meshtastic-1 hop=4->3 … trace route=3->4
    snr=6.00 dB` on fadeface, the same packet at `hop=3->2 … route=4->5` on
    pi-directional). The old `is_broadcast()` gate skipped exactly this frame. The
    second, the reply's shape: a trace addressed to fadeface was answered
    (`trace reply -> 05EF4E9D request_id=09EB77A1`) in the fresh `Data`, with the
    ACK beside it.

50. **Four reliability gaps from `yaymesh-firmware` are ported as opt-in
    behaviour, never as a silent change to this bench's air** (2026-12-11,
    operator ask). Each is off by default or reproduces the old byte at offset
    0, so an existing `bench-hw.toml` runs exactly as it did; every new surface
    is additive.
    - **Wake-slot / idle-probe (`[relay] wake_slot`, `wake_probe_ms` = 1000,
      `wake_timeout_s` = 60, `wake_active_ms` = 200).** A two-slot CAD plan may
      name one slot as the *probed* wake slot: the other stays in continuous RX,
      a CAD hit arms RX, a frame heard on the wake slot extends the active
      cadence, and a quiet `wake_timeout_s` returns to the idle cadence.
      Validation refuses a one-slot plan, a name that resolves to nothing,
      `scan = "dwell"`, zero cadences, a cadence shorter than one probe cycle,
      and any fabric; `wake_slot` absent (the default) is byte-for-byte the old
      plan. The CAD mechanics are the bench's proven ones (fact 35), but the
      cadence/long-preamble/false-alarm close are graded on `rustmesh-sim` only — the
      first `wake_slot` run on the bench is the real test (fact 21).
    - **Adaptive CAD detection peak (`CadAdapt`, gap 2).** False detections
      above 5 % of a 10 s window raise that slot's `detPeak` one step (cap +8);
      six consecutive windows below 1 % lower it (floor 0). The byte programmed
      is `sf + 13 + peak_adj`, so **offset 0 reproduces the pre-adaptive byte
      exactly** and fact 44's measured air results stand. Run-local, never in
      `[state]`; `SlotRow.peak_adj` is `Some(learned)` only for a CAD run and
      `None` for dwell. The raise on real noise stays hardware-graded because
      `rustmesh-sim`'s CAD detects frames and peers, never noise.
    - **False-hit accounting (`cad_false_hits`, `cad_false_pre`, `cad_late`).**
      The scanner's three CAD verdicts are kept apart instead of folded into
      silence: a probe that found nothing, a detection whose probe window
      closed with no header (with `PREAMBLE_DETECTED` counting as `false_pre`),
      and a CAD command that never produced `CAD_DONE` (`late`). A failed
      `GetIRQ` read still ends in `Err` so fact 48's link check rides that arm;
      a late visit is not a probe and joins neither tally. `/api/noise`'s usage
      block carries the three plus `false_pct` with its denominator and caveat;
      `/api/metrics` carries per-minute **sums** (deltas, never gauges), `null`
      when the minute holds no CAD observation; `/metrics` renders the three
      columns beside the Use block. A dwell run answers no CAD fields rather
      than a measured zero.
    - **Relay retries and overhear route learning (`[retry]`, `retry.rs` /
      `overhear.rs` / `rustmesh_meshcore::{links,routes}.rs`).** `mode = "off"` is the
      default; the reference firmware's flood retry family is ported as
      `off | keymind | heard | backbone | auto` (`echo` deliberately refused by
      name), with `count`, `path`, `edge`, `client_min` and `duct`. MeshCore
      overhear stand-ins are opt-in (`overhear = true`), need a MeshCore slot
      and a resolvable path hash, are never longer than the original and never
      route through the silent first hop; a further copy before send cancels
      the stand-in (`late` after send). The retry queue reuses the same
      `TxQueue`/LBT path (`tag` on `TxItem`), so budget and role windows still
      apply. `/api/status` gains `retry_*` and `overhear_*` counters, each
      documented as an **attempt, never a delivery**; the log lines say the
      same. No retry or overhear state is persisted (per-run by design).
    **Graded:** `cargo test --workspace` **874 passed, 0 failed** after the four
    branches were merged, `cargo clippy --workspace --all-targets -D warnings`
    clean. **Deployed 2026-12-11 17:24Z**: built `linux/arm64` on the dev host
    (default buildx + `qemu-aarch64`), loaded on the bench host, retagged
    `rustrepeater:local`, and recreated `rustrepeater-rustrepeater-1`. The live
    `/api/status` now proves the build: `stats.retry_*` / `stats.overhear_*`
    are present (all 0, because `[retry]` is off) and `slots[].peak_adj` reads
    5 on `longfast` / 1 on `meshcore-us` after the first 10 s windows;
    `/api/noise?window_s=120` answers live `cad_false_hits` (73 of 1159 probes
    = 6.3 % on `longfast`; 18 of 1156 = 1.56 % on `meshcore-us`) and the log
    carries the adaptive `cad peak slot …` raises. **The MeshCore relay is
    witnessed on air**, not just queued: at `t=215.877s` the MeshCore slot heard
    a third-party `mc GRP_TXT flood … len=38`, logged `mc fwd GRP_TXT -> slot
    meshcore-us len=39 hops=2 stamp=<its own identity>`, and `t=216.186s` shows the receipt
    `on air slot meshcore-us GRP_TXT len=39 … mode=0x20 irq=0x0001
    f=1502b4024d15e911`. The wire bytes are fact 20/29's shape — path_len `02`,
    path `b4 <our prefix>` — i.e. the heard relay's byte `b4` plus our own
    identity's leading byte appended. (`mc dup … path=35` is another repeater's copy of the
    original, not ours; no `mc tx-witness` came back in this window, so the
    operator-app repeat count is still the peer-side check.) Wake cadence, a
    peer echo stopping a retry, and a MeshCore stand-in accepted by shipped
    firmware remain on-air witnesses we have not made yet (fact 21).

**The meshmonitor view's "different packets" were the MQTT uplink's channel identity,
not a radio relay (2026-12-11, operator report).** Two independent audits of
`references/firmware` against `engine.rs` and `rustmesh-meshtastic` found the relay copy
conformant: same `to`/`from`/`id`; `hop_limit − 1` on the TX copy only; `hop_start`
untouched; `relay_node` = our node number's low byte; `next_hop` 0 on the flood
path; ciphertext byte-for-byte (a traceroute's payload rewritten in place, as
firmware does); and firmware's eligibility set (`!isToUs && !isFromUs`,
`hop_limit > 0`, `id != 0`, `to != 1`, `next_hop == 0 || == us`, plus the
`hop_start == 0` legacy exemption). So a relay can never look like an originator
retransmit (`hop_start == hop_limit`) and dedup stays keyed on `(from, id)` — no
storm shape, no extra air. What *was* different is the **MQTT uplink's channel
identity**: a frame opened by the built-in published key was named with the key
row's `default #1` label, so `channel_level` refused it as a topic level and
published `0x08`, while every stock gateway published the *same hearing* as
`LongFast`. The meshmonitor view (MQTT-ingesting) then held one
`mesh_packet_id` under two channel ids (3148969/3148970 is one pair), which reads
as "rustrepeater repeating differently". `rustmesh_meshtastic::presets::channel_name_for_hash` now resolves a
published key's header hash to firmware's own factory channel name (`0x08 →
LongFast`; no name for the unnamed `0x02`), the scan loop uses it, and a relayed
**broadcast** drops `want_ack` the way `Router.cpp:528-531` does (a unicast keeps
it). Graded by `the_published_default_key_reads_a_channel_we_could_not_predict`
(now `LongFast`), `an_unnamed_default_channel_keeps_the_key_label`,
`a_relayed_broadcast_strips_want_ack_and_keeps_the_hop_shape`, and
`a_named_public_channel_is_the_topic_level`; `cargo test --workspace` 895 green,
clippy `-D warnings` clean. Remaining relay deviations are feature gaps, not
malformed frames: no favorite-router hop preservation, no next-hop re-resolution
for a directed unicast, no `rebroadcast_mode`/favorites/auth gates, and
`id as u8` where firmware maps a `0x00` low byte to `0xFF`. The deferred
implementation list for those is tracked as **G1–G9** in `docs/TODO.md` under
*Relay-policy gaps accepted at the 2026-12-11 meshmonitor audit*.

**The uplink itself was the other half, and packet 4491089 proved both causes at
once (2026-12-12).** The channel-name fix was necessary and not sufficient: meshmonitor
still showed `0x9E` because a hearing this daemon could not open was being put on
the bus as ciphertext under its header hash. Firmware uplinks a heard packet only
on `decodedState == DECODE_SUCCESS` (`Router.cpp:1651`), and `MQTT::onSend` logs
"nothing, pkt not decrypted" and returns for anything else (`MQTT.cpp:800`) —
`encryption` chooses *which variant* of a decoded hearing goes up, not whether an
unreadable broadcast does. (The one exception, an undecryptable PKI DM between two
other nodes, is `perhapsUplinkOpaquePki`, a path this daemon does not answer.) It
also dedups `(from, id)` in `PacketHistory` **before** decode or uplink
(`wasSeenRecently`, `find(sender, id)`), exempting `id == 0`; our publisher walked
every snoop row, so one packet heard five times became five receptions under one
gateway. The operator's link is the proof of both: `/packet/4491089`
(2026-12-12 03:47:55Z, a JRHY broadcast, port 0, 0 payload bytes) lists **5
receptions / 1 gateway (rustrepeater)**, hops 5→6→6→6→7, channel `0x9E`. Fixed by
`Session::envelope_for` returning `not_decrypted` for any `decoded: false` row
under **either** `encryption` setting, `channel_level` no longer falling back to
`0xhh` (a hearing with no truthful name is counted `no_channel_name`, never
published under a hash — a hash identifies a channel, it is not one), and a
bounded `(from, id)` FIFO in `Session` (`UPLINK_DEDUP_CAP` = 8192, `id == 0`
exempt) so one MeshPacket id goes up once per gateway. Pinned by
`a_reheard_meshtastic_packet_is_uplinked_once_per_gateway`,
`a_still_encrypted_broadcast_is_counted_not_published`,
`the_uplink_dedup_key_is_the_firmware_pair_and_exempts_id_zero`, and the reworked
`a_firmware_uplink_names_the_channel_and_refuses_what_it_cannot_carry`;
`cargo test --workspace` 898 green, clippy `-D warnings` clean, and
`docs/mqtt.md` gained *One envelope per MeshPacket id*. The deployed daemon ran
from 03:24:48 with MQTT on until an `exec` at 03:49:57 picked up the file's
`[mqtt] enabled = false`, which is why `/api/status` answered `publishes: 0`
while meshmonitor still held the rows from that 03:46–03:49 window. **Fixed image
(`06793cc8b1be`) redeployed 2026-12-12 04:37Z with `[mqtt] enabled = true`
(the prior deployed image is `rustrepeater:prev`, `2c02e4df94dc`). Verified two
ways in the 04:40–04:44Z window:** meshmonitor's
`GET /api/packets/data?gateway_id=!<the deployment's node id>` returned **15 receptions, all
`channel: "LongFast"`, 15 distinct `mesh_packet_id`s, zero duplicates** (the old
window is still visible as 5–6 repeats per id under `0x9E`/`0xBA`/`0x55` —
historical rows meshmonitor does not rewrite), while an independent broker capture of
`msh/US/NY/2/e/+/!<node-id>` held 12 `ServiceEnvelope`s, **all
`…/2/e/LongFast/!<node-id>`, 12 distinct `(from, id)`, none repeated** — each
matching one of the meshmonitor rows. `/api/status` carried `skipped:
{"not_decrypted": 2}`: the frames it should not upload are counted, not renamed.
`enabled = true` is a UI-writable setting (`MqttPanel`), so an operator who wants
the bus off again can turn it off without a shell.

**A write confirmation is a title, one clause and the paths (2026-12-11, operator
screenshot: the MQTT card's `Written` notice was a tall wall of prose).** Three
causes, three fixes. (1) Every config-write `note` is now **one short clause**
(`restart to start broadcasting` / `stop broadcasting` / `apply what changed`,
`restart to apply`, `the file already said this`), because `restart_required`,
`changed` and `matches_running` are the fields that carry those facts and a note
that restates them has to be read past to reach what is new; the two notes that
pasted `last_error` beside a card that already prints it were deleted, and the
companion-socket notes moved the same way (`queued — the loop sends it between
dwells`). The vocabulary is the card's, not the scheduler's — a second operator
report the same day (`Written [nodeinfo]` / `restart to stop the schedule — next
frame due in 641 s` / `broadcasts no nodeinfo` = "confusing, what does this even
mean") killed the table-name title and the `due in N s` clause that read as a
contradiction: the identity and position boxes now title with **what the operator
touched and the state it is in** (`Meshtastic nodeinfo off`, `MeshCore adverts
on`, `Position updated`), the planned-table bullet only appears on a write that
arms something (`after restart: nodeinfo every 12 h as "…"`), and a disable's
countdown is phrased as a consequence of not restarting yet (`restart to stop
broadcasting — until then, the next frame goes out in 641 s`). The same day the
operator came back twice more — *"Can't we just say Config updated, and a restart
button next to it to restart the daemon?"* and *"'restart to start the schedule;
nothing is scheduled in this run' does not help the user, please remove that"* —
and the box became two things: **`Config updated` / `Config unchanged` plus a
`Restart daemon` button** (`ui/src/components/RestartButton.tsx`: `POST
/api/restart`, then poll `/api/status` until the daemon answers again, because
the reply and the exit race). The per-table state sentence, the `after restart:
…` bullet and the note line all left the box — the card above it carries the
state — and the unarmed `; nothing is scheduled in this run` clause left the
daemon's note entirely (an unarmed run now gets the same one clause as an armed
one; the countdown stays, gated on `armed`). The /slots box keeps its own richer
phase UI (title `Restarted`, sticky-bar text); this is the same contract in the
smaller shape. (2)
`ui/src/components/WriteOutcome.tsx` is the one box every page uses —
a short past-tense title, one line, ≤2 details, `warnings` verbatim, `wrote` and
`backup` as chips, and the Restart button as its **child** — because `.notice` is
`display: flex`, so every direct `<p>`/`<ul>` child was a narrow flex column, and a
page-level `display: block` cannot fix that: `main.tsx` imports the component sheets
before `./styles.css`, so a single-class override loses the cascade. **One body
element is the rule**, so a page cannot reproduce the shape, and `.wo-body` needs
`flex: 1 1 auto` — without it the body sizes to its content and a short confirmation
draws 188 px of text inside a 470 px tinted card (measured). (3) A page may not
restate the daemon: the identity card dropped *"a restart was already pending"*
beside a line that said `restart to …`; that detail is a second fact only on a no-op
write, where an earlier write is what is still pending. Graded over CDP on a
`backend = "sim"` run: full-width body columns on `/config` `/slots` `/` (the MQTT
panel, the plan write, the advert picker), `scrollWidth == clientWidth` at 360 px on
`/channels` and `/slots`, the slots box 470×187 with its 158×44 Restart action, the
no-op box 470×70. **Screenshot rule learned:** a `Page.captureScreenshot` clip
outside the viewport photographs blank — `scrollIntoView` first (the first pass's
676-byte PNG was that, not a broken card). Long form: *Write confirmations* in
`docs/TODO.md`; `docs/web-api.md` quotes the new strings.

**The protocol filter, one word for the protocol, a run control that says what it does,
and the broker password as a field (2026-12-11, operator round of five UI asks).**
(1) **`GET /api/nodes`' `relays[]` ignored `?protocol=` while `nodes[]`, `/api/snoop` and
the snoop stream honoured it**, so a dashboard narrowed to MeshCore still printed every
Meshtastic relay byte under one MeshCore node — the operator's "I select MeshCore and I
see Meshtastic", and it was a server bug, not a filter that failed to apply. A relay row
carries its protocol as a **string**, not as a node, so `Airframe::matches_protocol` is
its own predicate and the same walk narrows both tables; `relays_note` names the protocol
it counted, and `by_airframe` stays the **whole-table split on purpose** — it answers "how
is this table divided", not "how is my filter doing" — with the All arm's word now
`both protocols`. (2) **The rename is copy, not vocabulary**: a page prints *Mesh protocol*
(a field label), *Protocol* (a table header or compact fact key) and *protocol* in prose,
while `AirframeRule`, the `airframe` JSON fields and props, the CSS classes and
`rustrepeater.nodes.airframe` stay, because renaming a `localStorage` key silently resets
every browser's saved view. Daemon strings a page prints **verbatim** are in scope and
moved with it — `Config::validate`'s sync-word refusal ("cannot receive its own
protocol's frames"), `mqtt::start`'s no-slot note, the channels route's refusal — and
`slots_api/tests.rs` asserts two of them, so those assertions moved too. (3) **A run
control that disappears is not an answer**: during a survey the sidebar's button is
**Stop scan now** (`POST /api/scan/stop`) and the mode switch spells itself out (**Switch
to monitor mode** / **Switch to relay mode**), because the two mode words alone read as a
label of the state the reader was already in. (4) `/config` is four open sections —
**Effective plan** (which keeps the MeshCore relay toggle and the `Broadcasts` pointer),
**Slots**, **Message bus**, **Admin credential** — and one closed **Advanced — editor,
plan detail, sockets** for the paste-a-candidate box, the model readouts and the paths;
the page's `Section` returns `null` when closed rather than hiding children, so a closed
section cannot paint the way a `<details>` does (graded by a DOM hit-test).
(5) **`[mqtt] password` is writable from the config screen**: `POST /api/config/mqtt`
takes `password` (an empty string **removes** the stored one; there is no
 `clear_password` field, and a page that invented one would be refused by
 `deny_unknown_fields`) and `password_env`, is peer-gated by `[web] key_edits`
**only when the body carries a secret** (a topic root and a variable *name* carry none),
never serves the value back (`new_toml` and `diff` answer `password = "[redacted]"`), and
a write that stores a password **removes a `password_env` line naming a variable absent
from this daemon's environment**, silently, because a dead name would outrank the
password just typed. That is half of a precedence footgun; the other half is
`Mqtt::resolve_password()`, which now **falls back to the file's `password` when the named
variable is unset** (the variable still wins while set, and a variable set to the *empty
string* stays a hard refusal rather than buying a fallback). So fact 42's "a `password_env`
naming an unset variable disables the publisher" is amended: it disables it only when there
is no stored password either, which is what `bus_view_off` and `docs/web-api.md` now say,
and `mqtt::start` prints which credential the run actually carries, once. The operator's
own failure was the seed's `password_env = "RR_MQTT_PASSWORD"` line — compose passes a bare
name, the host exported nothing, so both sessions answered `configured: true, connected:
false` — and the radio seed **keeps** that line as the interlock that stops an
un-configured run dialing the broker anonymously, while the sim seed ships
`[mqtt] enabled = false`. **Graded:** `cargo test --workspace` **885 green** (625 in
`rr-daemon`, one new: `nodes_filters_by_airframe_and_breaks_the_table_down`), clippy
`-D warnings` clean, `tsc`/`check:tokens`/copy-lint at baseline (footers 0, long 13), and
CDP-graded on a `backend = "sim"` run: the run card's wording in all three modes with
**Stop scan now** in a real scan start/stop, `/nodes` requests carrying `protocol=` with
the relay card retitling per protocol (3 relay rows → 1 MeshCore with its candidate → 2
Meshtastic → 3), the closed Advanced section painting nothing, and the bus panel writing a
password that no response ever returned.

**The same ask came back the next day — "I asked to build something so user can set the
mqtt password from UI, just as we can change the password today for the UI" — and the
answer was that the route existed and the *control* did not** (2026-12-11). The password
was one `type="password"` input inside `MqttPanel`, and that panel's **Save button only
became live once some other field had moved**: a form the operator had not touched had
nothing to save, so a filled-in password sat beside a dead button and read as "no such
feature". `ui/src/components/MqttPasswordCard.tsx` is now the secret's own surface, on the
same terms as `PasswordCard` for the admin credential — a closed `details.pw` whose summary
names the state (`Set the broker password` / `Change the broker password`, badge `no
password` / `env var` / `env + file` / `password set`), two masked fields with a Show
toggle and a mismatch guard, **one write, one key** (`{"password": …}`, `{"password": ""}`
to remove, nothing else in the body), the daemon's `warnings` verbatim, `Config updated` /
`Config unchanged` and a `Restart daemon` child (the bus reads the credential at startup,
so unlike the admin password this one cannot be hot-swapped), and the removal behind a
two-step `Remove the stored password` → `Remove it` / `Keep it`. `MqttPanel` holds **no
password field** any more — only the credential *state* line (file / variable / neither),
which is not a secret and is what tells an operator whether the bus can dial at all — and
its `not_loopback` branch went with it, because a body with no secret is never gated. Two
rules worth keeping: a **secret needs its own button**, not a row in a grid whose Save
belongs to other fields; and the **restart is the write's second half** here, so the card
ends in the button rather than a sentence about restarting. Graded over CDP on a
`backend = "sim"` run against a mosquitto that refuses anonymous connects: the card's
summary and badge, a password-only change with an enabled `Save broker password` (the
bug), `Config updated` + wrote/backup chips, `Confirm`-free one-click restart, the file
gaining `password` and **losing a `password_env` naming a variable this host never
exported**, both sessions `publishing` afterwards with no value in any response or in the
DOM; then the reverse — mismatch disables Save (`The two do not match yet.`), re-typing the
same value answers `Config unchanged` with no restart offered, `Keep it` writes nothing,
and removing the password leaves the bus honestly saying `broker refused the connection:
credentials are valid but not allowed to connect` until it is typed back. No horizontal
overflow at 360 px.

**The live bench then showed the card lying about the operator's own file**, which was a
copy bug, not a missing control: the title was keyed on `pwStated || pwEnv`, so the
deployed config — `password_env = "RR_MQTT_PASSWORD"`, no `password`, and that variable
never exported into the container — read **"Change the broker password"** over a file that
holds no password, and the field's placeholder promised `type to replace` what there is
nothing to replace. The verb now follows the file's **own `password` line** (`pwStated`) and
the badge carries the other half — where a credential would come from — because the card
cannot know whether a named variable is set; the note under the summary already said *names
`RR_MQTT_PASSWORD` and holds no password*, so the title and the placeholder now agree with
it (`store one here` when nothing is stored). Two grading traps from the same pass: the
card's `Restart daemon` child exists **only after a write** (by design — it is that write's
second half), so a browser grader that wants to restart must write first, and it must
scope the query to the card, because a page-wide `/Restart/` match lands on the sidebar's
`Restart daemon…`, which is a two-step arm and does nothing on one click.

**Each protocol can now dial its own MQTT broker (2026-12-11, operator ask: "separate
mqtt broker for meshtastic vs meshcore").** The bus was already per airframe at the *topic*
level (one `[mqtt]` table, two sessions, two trees); what was shared was the *connection*.
Now `[mqtt.meshtastic] url` and `[mqtt.meshcore] url` (with their own `username`,
`password`, `password_env`) override `[mqtt]`'s for that protocol's session alone — one
protocol can publish to a LAN gateway while the other publishes elsewhere. The precedence
rule is **shadowing, per chain**, and it exists so "which broker does MeshCore dial" has
one answer per key: `url` and `username` fall back to the table's field by field, but a
slice holding a `password` or a `password_env` resolves **its own chain alone** — the
table's pair never leaks into a session the operator gave its own credential.
`enabled = true` needs a broker *somewhere*, not everywhere: a slice-only-url file is
valid, the other airframe answers a bus row saying it has no url, and a slice url is held
to the table's parser and refusals with the refusal naming the key it read
(`[mqtt.meshcore] url …`). `mqtt::start` resolves broker and password **per airframe**, so
one protocol's unreachable broker is that protocol's `last_error` row and stderr line —
the other session still starts; the startup banner prints each session's own address, and
the `password_env` fallback notice names the chain that was resolved (`credential_label`).
`connect()` dials `username_for(air)`, not the table's — a slice user would otherwise have
been silently ignored. The route (`POST /api/config/mqtt`) takes the four keys inside the
slice objects, gates a slice `password` by `[web] key_edits` exactly like the table's,
removes a dead slice `password_env` in the same write as the password that outranks it
(silently, as the table's does), refuses a slice `password_env` naming an unset variable
with no slice password stored, and answers `mqtt_file.<air>.url` parsed (or
`unparseable: true`) with `password` as `{set, len}` — a hand-written slice `password` was
the one place the old slice loop would have served raw, and it is skipped like the table's.
`bus_effective` answers each airframe's `broker` through `broker_for(air)`, and the write
note names per-airframe brokers when they differ (`… publishes meshtastic to A + meshcore
to B`). The dashboard's Message-bus panel carries a Broker URL field per airframe (blank =
the shared broker; blanking a slice url is a real edit — it sends `""` and the airframe
inherits, unlike the top-level field which cannot be cleared from the UI), and
`MqttPasswordCard` grew a Default/Meshtastic/MeshCore target picker so a secret still gets
its own card, its own button and its own write — switching target clears the typed fields,
because a password typed for one broker must never be submittable to another. (That
picker was replaced by one card per protocol on 2026-12-12; see the next paragraph.)
`examples/config.mqtt-split.toml` is the two-broker template; `docs/mqtt.md` gained the
*Two brokers* section. Graded offline: `config::tests::an_airframe_can_name_its_own_broker`
(resolution, shadowing, slice-only `enabled`, the TLS refusal naming the slice's key),
`mqtt::tests::each_airframe_dials_the_broker_its_own_slice_names` (two stub brokers,
`start`, both rows `connected` through their own CONNACK, both goodbyes landed, each stub
ended on its own DISCONNECT), the slice-only bus-view row test, and three route tests
(slice url write/view/removal, slice password gated + write-only + dead-env removal, slice
env refusal) — `cargo test --workspace` green.

**A protocol's broker, a protocol's tunables, and a cadence menu that is not a
validation rule (2026-12-12, operator round: "separate mqtt broker … url, advanced
settings, password … one field for each protocol, not three" and "I don't see a way to
set the broadcast name … no need for less than 3 hours").** Four things moved on top of
the per-airframe broker above, each one a lesson this file already carried in another
form. **(1) The tunables travel with the protocol they tune.** `[mqtt.<air>]` now
carries `qos`, `keepalive_s`, `status_interval_s` and `metrics_interval_s` beside
`url`/`username`/`password`, and `Mqtt::*_for(air)` are the **only** resolvers —
`Session::new`, the startup banner, `bus_view_off` and `bus_effective` all go through
them, so a form field and the socket that gets dialed cannot disagree. The top-level
`[mqtt]` keys stay honoured as **defaults both sessions inherit**, because the deployed
files say `qos = 1` at the table level and refusing that stops a working daemon at
startup; the route refuses the eight moved keys **by name** and names the object that
takes them, which reaches an operator who hand-edits far better than a warning in a log
nobody reads. Password **shadowing stays per chain**: a slice with a credential resolves
its own chain alone, because a password typed for broker A must never be offered to B.
The dashboard is two `.mqtt-air` cards — each with its own URL, credential card, tree,
live strip and a collapsed **Advanced** — plus one `Defaults both inherit` disclosure:
**exactly two URL inputs on the page, no third shared one**, and `MqttPasswordCard`
lost its target picker because a secret that needs its own button also needs its own
protocol. **(2) A picker's minimum is not the route's floor, and both are now served.**
`interval_min_s` is `config::BROADCAST_MIN_PICKER_S` (3 h) for all three broadcast
tables — the operator's ask — while each route still accepts from its own validation
floor, now served as **`interval_route_min_s`** (60 s / 3600 s / 1 s) so the picker's
typed field validates against *that*. Neither number may replace the other: the bench
advertises every 900 s, so a picker rule promoted to a validation rule would refuse a
working file at startup, and a typed field keyed to 3 h would grey out Write over the
daemon's own working number — the dead-button failure the operator has now reported
twice. A file faster than the menu is not an error to fix, so the note says
`File says 15 m — faster than this picker.` and no preset lights. **(3) The name is
editable where the schedule is.** `nodeinfo names` and `advert name` are closed
disclosures beside the interval pickers, seeded from the file when they open, posting
`{long_name, short_name}` and `{name}` to the routes that already existed — the feature
was there and the control was not, exactly the `MqttPasswordCard` story one round
earlier. MeshCore's Curve25519 `public_key` is served on both identity halves and prints
beside the node id like Meshtastic's; no key, no row. **(4) The copy sweep's one
non-UI string:** the RX-only sentence the operator asked to shorten lives in
`config_api::default_channel_view`, and its two notes are asserted **together** because
their difference is the fact (Meshtastic's published PSK is tried on *any* unclaimed
hash, MeshCore's answers *one*), so shortening them keeps that contrast. Copy-lint is at
**footers 0, long strings 10** (from 37 at the audit's start); remaining hits are regex
false positives on `=== "meshtastic"` expressions. Graded on a `backend = "sim"` run
over CDP: both Advanced sections, `keepalive_s` written into one protocol's slice, a
broker password absent from every response and the DOM, both name writes verified in the
file, a preset click writing 21600, a typed 3600 under the menu accepted,
`closedDetailsPainting: []`, no overflow at 360 px, and the shipped bundle carrying the
new strings and none of the deleted ones. `cargo test --workspace` **901 green**, clippy
`-D warnings` clean. Long form: *Two brokers, and a copy sweep* in `docs/TODO.md`.

**"Everything should be just words, or max two/three words" — the same day, one round
later (operator: "audit the entire UI and the copy the daemon serves … everything
including notes").** Two halves, and the second was the real work: a dashboard that
prints a daemon sentence **verbatim** (a refusal, a `note`, a `caveat`, a preset note)
cannot shorten it locally, so the sweep went into the Rust. (1) **A label names what the
write does, per protocol**: `Save Meshtastic broker info`, `Set the MeshCore broker
password`, `Save Meshtastic broker password` — bare `Save Meshtastic` was the objection,
and the verb still follows the file's own `password` line, not the existence of some
other credential. (2) **Only strings that can reach a browser were trimmed**, and that
line is now what the lint measures: `tools/ui-copy-lint.mjs` counts the daemon side in
two buckets — **served** (`crates/rr-daemon/src/web/*`, `server.rs`, `viewer.rs`, the two
`presets.rs`) and **log** (everything else) — because a startup `WARN:` about a config key
is read once in a terminal and is worth its words, while a caveat on a phone is not. The
ratchet is **footers 0 · UI strings over 25w 9 · served literals over 30w 4 · log
literals 33**, from 15 UI / ~83 daemon before the sweep, and `UI_LINT_DETAIL=1` prints
every one. The served four are the TLS refusal, the survey join rule and the two
preset-table caveats; the remaining mass is `config.rs`'s 21 startup
warnings, named as backlog and deliberately not touched. (3) **Shortening may not lose a
fact**: silence is never evidence an air is quiet (both preset caveats, the survey note),
`floor_pct` is this run's own CAD false-arm rate, `verified: false` already says *this
bench never received it* — which is why the 16 MeshCore preset notes lost that sentence —
`MeshCore's SF/BW/CR are owner settings`, and a wrong frequency, bandwidth or sync word
reads as **silence, not an error**, which is why the sentence stays in both caveats.
Tests moved with the strings they assert (`a_62_khz_entry_says_62_5_in_its_note` is
satisfied by `presets()` appending the bandwidth, so a note must not repeat it; the scan
note now says what counts as evidence instead of naming `floor_pct`, because the `/scan`
badge titles carry the floor rule), and `docs/web-api.md`'s verbatim quotes moved with
them. Graded on a `backend = "sim"` run: every read endpoint walked for prose and
re-read, ten refusals and six confirmations exercised, and all eleven routes rendered at
1440 and 360 px — `scrollWidth == clientWidth` everywhere, nothing painted inside a
closed `<details>` (a `getBoundingClientRect().height` test is **wrong** on modern Chrome,
which hides closed-details content with `content-visibility` and leaves the box sized:
ask `innerText` and a hit-test instead), and only two rendered strings over 25 words,
both daemon-served notes. **901 tests green**, clippy `-D warnings`, `tsc` and
`check:tokens` clean. One shortening also **corrected a claim**: the all-reads-rejected
noise note used to say the rejections "point at the clone not implementing opcode 0x15",
but fact 43 proved that opcode live on this chip (30/30 plausible `rspike --noise`
reads) and fact 44's open item says it is the 62.5 kHz arms that answer `0xff` — so the
note now says *the read failed, not the air*, which is what the evidence supports. A
sweep that only counts words would have kept that sentence and its wrong diagnosis.
Long form: *"Everything should be just words"* in `docs/TODO.md`.

**A config write applies itself, and the pending restart is a control rather than
an instruction (2026-12-13, operator ask: "this whole asking user to restart think
is awkward … or even better if apply button can just change it to begin with").**
Both halves landed, and the mechanism is the one this file already trusts rather
than a new one: every config route (`apply`, `/slots`, `/channels`, `/mc_relay`,
`/mqtt`, `/adverts`, `/nodeinfo`, `/position`, `/identities`) writes the file
**and** parks `restart::Target::Same` through `config_api::park_reload` — the
identical request `POST /api/restart` parks — so the scan loop leaves at the top
of its next iteration by the cooperative exit fact 40/41 already graded (`[state]`
flush, then the MQTT good-bye before DISCONNECT) and `execvp`s its own argv.
**Same PID, same ports, same supervisor**, and the `[state]` the child restores is
the one the parent just wrote, so a reload cannot re-advertise on a stale
`last_ts` or re-send a position packet id peers dedup on (fact 23's rule, one
round later). **The exec keeps PID 1**, which is the deployment that matters:
the deployed bench is a container, so the child is PID 1 and must still answer
`docker stop`. Measured by running the daemon as the init pid of a fresh pid
namespace (`unshare -r -p -f --mount-proc`), writing through `/api/config/slots`
to make it exec, then signalling it: `signal 15 — stopping cooperatively…` →
`stopping on request`, gone in **102 ms**, and `/proc/<pid>/status` shows SIGTERM
in `SigCgt` afterwards (`signals::install` is in the one `main.rs` arm every mode
runs, so the child reinstalls what its own exec reset). The residual window is
between `execvp` and that `install` call, where the disposition is back to
default — for a namespace init that is the case a container treats as ignored, so
such a stop would fall through to docker's 10 s SIGKILL rather than being lost
forever. Not measured; it is microseconds wide. A `survey` run reloads between
grid steps, and — the half fact 45 already established — **a signal never
resumes**: `docker stop` asks this process to end. An in-process hot reload was considered and refused: mode,
`[radio] backend`, `[[radios]]`, `[server] port` and `[web] listen` are not
movable by a running process, so an in-process path would be a partial mechanism,
and fact 30 is the standing evidence that a partially-applied radio config reads
as **silence, not an error**.

Three fields, none a substitute for another, because a page needs to say one
thing: **`changed`** (did the file move — `false` means no byte, no `.bak`, no
reload), **`restarting`** (did *this* write park the reload), and
**`restart_required`** (is the run still armed from other bytes — `true` even in
the answer that started the reload, because the answer is written before the loop
leaves). `restarting: false` is three facts told apart by `changed`: nothing
moved, the caller staged it (`"restart": false`, and `?restart=false` for `apply`,
whose body is raw TOML and so carries no JSON field), or the run refused — the
refusal being a `[[radios]]` fabric, where one process owns every board and
re-execing it on one member's write would drop the other radios' scan state.
`POST /api/config/password` takes neither field and never answers `restarting`:
the credential belongs to the listener, so it swaps the live `Verifier` (fact: the
one write that was already self-applying). `restart` defaults **true** because a
write is the operator asking the *run* to change, not only the file; the flag
exists so a script staging five writes pays one radio gap rather than five.
`restart_note` collapses a restarting write's note to the word `restarting` — a
box that says the run is reloading and then promises `restart to apply what
changed` is the daemon contradicting its own spinner — and every `restart to …`
clause survives as what a **staged** write answers. The identities `remove` note
is the deliberate exception: it states what a removed identity *is* (its carrier
is dormant, not invalid), so it keeps its sentence mid-reload.

`GET /api/status` (and so `rmesh ctl status`, one `dispatch` for both) grew
`config: {path, pending}` from `Shared::config_pending()` — a **text** compare of
the file against the bytes this process armed from, which is also the only way to
notice a change `rmesh`, another tab or a hand edit made. `pending: null` is
*unknown* (a run with no file), never *up to date*, and the UI lights its control
only on `=== true`. The dashboard's half is `ui/src/hooks/useDaemonRestart.ts`,
the one poller with two entry points: `waitForDaemon` **waits only** and
`useDaemonRestart` **posts then waits** — a write confirmation must never POST
`/api/restart`, because the write already parked one and a second request is a
second radio gap (the reply and the exit also race, so a refused request counts as
a connection attempt). `WriteOutcome.tsx` owns the words: `writeTitle` is
**`Config updated` / `No changes`** for all nine routes, replacing `Written`,
`Already saved`, `Already set` and a per-card sentence — the operator's "if the
write changed nothing, say *No Changes*" — and a reloading write adds one live
line, `Applying…` → `Live`. `restartLine()` is deleted: `restarting` replaced the
guess it was making. `RunControls` carries the other half of the ask — when
`config.pending` is true the sidebar's second control is **Restart to apply**,
labelled for what it does, on any page and whoever made the change. All eight
write surfaces converted (`/config` apply + mc_relay + bus panel + both broker
password cards, `/slots`, `/channels`, `/identities`), each refetching on the
proof so a "file vs armed" badge cannot keep describing the process that is gone;
`PasswordCard` waits for nothing.

Graded: `cargo test -p rr-daemon` **667** and `--workspace` green, clippy
`-D warnings` clean, `tsc`/`check:tokens`/`vite build` clean, copy-lint at its
baseline; new tests cover the router-driven `apply` (default reload, staged, no-op
keeps no `.bak`), a new `web::identities_api::tests` module, and `restarting`
assertions across the mqtt/slots/channels/mc_relay/advert suites, with refusals
pinned to park nothing and the fabric pinned to stage. **Live, on a
`backend = "sim"` run**: a `/slots` write moving `sf` answered `restarting: true`
with the note `restarting`, and the plan the run is *armed with* read `sf: 10`
(derived dwell 1324 ms, was 2250) with the **PID unchanged** and
`config.pending` back to `false`. `tools/mqtt-smoke/run.sh` now has a phase for
it — six checks including two startup banners in one log (`dwells=['2250',
'1324']`). Two stale checks there were reworded because they had been failing at
HEAD (they asserted the advert note said `this run` / `until restart`, wording the
2026-12-11 copy sweep replaced), and that script also carried a broker bug that
was invisible until a run with no pre-existing broker: its generated
`mosquitto.conf` said `listener 127.0.0.1 1883`, while mosquitto's order is
`listener <port> [<host>]`, so it opened "port 127." and died with
`EADDRNOTAVAIL` — that harness has therefore only ever been able to run against a
broker someone else started. What the reload costs is said rather than hidden: the
dwell in progress is not interrupted (the gap is the rest of that dwell plus
bring-up), **the in-memory TX queue does not survive** — which is exactly why a
write is parked and not performed mid-frame — and `/api/metrics`, the snoop ring
and `events_this_run` start over because they are per-process by contract. Long
form: *Write, and it applies itself* in `docs/TODO.md`.

**The spidev backend's first field bring-up, `en_pins`, and the seed/device
corrections that came with it (2026-12-20, operator tested on a RAK6421 +
RAK13302, feedback via hermes).** The **RAK13302 is an SX1262 behind a SKY66122
front end whose enable pins (GPIO 12/13, slot 1) must be HIGH before bring-up**
— meshtasticd's `Enable_Pins [12, 13]` and openhop's `en_pins` ("go high on
init" + 100 ms settle) both do this. Without them the chip answers SPI fine but
the FEM is unconfigured: it starts up clean, hears almost nothing, and TX never
reaches the antenna. The operator's stopgap was a host-side pin-holder service
(`rr-enpins.service`); that is now a feature, and the service must be stopped:
`[radio.spi] en_pins = [12, 13]`, driven high and **held** by `SpiBus::open`
(the gpio-cdev handles live in the bus for the run's lifetime — releasing a
line lets the kernel float the enable), `EN_SETTLE_MS` = 100 before
`open_radio`'s reset. A line another consumer holds is an error naming that
remedy (EBUSY). **Not** `rxen`: that is the MeshToad's dynamic FEM RX-enable
(low during TX bursts) — different semantics, different pins; the two were
confused because `[radio.spi]` had no enable key at all.

The field report itself: RAK6421 (HAT+ with EEPROM overlay) + RAK13302 slot 1
(`/dev/spidev0.0`, reset 16, busy 24, irq 22, en 12,13) — SPI and bring-up
worked, a monitor run heard frames, **RX verified; TX uncalibrated**
(`open_radio` caps at 22 dBm with `set_pa_hp22` + fixed TX params, there is no
per-board PA gain table, meshtasticd ran the module at TxPower 30 with a
per-SF `TX_GAIN_LORA`, and the RAK13302's FCC grant is ~290 mW peak — so
conducted power through the SKY66122 is unmeasured; monitor first, and check
conducted power before relaying). Slot 2 is as-reported and unverified
(`/dev/spidev0.1`, reset 24, busy 19, irq 18, en 26,23) — and as reported line
24 lands in **both** slots, so `gpioinfo` is the authority before trusting it.
HAT+ boards show the spidev nodes with no `dtoverlay=dspi0` /
`dtparam=spi=on`; the old "hunt for dspi0" advice (it lived in the example's
comment) is corrected. Consequences landed:
`config.spidev.toml` now ships the RAK6421+RAK13302 wiring (it carried RAK2287
numbers — `SpiConfig::rak_hat()` is still RAK2287 and says so); `rmesh --pins`
grew `en=12;13` (semicolons, because commas separate the k=v pairs);
`hardware.md` carries the pin table, the `en_pins` rule and the TX-power
caveat.

The seed's two `enabled = true` defaults were the other half of the report:
**`[mc_advertise]` mints its key on the first armed run and the key IS the
node**, which is hostile to the `/identities` wizard flow, and **`[mqtt]`
pointed at a placeholder broker with topic roots and client ids every
deployment shares** (MQTT-3.1.4-2 disconnect loop on a shared broker). Both are
`false` in `container/config.example.toml` now, each with the rationale and the
path to enable it in its comment block; `containerization.md` §3 says the same.

`rustrepeater devices my.toml` **no longer probes**: it parses, validates and
prints what the file selects (`selection_line` in `main.rs`), and `--probe`
gates the reset-and-read like the USB listing's probe always did — the README
claimed "without touching the radio" while the code probed unconditionally
(EBUSY against a running daemon was the symptom). And `docker-compose.spi.yml`
is the in-repo SPI grant: an override appending `RR_SPI_DEVICE`/`RR_SPI_CHIP`
(defaults: slot 1's two nodes) to the radio service's `devices:` — compose
**appends** sequences, so the inert `${RR_RADIO_NODE:-/dev/null}` default shows
in `config` beside them and costs nothing (verified with
`docker compose -f … -f docker-compose.spi.yml config`). The container path is
rendered but not run against an SPI radio here — the field bring-up was bare
metal — and the ghcr multi-arch image is now the **recommended SBC path**
(README + the containerization SBC section): native builds on a 2 GB-class Pi
are painful, and CI publishes within minutes of a `main` push. Graded:
`cargo fmt` + `clippy --all-targets -D warnings` clean; `rr-daemon` 737 tests,
`rustmesh-spidev` 8, `rustmesh-cli` 8 green.

**The repeater now answers MeshCore unicast requests (2026-12-20, operator
ask: behave like a stock MeshCore repeater for the non-admin request family;
"no admin for now").** A client that knows our key can ping us, and the daemon
answers: **ANON_REQ 0x03** clock+status (direct-routed only — firmware gates
all three data sub-types on `isRouteDirect`; reply = the sender's stamp echoed
+ our clock + one features byte, under firmware's `anon_limiter(4, 180)`; a
supplied reply path in the body sends the answer **direct** along it, `0xFF`
floods), **REQ 0x01** status (the 56-byte `RepeaterStats` at firmware's
offsets — real values for queue/heard/sent/airtime/uptime/flood-sends/recv
errors/last RSSI+SNR, documented zeros for battery/noise-floor/dup counters,
`n_sent_flood := stats.mc_fwd` as a named approximation), **REQ 0x03**
telemetry (stamp + an **empty** LPP buffer — no sensors here, and an unsourced
entry is no entry), **REQ 0x06** neighbours v0 (rows heard **directly** at
least once, `order_by`/`count`/`offset` honoured, firmware's 130-byte results
cap; the deviation from firmware's repeater-only neighbour list is written
down). The admin family — login, ACL 0x05, owner 0x07, regions, CLI commands —
is deliberately unanswered. Three layers, each cited to `mc:src/Mesh.cpp` /
`simple_repeater/MyMesh.cpp` in its module header: `rustmesh_meshcore::unicast`
(the `encryptThenMAC`/`MACThenDecrypt` envelope — the group channel's primitives
widened to a 32-byte secret — plus the request/reply codecs and the frame
builders), `Keys::shared_secret` (the ECDH: scalar `clamp(SHA-512(seed)[..32])`,
peer Edwards→Montgomery with bit 255 masked — **graded against firmware's own C
by `tools/mc-ecdh-oracle`**: four pinned vectors incl. a sign-bit peer and
firmware's test-client key, plus the symmetry firmware's `validatePrivateKey`
test requires), and `rr-daemon::mc_requests` (the orchestration: `ReplayGuard`
— firmware's `timestamp > last_timestamp` per sender, capped, **run-local**,
the benign direction of forgetting documented; `Priority::Direct` queue at
`SERVER_RESPONSE_DELAY` 300 ms through the duty budget; replies marked seen at
push, the way `sendFlood` does "in case it is rebroadcast back to us"). The
rules that make it safe are the module header's five, and the load-bearing one
is: **the MAC is the authentication** — a REQ's 1-byte `src_hash` resolves
through `NodeExtra::mc_pubkey` (new; set from every advert, replayed ones
included, since the key is a fact about the sender) to up to four candidate
keys (firmware's "max 4 matches supported ATM"), each one's ECDH secret tried
until the truncated HMAC verifies; no candidate means no answer *and no
suppression* (the frame still takes the relay path, firmware's `found` shape),
while an **opened** request is never reforwarded (`markDoNotRetransmit`). One
hook in `handle_mc`, after the `monitor || !cfg.mc_relay.enabled` gate, covers
both routes; `run.mc_keys` is the primary advertiser's private key, set beside
`adv_pubkey` so the two can never disagree about which identity answers.
Graded: `cargo test --workspace` green incl. four new sim tests (anon
direct+flood+rate-limit, flood status → PATH return + replay refused +
neighbours listing, stranger → silence, `[mc_relay]` off → silence), clippy/doc
clean, oracle green. **The on-air witness needs the operator's app to originate
a request** — a node never repeats its own frames and we cannot originate one
ourselves (facts 21, 29). Two sim lessons worth keeping, both found by the
first failing run: the sim's RX buffer holds **one** frame, so two injections
arriving inside one poll cycle overwrite each other (the test helper
`mc_inject_heard` waits for each frame to be heard before the next lands), and
`mac_then_decrypt` returns firmware's **zero-padded** tail, so a test asserting
an exact decrypted length asserts the padding too.

**MeshCore relay is a slot property, the MQTT credential chain never refuses, and
the library's identity rides the build line (2026-12-20, operator round: "turning
on meshcore relay should be at slot level, not config level" / "get rid of this env
requirement for mqtt password! It should come from defined config").** Three facts,
each amending or extending one above.
- **`Slot.relay` is the thirteenth-plus-one slot key** (`Option<bool>`; unset
  inherits `[mc_relay] enabled`, `Some` overrides it for that slot). 
  `Config::any_mc_slot_relaying()` is the **one resolver**, and the engine gate,
  the `path_hash` requirement in `validate`, and the startup banner all ask it —
  the same shape as `Slot::role`: a `relay` on a Meshtastic slot stays in the file
  with a startup WARN rather than being silently erased. `/api/config/slots`
  carries it in the draft and the write (`None` omits the key = inheritance) and
  the views answer the **resolved** value plus `relay_source` (`"slot"` /
  `"mc_relay"`), so a page cannot present the table's value as the slot's.
  `POST /api/config/mc_relay` is kept for API compatibility but the dashboard's
  `McRelayToggle` is deleted: /config's relay row is a read-only resolved view
  pointing at /slots, and /slots carries a per-MeshCore-slot select whose default
  option names the table's value. The outage this fixed was configuration (the
  deployed file's `[mc_relay] enabled = false`), but the operator's ask stands:
  the switch belongs where the slot is edited.
  **The same operator's first click found two gaps the round's tests could not
  see**, both fixed the same day: (a) a slot opt-in on a file with no
  `path_hash` answered the validation wall with no UI way to act on it — the old
  toggle route repaired that (auto-wrote `path_hash = "auto"`), the new write
  path did not, and the repair's own condition was stale (legacy
  `[mc_advertise].enabled` only, blind to `[[identities]]` rows). `slots_api` now
  performs the same repair — absent key only, armed identity required
  (`mc_advert_armed`), warning in the answer, Preview included — and the mc_relay
  route's repair asks `mc_advert_armed` too. (b) **The startup stamp resolution
  was gated on the table's bit** (`if cfg.mc_relay.enabled`), so a slot opt-in
  with `path_hash = "auto"` resolved nothing and forwarding stayed off — heard,
  decoded, never repeated, with the banner the only witness. The gate is
  `any_mc_slot_relaying()` now, the same resolver the relay itself asks, and
  `a_slot_opt_in_with_an_auto_path_hash_stamps_its_forward` pins it (verified to
  fail with the old gate restored — the both-directions test above missed it
  because both of its runs name an explicit hash, which resolves at `Run::new`).
  `replay.rs` and the presets starter follow the resolver too, and the
  advertiser banner prints the key path and interval the entity actually loaded
  (it used to print the legacy table's, naming a key file the run never opened).
 - **`[mc_relay] max_hops` defaults to firmware's ceiling (64), not 3** (2026-12-20
   evening, the operator's "still not turning on … route display … ping" round).
   The relay was armed and stamping (`path_hash=788344 (our identity)`) but the
   deployed net's traffic arrives at 6–19 flood stamps and the gate
   `path_hops() >= max_hops` defaulted `max_hops` to 3, so **every** deep flood
   was refused with `mc fwd skip: max_hops`. Firmware has no such threshold:
   `Mesh::routeRecvPacket` (`mc:src/Mesh.cpp:344-357`) relays any flood where
   `(n+1)*getPathHashSize() <= MAX_PATH_SIZE` (64 B), and
   `forward_for_relay`→`append_path` already enforces exactly that ("path full").
   `path_hops()` is bounded at 63 (6-bit count), so a default of 64 makes the
   invented gate provably never fire; it stays as an opt-in tightening. The stamp
   itself was proven **byte-faithful** (the operator's "check the way the path is
   being stamped … please compare"): firmware appends `Identity::copyHashTo` =
   `pub_key[..frame's hash_size]` and bumps the count, `append_path` does the same
   and keeps the size bits — confirmed against the live b4/35 captured-copy test
   and the three frames fadeface emitted (`21 01 78`, `09 43 …78 83`,
   `15 81 78 83 44`), each decoding exactly as firmware would build it. Two things
   that round also settled: the net carries 2-/3-byte path-hash frames that shipped
   firmware never produces (`PATH_HASH_SIZE 1`, origination writes `path_len = 0`)
   — a non-firmware sender's, relayed faithfully, not our stamp; and a 1-byte stamp
   resolves only on a client holding our advert, whose next flood-advert was ~43 h
   out (the 47 h default), so "Send Broadcast Now" or a shorter interval is the fix
   for a client that missed it. `a_deep_path_flood_is_relayed_because_firmware_has_no_hop_threshold`
   grades a 16-stamp copy byte-for-byte and was verified to FAIL with 3 restored.
   **The deployed container needs the new image (or `max_hops = 64`) to benefit.**
   Applied the same evening: `max_hops = 64` written into fadeface's live
   `[mc_relay]` (backup kept beside it), container restarted — the new run
   forwarded `hops=19`/`17`/`14` floods with `stamp=788344` and **zero**
   `max_hops` skips, and a forced on-demand advert was **witnessed
   re-forwarded by neighbor `d7`** (`mc tx-witness ADVERT hops=1 path=d7`).
   Two protocol facts from the same round, answering the operator's
   route-display and ping questions: (a) a client resolves a path stamp only
   from our **advert** — the identity key was new that day and the advert
   cadence is ~47 h, so no client knew us; forcing one is the fix, and
   `Send Broadcast Now` is the UI lever; (b) a MeshCore **ping is answered
   only when direct-routed**: the app floods it when the contact has no
   stored path (`BaseChatMesh::sendAnonReq`: `OUT_PATH_UNKNOWN` →
   `sendFloodScoped`) and firmware answers ANON sub-types only on
   `isRouteDirect` (`MyMesh.cpp:584-590`) — so a flood-routed ping (the
   operator's arrived at `hops=11`) is correctly ignored by us and by every
   stock repeater; our responder skips it with the same reason string.
- **The MQTT credential chain never refuses** (operator instruction): 
  `resolve_chain` is env-if-set-and-non-empty → stored `password` → `None`, and 
  both startup bails (unset variable with nothing stored; empty-string variable) 
  and the write-path `400` in `mqtt_api::plan_air` are gone. `password_env` stays 
  as an optional override, the dead-name removal behind a fresh password stays, 
  and a session with no credential simply connects anonymously — a broker that 
  requires one says so on that airframe's bus row, which is where the operator 
  looks. This amends fact 42's "a `password_env` naming an unset variable 
  disables the publisher": it now resolves to no password, never to a refusal. 
  The seed's interlock line is commented out. `tools/mqtt-smoke/run.sh`'s 
  refused-start phase now grades the anonymous connect, and two harness bugs 
  surfaced on the way: the long-running `mosquitto_sub` needed `stdbuf -oL` (a 
  redirected stdout is fully buffered, and a subscriber killed at script exit 
  loses its tail), and the check needed **its own subscriber** — the main 
  `$root/#` one is killed after its own phase, long before this phase runs.
- **The library identity rides the build line.** `build.rs` parses the workspace 
  `Cargo.lock`'s git-source line (`?tag=…#sha`) of the first `rustmesh-*` package 
  and stamps it next to the daemon's own commit; a dev workspace (path deps) has 
  no such line and answers `libs: null`. It is served on `/api/status`, the JSON 
  index and both WS `hello` frames. `format.ts::buildLine` shows both trees'
  seven-character commit hashes beside their versions/tags, including a library
  tag and hash together; the API keeps the full values for diagnostics.
- **The About dialog and the full build stamps (2026-12-21, operator: "rust
  crate version got removed … an about model that opens when clicking that gives
  … version, full git commit hash, build date").** The compact line gives the
  library clause its tag when it has one, its version otherwise (`rustmesh
  v0.1.0` for a tagged release, `rustmesh 0.1.0` for a workspace build), and a
  `source = "workspace"` library drops its hash — it would only repeat the
  daemon's, since a dev workspace's path dependencies *are* this tree. The full facts live in one
  **About this build** dialog (`ui/src/components/BuildAboutDialog.tsx`), opened
  by all three copies of the version line (sidebar foot, phone More sheet, the
  Overview's Build row via a `btn sm ghost` action), following the packet
  viewer's modal contract exactly (scrim, `role="dialog" aria-modal`, Escape and
  scrim close, focus trap, close button first focus, frozen body scroll) — not a
  native `<dialog>`, for the PWA-over-http reason `MoreSheet.tsx` documents.
  Backend: `build.rs` stamps `RR_BUILD_COMMIT_FULL` (env or `git rev-parse
  HEAD`), `RR_BUILD_EPOCH` (the build script's own run time; `RR_BUILD_EPOCH` is
  the reproducibility override) and the library's `RR_LIBS_VERSION`/`SOURCE`/
  `COMMIT_FULL` — `source` is `git` for the published dependency, `workspace`
  for path dependencies (whose commit is the daemon's own, the honest answer),
  `registry` for a crates.io row. All served **additively** (`commit_full`,
  `built_epoch`, extended `libs`) on `/api/status`, the JSON index and both WS
  handshakes, and described in the openapi schema; `null` stays unknown, and a
  browser never invents a date or lengthens a hash it was not given. The
  Dockerfile and `docs/containerization.md` carry the new build args (a container
  built without `RR_BUILD_COMMIT_FULL` answers `commit_full: null` — the dialog
  falls back to the short stamp). Graded: full `tools/ci.sh` green, six formatter
  tests, and CDP on a `backend = "sim"` run at 1440×900 and 390×844 — both line
  copies open the dialog, focus lands on Close, Escape closes, the Overview
  action opens the same modal, the card fits 390 px with the full hash wrapping.
- **The packet viewer's Interpretation block stacks.** A field whose value is a 
  nested list sat in the two-column grid's 66% value column, so a short key 
  (`address`, `structure`) left a wide gap and double-indented the contents — 
  the operator's "pushed to the right". Block fields now stack full-width with a 
  left rule keeping the parent→child order. The phone-width widening was 
  `.sfrom`'s `nowrap` (a 370 px origin string at a 390 px viewport widened the 
  layout viewport, so the *fixed* gate and tab bar grew to 420 px and the 
  focused close button scrolled the card off-screen); both it and `.srow-signal` 
  wrap now. Graded by CDP measurement at 320/390/1440: `scrollW == vw`, no 
  offenders, dialog and feed-only.

**MeshCore relaying is ON by default, and the tri-state key makes "unset" the
common case (2026-12-20, operator ask: "make relay default to on" — and the
pi-directional config dump that settled the design: a MeshCore identity row and
no `[mc_relay]` table at all).** `McRelay.enabled` is `Option<bool>`: **absent
means on** (`McRelay::relay_enabled()` is the resolver, `unwrap_or(true)`),
`true` arms it, `false` turns it off, and a slot's `relay` key still overrides
the table either way. Two defaults moved with it because a default-on relay
with the old ones is a relay that cannot fire: **`same_slot` defaults to
`true`** (every MeshCore repeater is a single-radio device — the ingress slot
joins the egress list, which is the shape fadeface and pi-directional both
run) and **an absent `path_hash` reads as `"auto"` while `enabled` is absent**
(`path_hash_is_auto`), so a fresh box's stamp resolves from the identity the
/identities wizard creates. An explicit `enabled = true` does **not** get the
auto treatment: its refusal names the fix (`path_hash = "auto"` or bytes),
which is the point of the explicit state.

**The default waits for a stamp, and waiting is dormant — never a refusal.**
`Config::validate` refuses only an **explicit** ask with no resolvable stamp
(`Config::mc_relay_explicitly_asked()`: the table says `true`, or a slot says
`relay = true`); the default-on state with no identity starts, prints
`mc relay DORMANT (on by default): …` once, and the flood path returns
**silently** at the no-stamp arm — a busy air must not turn every heard frame
into a skip line for a relay that was never armed, and refusing a fresh box
would be chicken-and-egg with the wizard whose write's own restart arms it.
The engine's per-frame gate is unchanged (`mc_relays(cfg)`), so the responder,
discover reply and TRACE paths keep their own identity gates. The
`mc_relay_api` route lost its "no table = already off" no-op shortcut with the
same reasoning: toggling **off** on a table-less file now writes the explicit
`false`, because an absent table is the on state. `presets_api`'s keep-an-MC-slot
condition deliberately does **not** include `relay_enabled()` — that would fire
on every file — `any_mc_slot_relaying()` already says "relaying with MC air
present". The served view answers `enabled: null` for the absent key, and the
three UI readers treat null as on: `/slots`' relay select (which resolved the
default before the 2026-12-20 on/off-only menu below), the
Overview's relay Fact (whose note distinguishes "resolves from the identity"
from "dormant — no identity"), and /config's Troubleshooting line, which now
says *dormant — generate one on Identities* instead of the old "forwards are
dropped". The seed ships `[mc_relay] path_hash = "auto"` + `same_slot = true`
with **no** `enabled` key (an explicit `true` in a seed would refuse the
fresh-box flow the 2026-12-20 morning round built). `config.combined.toml`
dropped its stale `max_hops = 3` pin for 64 in the same pass.

Graded: **762 `rr-daemon` tests green** (three new: the config-level
default/dormant/explicit matrix, the sim default-on repeater graded
byte-for-byte against the identity's stamp, and the sim dormant run that hears
and repeats nothing), clippy `-D warnings` clean, `tsc`/`check:tokens`/vite
clean, and the three behavior tests **verified to fail with the old resolver
restored** (`unwrap_or(false)`). One harness fact: `tools/ui-copy-lint.mjs`
was already red at HEAD — CI does not run it, so the 2026-12-20 rounds' wordy
log lines left the 33-literal ratchet stale unnoticed; this round's diff adds
zero (the HEAD-vs-tree detail lists are byte-identical), so the budget moved
to 34 **with the drift recorded in the script**, not silently. The
pi-directional box needs the new image (or an identity + one config write) to
benefit: its file parses against both old and new code, and under the new one
its armed `mc_advertise-2` row resolves the stamp at startup and the relay
arms itself.

**The pi-directional follow-up ("still not working") was `same_slot = false`,
and the two UI gaps it exposed are fixed the same night (2026-12-20, operator
pasted the box's full config).** Its `[mc_relay]` still carried the old seed
shape — `enabled = false`, **`same_slot = false`** — over a plan with exactly
one MeshCore slot, so `mc_egress_slots` answered `[]` for the only air that
could carry a forward: relay armed, stamp resolved, **nowhere to leave**. That
is the shape the banner already names (`0 forward target(s) — needs a second
meshcore slot or [mc_relay] same_slot = true`), and the config fix is one line
(`same_slot = true`) plus the new image (the file sets no `max_hops`, and an
older default of 3 skips this net's 6–19-hop floods even with egress fixed).
Two UI facts the round also settled, both operator asks:
**(1) The `/slots` MeshCore relay menu is on/off only** — "it should only be
off or on". It now shows the state the slot *resolves to* (its own key when it
names one, else the plan-wide default) and picking writes the key explicitly;
a draft never picked stays keyless in the file and keeps inheriting, so the
tri-state survives for hand-edits and seeds while the menu stops offering
"inheritance" as a third toggle the operator read as a state.
**(2) `POST /api/config/slots` answers the zero-egress fact.** A candidate that
arms MeshCore relaying on a slot whose `mc_egress_slots(i)` is empty gets a
`warnings` line naming the slot and `same_slot` — the `mc_relay` route always
stated this for its own writes, but the slot route (the one the operator
actually used) stayed silent, which is what turned a one-line config fix into
a round trip. The route states the fact; it does not rewrite `same_slot`,
which is the operator's direction decision. Pinned by
`arming_relay_over_a_one_slot_plan_warns_when_same_slot_leaves_no_egress`,
whose contrast half (the default `same_slot`, the single-radio shape) asserts
silence.

**An identity removes cleanly: the auto path_hash refusal became dormancy, and
the ping root cause turned out to be a first-byte collision (2026-12-21,
operator ask: "please fix, an identity should easilly be removed/added. It
shold disable any slots that all ready use that identity until a new one is
replaced" — the continuation of the ping/traceroute round, whose root cause
this session also pinned).**

**The ping root cause is a first-hash-byte collision, not a responder bug.**
Forensics on fadeface found that frames addressed to any current or retired id
**never arrived** — Meshtastic `to=698B5BCB` (current) and `to=9D211C4E`
(retired): zero; MeshCore `to=0x78` (current prefix) and `to=0x02` (retired):
zero; not one `mc request skipped:` or `reply ->` line in the whole log — while
the responder is proven alive by three sim tests
(`an_anon_clock_request_is_answered_and_rate_limited`,
`a_flood_status_request_draws_a_path_return_and_a_replay_is_refused`,
`a_meshcore_unicast_reports_both_addresses_without_naming_a_node`). The
neighbour table shows why: fadeface's node `788344` and **BIRDSEYE ROUTER's
`78c372`** share the leading hash byte `0x78`, and MeshCore's ANON_REQ
addressing works on the 1-byte dest — the app resolves "prefix 78" to two
repeaters and the ping is never addressed or encrypted for fadeface's full
key. Remove+rebroadcast cannot fix it (BIRDSEYE stays on the net); the fix is
**regenerating fadeface's identity with a non-`78` first byte**, which needs
the remove flow to work.

**The remove flow was bricked by a bail in `Config::validate`.** Removing the
MeshCore identity `path_hash = "auto"` resolves from answered a refusal
("Not saved"): an explicit relay ask (`enabled = true`) + `auto` + no armed
identity was a bail. But that state is **dormant and safe** — the engine
provably never airs a MeshCore copy without a stamp (the flood path's no-stamp
arm and the bridge both drop it; the only two production `forward_for_relay`
sites are gated on `own_path_hash`), the startup banner already declares
dormancy in words, and the default-on relay already treated this exact state as
dormant. Refusing the explicit case was inconsistent and blocked the one flow
an operator must be able to finish. The bail is gone: `auto` + no identity is
dormancy for an explicit ask too, while a `path_hash` that is **neither**
`"auto"` **nor** valid hex is still refused (a value typed wrong, not a state
to wait out). Slot detachment on remove already existed
(`detach_slot_identity`); the refusal was the only blocker.

**The dormancy warning asks the engine's real question, not a looser one.**
The first version warned on `!mc_advert_armed()` ("some mc_advertise entity is
enabled") — but the engine arms an advertiser only for an entity a slot
**carries** (`Advertiser::from_entity` resolves `identity_egress_id`, and a
declared row "must not borrow the first slot of its kind"), so an enabled
row no slot references leaves the relay dormant exactly like no row at all —
and the warning missed it. That is fadeface's live shape after its detach:
`mc_advertise-2` enabled, `meshcore-2` carrying `identities = []`, relay
DORMANT in the log. The warning now asks *is there an enabled mc_advertise
entity with an egress slot*, and its wording names both remedies (add one; or
assign the one you have to a slot). The same correction swept every place that
still described the old refusal: `McRelay::enabled`'s doc, `mc_advert_armed`'s
doc, `mc_relay_api`'s header and repair comment, the openapi description,
`web-api.md`, `containerization.md`, the example seed, and the DORMANT banner
itself — the "(on by default)" parenthetical is gone (an explicit ask reaches
that arm now), the auto arm asks the carried question instead of "does its key
file exist" (a missing key is created on the spot, never a cause), and the
advice names carrying the identity on a slot, because generating alone does
not arm it.

Pinned by tests: `disabling_the_last_advert_goes_dormant_not_refused`,
`removing_the_last_stamping_advert_goes_dormant` (an additive write while the
built-in table stamps warns nothing → disabling it, leaving an unassigned row,
warns → removing warns),
`removing_and_regenerating_the_relay_stamp_identity_round_trips` (the
operator's click path: remove → dormant warning → generate → armed again;
generate-while-unassigned is still dormant), and
`auto_path_hash_is_the_identity_and_goes_dormant_without_one`. The `MC_RELAY`
fixture's slot now **carries** `mc-main`, so the fixture matches what its own
doc claims. 768 `rr-daemon` tests green, workspace green, clippy + rustdoc
`-D warnings`, copy-lint ratchet unchanged (served 4, log 33).

**The recreate silently adopted the old seed, and the fix is that a new
identity never lands on an orphaned key (2026-12-21, same day, operator:
"deleting identity worked, recreating did not fix ping issue, and it is still
saying there are two even after removing. is it not even using new identity??").**
It was not using a new identity — there was none. The remove deleted the row
but left the seed on disk (a key outlives its row — correct in isolation). The
auto-naming allocator (`{kind}-{arr.len()+1}`) handed the regenerate the
**same id** (`mc_advertise-2`, with only `nodeinfo-1` left in the array), the
derived key path hit the Dec-20 file, and `generate` **adopted** it: same node
`788344`, same colliding `0x78` byte. The air corroborated it — 20 s after the
recreate, `mc advert on demand 788344 … irq=0x0001` + `tx-witness ADVERT …
path=b4`: the operator's "Send Broadcast Now" had re-broadcast the old
identity, which is why the app still showed two `78` nodes. The answer carried
`created: false`, but nothing made that loud. The fix, both layers: an
auto-named id **skips** ids whose derived seed file exists (the shared
derivation is `config::derived_key_path`, which `IdentityEntity::key_path` now
calls too), so remove→generate always mints a fresh seed; and a generate that
adopted (`created: false` — the explicit `id`/`key` case) answers a **warning**
naming the path, the reused node and the remedy.
`generate_reuses_an_existing_key_and_says_so` keeps the explicit-key adoption
and now asserts the warning;
`generate_after_remove_mints_a_fresh_identity_over_an_orphaned_seed` pins the
operator's exact flow (generate → remove → generate ⇒ `created: true`, a
different node, its own key file). The `web-api.md` bullet still describing the
pre-dormancy 400 ("The stamp is the one refusal this shape keeps") was
corrected in the same pass — it contradicted the route's own dormancy text.
Unblocking fadeface was operational, not code: its orphaned seed was retired
in-volume to `mc-identity-mc_advertise-2.key.retired-788344`, so the deployed
build's next generate mints a fresh one; the code fix rides the next image.
769 `rr-daemon` tests green.

**A MeshCore ping is not a free probe: every node ignores a flooded one by
design, and until now the log could not say so (2026-12-21 evening, operator:
"i tried pinging other nodes on same version… and they all get timeout — is
there still a pinging problem?").** The evidence, from fadeface's own log:

- **Not one frame addressed to fadeface appeared** — no `to=0x78` anywhere in
  the container's whole lifetime (the old `788344` prefix), and **zero**
  `reply ->` / `mc request skipped:` lines ever. Its responder was never
  exercised: whatever was pinged, it was not this node.
- What the air *did* carry is instructive: the operator's companion
  (`from=0x48`) flooding `REQ` to `0xa8/0xab/0xac/0x4b` and `TXT` to `0xf3`,
  plus `ANON_REQ` floods. That is exactly what MeshCore emits when the app
  holds **no path** for the contact.
- **The rules that make "all nodes timeout" expected**: a ping is
  `ANON_REQ`/`BASIC`, and firmware answers the data sub-types **only on
  `isRouteDirect()`** (`mc:src/simple_repeater/MyMesh.cpp:585-591`); a flooded
  ANON is opened and dropped by *every* node, stock or ours (our responder
  mirrors the gate: `mc_requests.rs` "ANON_REQ flood-routed (answered only
  direct)"). And a status `REQ` is answered by stock repeater firmware **only
  for a known admin client** (`onPeerDataRecv`'s ACL gate), so a non-admin app
  gets silence there too.
- **Where a ping's path actually comes from — and why other routers answer
  without auth.** Firmware's `populateContactFromAdvert` leaves
  `out_path_len = OUT_PATH_UNKNOWN`, but the **app** receives each advert's
  path (`CMD_GET_ADVERT_PATH`) and pushes it to its node as the contact's
  `out_path` (`CMD_ADD_UPDATE_CONTACT` → `updateContactFromFrame`). A contact
  whose advert path the app holds therefore pings **direct**, and a MeshCore
  node answers it with no login. This is why "other routers ping fine": their
  advert paths reached the app; fadeface's had not (the only advert in the
  window was still the old `788344` identity). A pubkey-known contact with no
  path falls back to `out_path_len = 0` — zero-hop direct, answered only in
  earshot. Common rule: **only a direct ping is answered; a flooded one is
  refused by every node.**
- Fadeface has heard 15 MeshCore neighbours, **none `0x48`**, so a status
  `REQ` from the operator's node resolves no candidate key
  (`Store::mc_pubkey_candidates`) and is `NotOurs` — closing the PATH return
  a REQ could teach, but not the ANON ping, which carries the sender key in
  the clear and is answered whenever the app's route is direct. If the app
  cannot obtain a direct path, the options are the deferred login/ANON-password
  flow or deliberately answering **flooded** `ANON_REQ/BASIC` (opt-in,
  documented deviation; stock firmware refuses it).
- **The instrument fix this round**: `PT_ANON_REQ`'s cleartext pair is
  `dest_hash(1) || sender_pubkey(32)`, and the log/snoop had no accessor for
  it (`unicast_hashes` deliberately excludes it). New
  `Frame::anon_hashes()` returns `(dest_hash, sender_key_prefix)` — on a
  1-byte mesh the sender's key prefix is exactly the byte `copyHashTo` would
  write as its src hash (fact 29) — and the `mc ANON_REQ …` line, the snoop
  row/preview ("an anonymous request to 0x… from 0x…") and the PHY-failure
  view now name it. Pinned by
  `an_anon_request_names_its_destination_and_key_prefix`; no air behaviour
  changed (`unicast_hashes` still refuses ANON, its doc now points at the new
  accessor). 769 `rr-daemon` + 84 `rustmesh-meshcore` tests green.
- **The trace relay read the wrong bytes** (same evening, operator: "check
  tracepath functionality as well, as thats also not working"). `relay_trace`
  scanned the **header path** for our prefix, but on a TRACE that array holds
  **SNR bytes** — one per relay already crossed (`mc:src/Mesh.cpp:61`) — and the
  hop list is at the **end of the payload** (`sendDirect`'s TRACE append,
  `:698-702`). Firmware's match is positional: with `n` SNRs collected, test
  `payload[9 + (n << path_sz)]` at entry `1 << (flags & 3)` (`:48-58`). So
  nearly every trace whose next hop was us was refused and died at our door.
  Fixed `8c0cc14`: positional match, the destination arm (`offset >= len`)
  left alone (a repeater's `onTraceRecv` is a no-op), 2-bit entry size
  honoured, payload verbatim. Tests rebuilt to firmware's layout (hop list in
  the payload, SNRs in the header path, a 2-byte entry, the 62/63-SNR
  boundary), and the sim test injects that shape and asserts one SNR gained
  with the payload byte-identical. 769 `rr-daemon` + 85 `rustmesh-meshcore`
  tests green.
- **A zero-hop advert is on demand only, and the button for it is on
  `/identities`** (2026-12-21 evening, operator: "pings are only supposed to be
  0 hops; tracepaths can be multiple" + "create a button in the UI for sending
  a 0 hop broadcast on demand"). Firmware's `advert.zerohop` — a `ROUTE_DIRECT`
  advert with `path_len = 0` — is the frame that makes a nearby app store a
  `Direct` contact (and so a path it can trace) instead of showing `Flood` /
  `No Path Info`. It is **not scheduled**, and that is a firmware fact, not a
  shortcut: the 2-minute default exists only on a factory-fresh node —
  `CommonCLI::savePrefs` disables `advert.interval` whenever
  `interval * 2 < 60` (`mc:src/helpers/CommonCLI.cpp:160-164`) and the CLI
  accepts only 60–240 minutes, so every configured repeater's steady state is
  `0`. A second timer here would be airtime stock firmware does not spend. So
  `Advertiser::plan_local_frame(now_epoch)` builds it (`build_zero_hop_frame`
  over the same signed payload, drawing from the same monotonic `last_ts`, so a
  local advert cannot make the next flood advert a replay), `POST /api/advert
  {"protocol":"meshcore","local":true}` parks it, and the MeshCore card's **Send
  0-Hop Advert** is the click. It never moves the flood schedule (`book.next_epoch`
  is written only on the flood path) and it is MeshCore-only: `local` with
  `meshtastic` or `both` is refused by name rather than silently sending a flood
  nodeinfo. The deployed flood interval is the operator's and untouched
  (`169200 s`). Pinned by `a_local_advert_is_zero_hop_and_on_demand_only` and
  `a_zero_hop_advert_is_parked_as_local`; 772 `rr-daemon` tests and full
  `tools/ci.sh` green. **The chip receipt landed on air** on both deployed boxes the
  same evening (`mc advert local on demand 3f13b5 … mode=0x20 irq=0x0001`, and the
  same line for `d045c0`), and a flood on-demand send 14 s later is what moved
  `next_epoch` — not the local one. The witness still owed is the operator's: the app
  reading `Direct` after one click, then a tracepath over that path.

**MeshCore advert forwarding is on by default, and the advert log line names its
frame (2026-12-21, operator decision when asked: forward adverts on both boxes and
as the code default; keep TRACE stock — no reply).** `[mc_relay] adverts` was
`false`, so both deployed boxes logged `mc fwd skip: advert` on every advert they
heard while the air's other repeaters copy them (facts 20/31's `11 01 b4 …`,
`11 01 35 …`). The reason to forward is the same fact that made the ping round
unsolvable: **an advert is the only MeshCore frame that carries an identity**, and
the app learns a contact's `out_path` from the **flood** advert's relay stamps
(`CMD_GET_ADVERT_PATH` → `updateContactFromFrame`), so a segment that drops adverts
makes every node behind it unnameable and untraceable — and a **zero-hop** advert,
which is what `Send 0-Hop Advert` sends, fixes only a listener already in earshot,
because a direct frame with an empty path has nothing for a repeater to extend.
Firmware's `routeRecvPacket` (`mc:src/Mesh.cpp:252-288`) has no advert exception at
all. This is the third invented-conservative-default corrected here after
`max_hops = 3` and `same_slot = false`; the storm argument is bounded by mechanisms
firmware already relies on (the Ed25519 verify a forged advert cannot pass, the
packet-hash dedup that turns our own copy into `mc dup`, the strictly-newer
timestamp — fact 23). `adverts = false` remains the off switch and saves ~0.76 s of
air per advert; the skip runs **before** the verify, so refusing costs nothing. The
gate is unchanged in code (`pt == PT_ADVERT && !rl.adverts`), only the `Default`
moved, and `mc fwd skip: advert` is now an explicit operator choice rather than a
silent one. The second half is instrumentation: `emit_frame`'s receipt carries the
frame head (`f=…`) like the relay line already did, because the two advert forms
differ in **one byte** — `0x11` flood vs `0x12` direct — and without it the log
cannot answer "which form actually left?" That question is the operator's first
click after the button, and the answer was previously only inferable from the byte
count. Verified on a `backend = "sim"` run: the button emits `f=1200…`, the flood
send `f=1100…`, both `mode=0x20 irq=0x0001`. Graded by `tools/ci.sh` (773
`rr-daemon` tests), with the default's own assertion added to
`mc_relay_defaults_to_on_and_goes_dormant_without_an_identity`, and
`examples/config.mc-sweep.toml` corrected off its retired `max_hops = 3` in the same
pass. **TRACE stays stock by the same operator's decision**: we reforward a trace
whose path names us (fact 29's positional fix) and never answer one as destination,
because a repeater's `onTraceRecv` is a no-op (`Mesh.cpp:42-68`).

**A Meshtastic unicast to us can now be ACKed, and a MeshCore trace that ends
here is recorded rather than answered (2026-12-21, operator ask: make the
repeater behave like stock firmware for a ping and a tracepath).** Two halves,
one decision each.

**(1) Gap 24 landed behind `[relay] unicast_ack` (default `false`).**
`responder::AckKind` + `offer_ack` port firmware's three `ReliableRouter::
sniffReceived` arms (`fw:src/mesh/ReliableRouter.cpp:95-160`): a request
(`want_ack && !is_answer`) → `Routing{NONE}`; an **answer** heard directly
(`hop_start >= hop_limit`) or with `next_hop == us` → the same ACK, which is how
firmware knows it is the reply's recipient rather than a listener three hops on;
a `want_response` no module here handles → `Routing{NO_RESPONSE}`
(`RoutingModule.cpp:64-80`, one code so a remote cannot probe PSKs). The reply is
`crypto::data_reply` — fact 49's fresh `Data`, no `want_response`, no `dest`,
`request_id` set — and `hop_limit_for_response` the same helper the nodeinfo and
trace answers use. **`Refusal::Suppressed` and `NotArmed` claim the request** (the
NAK is suppressed) because they are firmware's `ignoreRequest`: a module that has
the ask and declines still owns it (`NodeInfoModule.cpp:153/:159`). **No ACK
suppression was ported** — firmware allows several ACKs of one packet "in case the
our first ack gets lost" (`ReliableRouter.cpp:110-112`), so three hearings of one
frame earn three answers; suppressing them would look like an improvement and
would weaken the net's own redundancy. The gate is `if cfg.relay.unicast_ack`
with **no separate monitor check**, because the TX path's existing `tx refused: …
is a monitor run (RX only)` arm already keeps it off the air — the same shape
the nodeinfo and traceroute replies already use (neither has its own monitor
check either), so "RX only" is enforced in one place rather than once per
feature. `ack ->` / `nak ->` are `tx-mt` **decision** lines, never `push_tx`
receipts (fact 39).

**(2) MeshCore has no trace answer to build, so the repeater keeps the evidence
instead.** The vendored tree's only `onTraceRecv` override is the *companion*
build's, and it pushes `PUSH_CODE_TRACE_DATA` (0x89) to its own attached app
(`mc:examples/companion_radio/MyMesh.cpp:855`); a repeater's is an empty virtual
(`Mesh.h:107`) and the originator expects nothing back. **No reply frame exists,
so none was invented** — that would be inventing protocol. `mc_trace_end` logs
`mc trace ends here (slot …)` and the snoop row's `preview` says the same. The
record sits **above** the `monitor || !mc_relays(cfg)` gate, because the ring row
is pushed above it: a log line below would make two renderings of one hearing
disagree about whether the hearing happened (the operator has been shown this
class of disagreement before). Flood-routed traces still never match —
`Frame::trace_terminates()` requires `is_direct()`, as firmware's arm does.
`trace_terminates()` / `trace_entry_size()` / a public `trace_hops()` are now the
**one** predicate for "is this trace mine, and where does its hop list end",
shared by the engine, `relay::relay_trace` (which gained a distinct
`TraceRelay::Terminates` instead of filing the destination as `NotOurs`) and the
framing view. Two same-round fixes were `8c0cc14`'s bug in new clothes:
`McFraming::Trace` carried a never-filled `snr_levels` (now `path_sz`,
`entry_bytes`, `targets`, `levels`, `terminates`), and **the packet viewer
rendered a TRACE's header path as a relay list** — the SNR bytes became "relays",
naming nodes that were never on the path. A TRACE row now reads `+11.00 dB` per
byte, `structure[]` names the array `snr_levels`, and `path_note` says what those
bytes are. Three harness facts cost a cycle each: `want_response` is **Data field
3**, not a header bit; opening a frame for a test goes through
`crypto::encrypt_channel` (CTR is symmetric — there is no `decrypt_channel`); and
`0xC0FF_EEu32` is a clippy `unusual_byte_groupings` error, so fixture tags are
written as byte arrays.

Graded: `tools/ci.sh` green — dashboard, fmt, `scan-clean --self-test`, clippy
`--all-targets -D warnings`, **1021 workspace tests**, doc both feature sets. New
tests: `a_unicast_for_us_is_acked_when_the_operator_arms_it`,
`an_unanswered_request_to_us_draws_a_nak`,
`a_trace_that_ends_here_is_recorded_and_nothing_leaves`,
`a_trace_that_ends_here_says_so_in_both_renderings` (log line **and** ring row,
and a still-running trace that must say nothing), and
`a_trace_shows_its_levels_and_not_a_relay_list` in the viewer. The record hook and
the ACK gate were each **verified to fail with the feature disabled** (`if false`
over the hook makes the both-renderings test fail; the ACK tests fail with
`unicast_ack = true produced 0 answers`). **Two of the three witnesses landed on
air the same evening** (facts 21, 29: a node never repeats or answers its own
frames, so the app has to originate them). The ACK: a traceroute addressed to
fadeface drew `trace reply ->` *and* `ack ->`, both on air as `prio=Direct`
frames with `mode=0x20 irq=0x0001`, and the peer answered with `portnum=5`
rows. The corrected TRACE relay, positionally: `mc TRACE direct hops=0 … len=12`
heard, `mc trace TRACE -> slot meshcore-2 len=13 hops=1` queued — one byte longer,
our stamp appended, fact 20's shape — and `on air … TRACE len=13 … irq=0x0001`.
**Still owed: a trace that terminates here.** No `mc trace ends here` line has
been heard yet, which is the one record this round adds and the one that needs a
peer to send a trace whose hop list ends at us.

## The operator round of 2026-11-29 (five features)

All five asks in `docs/TODO.md` are landed and graded on air. What each one is
built around, in one line each:

- **TX channel picker.** `POST /api/send` takes a channel **name**, never a hash
  or a key, validated against the `Shared::tx_channels` view the engine pushes at
  startup; a refused name says what is available and never echoes a secret.
- **Neighbours with state.** `neighbours.rs` is the store (names and positions
  from nodeinfos/adverts, the relay bytes each node was heard through, per-node
  hear counters, `hops`/`direct_seen`), fed only by the RX paths, persisted in
  `[state]`, read by `GET /api/nodes`. A name is a **claim**: `name_source` and
  `name_packet` are part of the shape so a page cannot present it as proof
  (fact 19). Direct means *this radio heard zero relays*, which for MeshCore is
  only true of an advert — a copy is a flood, so `via` says which one.
- **Relay-byte intelligence.** `GET /api/nodes` also answers `relays[]`: per
  observed path byte, its hear/hops/RSSI/SNR stats and `candidates[]` — rows
  whose id matches that byte, ranked by ramble's `hops*32 − snr/8·32` rule
  (`docs/ramble-relay-labeling-algorithm.md`). The match is per airframe: a
  Meshtastic `relay_node` is the **last** byte of the id, a MeshCore path entry
  is the **first** byte (fact 29), and a suffix-only match names nodes whose
  `from` never equalled that byte, so the answer carries `matched` and
  `unnamed_matches` instead of a confident single name.
- **Noise floor and air condition.** `GetRssiInst` (fact 43) sampled at most
  1/s in RX with no frame pending, never inside a dwell's frame read; the
  inter-packet gap and busy fraction come from `SlotCtx`'s existing counters.
  `GET /api/noise` answers per slot (floor as a **median**, gaps as min/median/
  max, channel usage, rejected reads) and `/api/metrics?minutes=` carries a
  `condition` block per slot so noise, usage and decoded ride one per-minute
  series. A rejected or missing read is no sample — see fact 43.
- **Packet viewer.** `viewer.rs` re-reads a stored frame by its snoop cursor and
  renders the protocol truth: MeshCore group text as fields + MAC status +
  plaintext + the flood path with each relay byte resolved against the neighbour
  store, Meshtastic as header + `PortNum`-named decode + the
  0xDE/0xC0 `RouteDiscovery` route. `GET /api/snoop/packet/<seq>` (and
  `latest`) is the only new write-free surface; it **never decrypts** (the keys
  are the scan loop's) and an evicted cursor is a `404` that says so. `/snoop`
  rows and `/nodes` rows both open it, so *heard → which relay → this frame* is
  one click path.
- **`/map`.** Leaflet over OpenStreetMap raster tiles (`MapPage.tsx`) — the one
  place the dashboard fetches a third-party asset. The CSP's `img-src` names
  `https://tile.openstreetmap.org` explicitly, so it is a deliberate, documented
  exception to "the daemon answers everything", and the page says so. A node is
  plotted only with a position that is in range and not `0,0` (`Position::new`
  refuses the rest at the boundary), unplaced nodes are **listed** with how their
  position arrived (`pos_via`) rather than dropped, a sender-chosen name reaches
  the map through `textContent` and never `innerHTML`, and the panel's packet
  link is disabled when the frame has aged out of the ring.

- **Positions, and their units.** One writer (`Store::note_position`), one unit
  on disk (**degrees × 1e6**, field names `lat_e6`/`lon_e6`), one unit out of the
  API (**f64 degrees**, `lat`/`lon`) — because Meshtastic advertises deg×1e-7 and
  MeshCore deg×1e-6, and a caller must not have to know that to plot a point.
  `Position::new` refuses out-of-range values and `0,0`, so the null island is
  never a dot; `pos_via` says which airframe carried it and `pos_packet` is the
  cursor of that frame. A position belongs to the node, not to a relay row: the
  candidate table says so in words instead of leaving a blank that reads as a gap.

**`rusb::devices()` panics on a host with no USB access, and `rmesh devices` in a
container died of it (2026-12-14).** libusb's global context is initialised on the
first call and rusb **panics** when that fails — `Can't init Global usb context`,
then `Once instance has previously been poisoned` for every later call in the same
process. A container that was not granted `/dev/bus/usb` is that host, so this was
not only three `rustmesh-ch341` tests failing on a CI runner (they claimed to be
"hardware-free" and were machine-free instead): it was the tool and any
device-detecting code path in a container taking the process down instead of
printing a line. `enumerate::usb_devices()` is now the only thing that asks
libusb for the list — it checks `/dev/bus/usb` first (the container case, so the
common answer is a quiet `Error::Unavailable` naming the remedy rather than a
panic on stderr) and runs the call inside `catch_unwind` for the sandbox that has
the path and still refuses libusb. The rule for tests: matching on
`Error::Unavailable` is the honest skip predicate, because a libusb failure that
is *not* "no USB here" must still fail them, and a permanently red runner is how
a check gets commented out. Graded both ways: 11 `rustmesh-ch341` tests pass on
this host, and inside `rust:1.99.1-bookworm` the same 11 pass with three printed
`SKIP … no USB access …` lines (verified with `--nocapture`, and that `/dev/bus/usb`
is genuinely absent there).

## Code map

- `crates/rustmesh-ch341/src/` — libusb transport. `device.rs` (open/lifecycle,
  UIO plumbing), `spi.rs` (`spi_frame`: CS-bracketed 0xA8 stream,
  bit-reversed bytes, 0x00 pads, exact `out+read+1` IN clocking),
  `gpio.rs` (UIO pins + retired `bit_bang_bytes`), `enumerate.rs` (adapter
  list + `Selector::parse` for `--usb`, port-path matching), `raw.rs` (lab
  replay). Everything re-exported from `lib.rs`.
- `crates/rustmesh-spidev/src/lib.rs` — `LoraBus` over `/dev/spidevX.Y` +
  `/dev/gpiochipN` (SBC hats). **UNTESTED on hardware**; one spidev
  `transfer()` per frame so CS stays held, MSB-first (no bit-reversal), and
  unmapped reset/busy/irq lines are a hard error rather than a fake read.
- `crates/rustmesh-sim/src/` — **lab-only** `LoraBus`: `lib.rs` (`Medium` = one shared
  in-process air, keyed by name; `open`, `inject`/`aired`/`received`/`is_rx` for
  harnesses, `SimBus` = the bus end with the NRST edge and DIO1 read) and
  `chip.rs` (opcode emulation, `Mode`, `Airframe` matching, per-node claim so a
  `(medium, node)` pair cannot be opened twice). Keeps the rules the fabric is
  tested against: audible only to a node armed in RX on a matching
  freq/SF/BW/CR/LDRO/sync/IQ, deaf outside RX, RX-buffer reads `(0, base)` until
  RX-Done (fact 18), CAD silent (fact 13), sync reg `0x0740` reset `0x1424` with
  writes honoured (fact 14), `GetStatus` `0x2A → 0x32` after the TCXO nudge
  (fact 4), DIO1 pulse at TxDone. `speed` scales wall clock only. Selected only
  by `backend = "sim"`; never auto-detected, never a fallback.
- `crates/rustmesh-sx1262/src/` — driver. `bus.rs` (`LoraBus` trait), `ops.rs`
  (opcode/IRQ constants, datasheet-verified), `radio.rs` (`Sx1262`:
  `cmd`/`cmd_read` + `wait_busy` (GPIO4), md-exact Get* framing).
  Re-exported from `lib.rs`.
- `crates/rustmesh-airtime/src/` — protocol-agnostic math: `symbol_us`/`frame_airtime_ms`
  (the SX126x formula with LoRaSymbolTime's +12.5 headroom), the bandwidth table
  (`bw_khz` 62 ⇒ 62.5 kHz on air), `ldro_required`, and the per-slot duty budget
  `SlotBudget`. Was `rr-core`, split by licence 2026-12-14: its `dedup.rs` and
  `queue.rs` (priority + `not_before` ordering, `cancel_relays` / `retarget_relays`
  for the dupe paths, `mt_from`/`mt_id`/`snr4` on `TxItem` so a dupe can find the
  pending relay and the clamp can read the queued SNR) moved into `rr-daemon`,
  because both are relay *policy* cited to GPL firmware — see
  `docs/third-party-licenses.md`.
- `crates/rustmesh-meshtastic/src/lib.rs` — Meshtastic 2.x air frames: header
  codec, rebroadcast verdicts, channel crypto (AES-CTR, Node-validated
  vectors).
- `crates/rustmesh-meshtastic/src/role.rs` — device roles (CLIENT default / ROUTER /
  ROUTER_LATE): slot-time math (`4.5 * 2^sf/bw + 7.6`), contention window from
  SNR (`map(trunc(snr), -20, 10, 3, 8)`, clamped — firmware's Arduino `map` has
  no clamp, deviation documented), the early (ROUTER) vs late (CLIENT /
  ROUTER_LATE) rebroadcast delay, the late-window worst-case clamp, and the
  unweighted path (no SNR → utilization 0 → CW_MIN → `random(0, 2^CW_MIN) * slot`). `rustmesh-meshcore` = MeshCore air frames: `Frame::parse`,
  `packet_hash`, `channel::{channel_hash_variants, calc_mac,
  decrypt_group_txt}` (AES-128-ECB + 2-byte HMAC-SHA256 MAC), `relay`
  (SeenRing packet-hash dedup, flood_would_loop guard, parse_advert), `unicast`
  (the REQ/ANON_REQ request+reply codecs at firmware's offsets, the
  `encryptThenMAC`/`MACThenDecrypt` envelope the group channel's primitives
  serve at 32 bytes, and the flood/direct/path-return frame builders) plus
  `identity::Keys::shared_secret` (the ECDH a unicast answer derives, graded by
  `tools/mc-ecdh-oracle`). Its two
  YayRF-derived modules (`links.rs`, `routes.rs`) are now the daemon's
  `mc_links.rs` / `mc_routes.rs` — see `docs/third-party-licenses.md`.
- `crates/rustmesh-radio/src/probe.rs` — `devices`/`probe` backing: `discover(DeviceQuery)`
  (id filters, `--all-usb`) and `probe`/`probe_with`, which reset the chip and read
  GetStatus twice. Healthy = `0x2a (STBY_RC) → 0x32 (STBY_XOSC)`; 0x00/0xFF = MISO
  stuck (no radio); unchanged = TCXO not powered (§1.3-4) and TX would be ignored.
- `crates/rustmesh-radio/src/lib.rs` — board layer shared by daemon and CLI tools:
  `Ch341Bus`, `Backend` (`Ch341(UsbMatch)` | `Spi(SpiConfig)` | `Sim(SimConfig)`),
  `RadioSpec` (plain struct, no config dep), `Radio = Sx1262<Box<dyn LoraBus>>`,
  `list_adapters`, `parse_usb_selector`, `open_radio` (the *verified* bring-up
  sequence — do not clean up; a `Sim` backend prints the loud `SIMULATED` banner
  there), `enter_rx`, `tx_frame`. Its `#[cfg(test)]` mod runs the real bring-up
  and `tx_frame` against `rustmesh-sim`.
- `crates/rr-daemon/src/` — `main.rs` (CLI; refuses `--usb`/`--spi` when
  `[[radios]]` is set, and sends `monitor`/`run` to the fabric when
  `cfg.is_fabric()`), `signals.rs` (`install(&Stop)`: SIGTERM/SIGINT park the
  cooperative stop, a second signal restores `SIG_DFL` and re-raises — fact 41),
  `queue.rs` (the TX queue: priority + `not_before` ordering, `cancel_relays` /
  `retarget_relays` for the dupe paths, `mt_from`/`mt_id`/`snr4` on `TxItem` so a
  dupe can find the pending relay and the clamp can read the queued SNR) and
  `dedup.rs` (the `(from, id)` seen-cache both the relay and the MQTT uplink dedup
  on) — both moved out of `rr-core` with the licence split because they are policy
  cited to GPL firmware; `mt_presets.rs` (every modem preset firmware ships, the
  `RDEF` region table and the `hash(name) % slots` frequency derivation — a
  transcribed firmware table, so it lives here and not in `rustmesh-meshtastic`; its
  `RegionInfo` is the wire shape `GET /api/config/presets` serves);
  `mc_links.rs`/`mc_routes.rs` (the MeshCore overhear link model and detour router,
  ported from YayRF and moved out of `rustmesh-meshcore` for the same reason),
  `mc_requests.rs` (the MeshCore unicast responder's orchestration: `ReplayGuard`,
  the anon rate limit, the answer builders and the queued 300 ms reply — what to
  answer, what to skip and why is its module header),
  `build.rs` (`ui/dist` → `OUT_DIR/dist`, placeholder when
  absent; also stamps the build identity — the commit and the release tag when
  that commit is tagged — env `RR_BUILD_COMMIT`/`RR_BUILD_TAG` first, then git,
  then unknown, watched via `.git/logs/HEAD` so a checkout moves the stamp;
  `buildinfo.rs` is the one place the baked values are read),
  `web/assets.rs` (embedded SPA serving: `GET /` Accept branch,
  `/api/*` JSON 404, extension fallback), `web/snoop_api.rs` (`/api/snoop` + the
  `/api/snoop/events` stream: the same `SnoopFilter` walk as REST, `hello` carries
  `capacity`/`retained`/`heard`, a live row is a bare `SnoopEntry`), `web/metrics_api.rs`
  (`/api/metrics?minutes=`: per-minute deltas of the since-start counters, the
  `frames == mt + mc + crc` identity, `decoded` event-driven and `neighbours` a gauge,
  plus each slot's `condition` block — floor/usage/gaps for the `/metrics` charts),
  `neighbours.rs` (the node store the operator asked for: `Neighbour` = what a
  *hearing* tells us, `NodeExtra` = what a nodeinfo/advert *claims* (name, hardware,
  role, position) plus the snoop cursors of the frames they came in on, `Store` =
  one table per airframe keyed `mt:<hex>`/`mc:<hex>` with a `by_id` side map for the
  MeshCore `!hex` form; `note_mt`/`note_mc` are fed only by the RX paths,
  `note_position` is the one writer of coordinates — `Position::{from_mt, from_mc}`
  convert deg×1e-7/1e-6 to the stored deg×1e-6 and `Position::new` refuses
  out-of-range and `0,0`; `relay_views`/`relay_view` answer the path-byte table, with
  `candidates` ranked by `relay_cost` = `hops − snr_db/8` (ramble's rule, unknown
  hops = worst case, unknown SNR = 0 dB) and `unnamed_matches` counting the
  nameless rows that also matched; `Direct` parses `direct_only`),
  `viewer.rs` (the packet viewer's interpreter: `view(&SnoopEntry, plain)` → a JSON
  document with the addressing the header carries, the `PortNum`/**type** name, the
  decoded text, the protobuf wire tree with firmware names, and the resolved flood
  path; **never decrypts** — it renders what the scan loop already put on the ring,
  and an unreadable frame gets a `reason` naming which key was tried, never a blank;
  `rustmesh-meshtastic::ports` supplies the `PortNum`/field tables cited line by line, and
  an unknown port stays "port 67", not a guess),
  `web/noise_api.rs` (`GET /api/noise?window_s=`: per slot the median floor /
  min-median-max gap / channel usage the scan loop measured, `source`
  `rssi_inst|heard_frames|unavailable` and a note whenever the number is a proxy —
  the API never infers a floor from packet RSSI without saying so),
  `web/packet_api.rs` (`GET /api/snoop/packet/<seq>`, `latest` accepted: a reader of
  the same ring, never of the radio; an evicted cursor is a 404 `aged_out` naming the
  oldest still held). The TX channel picker is **not** a new route: `dispatch("send")`
  grew a `channel` field that is a **name**, checked against the engine-pushed
  `Shared::tx_channels` (`note_tx_channels` at startup) so a wrong name is refused
  before anything is queued and no request can carry a key),
  `config.rs` (TOML + mapping to `rustmesh_radio::RadioSpec`,
  `[[slots]]`/`[[mc_channels]]`/`ldro`, `[[radios]]` + `[bridge]`,
  `[radio.sim]`/`[[radios.sim]]` (`medium`/`node`/`speed` → `Backend::Sim` via
  `backend_sim()`; validate accepts `ch341 | spidev | sim` and rejects an empty
  medium),
  `Slot::preamble()` (unset ⇒ MT 16, MC 32 at SF≤8 else 16),
  `Slot::dwell_ms()` (configured else airtime(128 B)+250 ms, floored),
  `frame_airtime_ms()`/`symbol_us()`/`dwell_default_ms()`,
  `cad.rs` (CAD scan planner + report: symbols per slot, visit cost, cycle vs
  shortest preamble), `lbt_decide` in `engine.rs` (yayrf retry/force),
  `coverage.rs` (pure coverage model: window = dwell−airtime(128 B),
  cycle = Σdwell+15 ms/switch, coverage = window/cycle; startup table + blind
  WARN), `advertise.rs` (`[mc_advertise]` scheduler: `due`/`plan_frame`/`note_sent`
  /`note_failed`, monotonic `last_ts` persisted so a restart cannot re-advertise
  inside the interval), `nodeinfo.rs` (`[nodeinfo]`: the signed Meshtastic identity,
  `plan_frame` → `emit_frame`, same persistence; the key decides the node number),
  `phy.rs` (the bounded LoRa CRC/header failure record and its unverified
  framing view; `web/phy_api.rs` serves it without touching the radio),
  `position.rs` (`[position]`: the fixed-position broadcast — `FixedPosition::
  effective_interval_s` applies firmware's 21 960 s stationary raise instead of
  refusing the file's smaller number; `plan_frame` builds a **signed** Meshtastic
  `POSITION_APP` through `rustmesh_meshtastic::position`, `precision_bits` is clamped to
  15 on a publicly-decryptable channel, and the MeshCore half is not a frame at all:
  `lat_lon_e6()` reaches the advert's `app_data` only; `due`/`note_sent`/`last_id`
  ride `[state]` as `position:` so a restart neither re-sends an id nor reuses one),
  `mqtt.rs` (the publisher thread: a *reader* of `Shared`, reconnecting with
  exponential backoff, `ON_AIR_KINDS`/`is_on_air` = the receipts the engine pushes,
  `chip_receipt` lifting `mode`/`irq` out of a line without inventing them,
  `bus_view_off(&Mqtt, radio, fabric)` (the self-report row for a run that never
  started a publisher thread — fact 42),
  `Session::status_json` (the retained document — online and offline from one
  writer, every field cumulative or absolute because a subscriber may hold it for
  hours) and `offline_status(radio, client_id, ts, Why::{Will, Clean})` for the two
  ways this client stops), `mqtt_proto.rs` (MQTT 3.1.1
  codec, std only: CONNECT/CONNACK/PUBLISH/PINGREQ/DISCONNECT, remaining-length
  varint both ways, UTF-8 validated on decode; QoS 2, `Receive Maximum` and shared
  subscriptions are deliberately absent), `web/advert_api.rs` (**three** tables
  behind one writer: the two identity toggles and `[position]` — `Target` is the
  enum (`McAdvertise`/`NodeInfo`/`Position`), so `min_interval`/`default_interval`/
  `label` carry each table's own floor and a position's floor names the stationary
  dedup tick rather than channel filler; `plan()` resolves a slot name once for
  preview and rewrite, `identity_view` is the bus-free shape the routes answer),
  `POST /api/advert` is not a table write at all: it parks a `Shared` request
  (`both`/`meshcore`/`meshtastic`, `bad_protocol` for `mc`/`mt`), and the engine's
  loop-top hook takes the next iteration — that is the whole "send one now" story,
  `replay.rs` resolves `path_hash="auto"` from an existing identity
  (read-only; `Run::set_own_path_hash`),
  `per_radio()` = one derived Config per radio: `[server] port + n`,
  `path-<radio>.json`), `engine.rs` (relay/monitor scan loop, handle_rx,
  companion-socket TX between dwells; `Stop` = the cooperative stop the loop
  reads at the top of each iteration, which is also what keeps the final
  `flush_state`; `relay_run_stop(…, Option<Link>, Stop)` is the fabric hook —
  `offer()` publishes ingress frames (via `ingress_frame()`, which
  replay also uses so both build the same offer), `queue_shifts()` drains
  bridge shifts into the local TxQueue *and pre-records them* so our own air
  copy dedups), `bridge.rs` (cross-radio policy: `Policy`/`Bridge`/`Ingress`/
  `Action` + the four guards — including `mt_require_channel`, the opt-out that
  lets a verbatim digipeat cross onto an egress armed with another channel — and
  the (packet, radio) shift ledger — pure, no
  I/O, unit-tested), `fabric.rs` (`Plan::build` egress table, `Link`/
  `IngressFrame`/`Shift` over `sync_channel` 256/64 with `try_send` + drop
  counters, `route()` = the whole decision path for tests, `start()`/
  `start_stop(…, Stop)` = N radio tasks + the bridge task; its tests run the
  whole fabric on two `rustmesh-sim` boards; `Replay` = that same `Plan`+`Bridge`
  driven offline by `replay.rs`, always dry), `server.rs` (newline-JSON companion
  socket on
  127.0.0.1 — `[server] port`; status/packets/nodes/send/shutdown; `rmesh ctl`
  client; status names its `radio`, carries bridge_offer/tx/drop, and answers the
  `identity` (`IdentityView`) and `mqtt` (`BusView`) blocks the engine and the
  publisher push into `Shared`; `ChannelCondition` (per slot, in `Shared`) is where
  the scan loop's `GetRssiInst` reads (fact 43) and heard-frame arrivals become the
  `NoiseRow` that `/api/noise` and the metrics `condition` block serve — the floor is
  a **median** over `NOISE_SAMPLE_CAP` samples so one frame's level cannot drag it,
  and `reads`/`rejected`/`away` are kept apart because "the opcode answered the wrong
  thing" and "the chip was not in RX so we did not ask" are different diagnoses),
  `replay.rs` (offline inject→expect: one `Session` = one run's decode state, and
  a `[[radios]]` config offers every frame to `fabric::Replay` too, printing
  `bridge would shift …` and a tally; it silences `[mc_relay]` for a bridged
  config because MeshCore crossing is `[bridge] mc_shift`'s decision there),
  `txtest.rs`.
- `Dockerfile` (3-stage: node builds `ui/dist` → cargo builds the daemon → a
  Debian-slim runtime with `libusb` and no toolchain; image `CMD` is
  `run /etc/rustrepeater/config.toml`; it takes `RR_BUILD_COMMIT`/`RR_BUILD_TAG`
  build args that stamp the build identity into the binary — `.dockerignore`
  keeps `.git` out of the context, so a container build passes the commit
  explicitly or `build.rs` warns and the dashboard answers `commit: null`),
  `docker-compose.yml` (two profiles: `radio`,
  which bind-mounts `./config` and grants the CH341 by device *type* —
  `device_cgroup_rules: ["c 189:* rmw"]` — not by host path, and `sim`, which needs
  no device access at all), `container/config.example.toml` +
  `container/config.sim.toml` (**seeds, `COPY`'d into the image** and copied out to
  `./config/config.toml` by the documented first-run step — `docker run --entrypoint
  cat`, not a `sed` rewrite; they are repo files rather than Dockerfile heredocs so
  `every_example_config_loads` parses and validates them,
  and that test refuses any seed containing a `psk`, a `token` line (kept as a guard
  after the bearer token's removal) or a cleartext `admin_password =`),
  `.env.example` (`RR_ADMIN_PASSWORD`, which both seeds name as
  `[web] admin_password_env`, is **not** enforced by compose — `${VAR:?…}`
  broke the other profile, so the refusal lives in the daemon, which is the thing that
  reads it), and
  `docs/containerization.md`. **The image is built and running** (2026-12-11 on):
  `docker build --platform linux/arm64` on this host (qemu-aarch64 in `binfmt_misc`;
  note `docker buildx build` fails here — it tries to pull a builder image and Docker
  Hub answers `toomanyrequests`). **The binfmt handlers do not survive a host reboot**
  (2026-12-14: `ls /proc/sys/fs/binfmt_misc/` was empty and every arm64 `RUN` died with
  `exec /bin/sh: exec format error` — while earlier layers stayed CACHED, which looks
  like a Dockerfile problem and is not); re-register first with
  `docker run --privileged --rm tonistiigi/binfmt --install arm64` (the image is local)
  and smoke-test with `docker run --rm --platform linux/arm64 debian:bookworm-slim uname -m`
  before building. Loaded on the bench host, where the container is
  `healthy` on `0.0.0.0:8081→8080` with the config mounted from the checkout's
  `config/` directory and `[state]`/identity keys in a named volume.
  The dev host's docker socket now grants this user access by **ACL** (`id -nG` still
  omits `docker`); the bench host's is still root-only, so load and recreate there are
  `ssh root@<bench-host>` work. **Today's build is what the bench runs** — 2026-12-21
   (late), the ACK/NAK + TRACE round, `4cd389e`: `rustrepeater:local` =
   `arm64-20261221m` on fadeface, built with `--build-arg RR_BUILD_COMMIT=4cd389e`, the
   deploy's proof being the running daemon's own answer (`commit: 4cd389e`,
   `commit_full: 4cd389e1082b…`) with the identity trio unchanged (`3f13b5` /
   `!698b5bcb` / `mc relay ENABLED … path_hash=3f13b5 … 1 forward target(s)`);
   `rustrepeater:prev` is the image it replaced. **The ACK is witnessed on air**, the
   witness this feature could not make alone: a traceroute from `05EF4E9D` addressed to
   `!698b5bcb` (`rx … to=698B5BCB id=09EB77A1 hop=6/7`, decoded `portnum=70 route via
   !5f5c82f3`) drew `trace reply -> 05EF4E9D request_id=09EB77A1` and
   `ack -> 05EF4E9D id=09EB77A1`, and both left the chip — two `on air … prio=Direct`
   frames half a second apart, `mode=0x20 irq=0x0001` each (fact 32's receipt). The peer
   then answered with `portnum=5 acknowledgement` rows, so the exchange closed.
   **`pi-directional` runs the same round from the registry**
   (`ghcr.io/dblaber/rustrepeater:latest`, pulled after CI published the mirrored
   `main`), relaying MeshCore floods with its own stamp (`mc fwd … stamp=d045c0` +
   `irq=0x0001`), and **both boxes now publish MeshCore to `mqtt.patinhas.da4.org`** —
   verified by subscribing: two client ids (`…-mc-554630` fadeface, `…-mc-0ae51d` pi) on
   `rustrepeater/meshcore/{status,rx}`. The pi's MeshCore silence was its own `[mqtt]
   url`, still the seed's `mqtt.example.net:1883` (a DNS sinkhole) while Meshtastic had a
   slice url of its own; the top-level table is what a session with no slice dials.
   `[relay] unicast_ack = true` is written on **both** boxes, and only after each proved
   its binary carries the field — `[relay]` is `#[serde(deny_unknown_fields)]`, so the
   key entering the file before the build that understands it is an outage discovered by
   the operator. The check that asks the real question greps the field name out of the
   image's own binary, not a guess from the tag. **The published image now names its
   commit** (`3f36cf4`): CI passed no `--build-arg`, `.dockerignore` keeps `.git` out,
   and a pulled image answered `commit: null` — the reader of a registry image is exactly
   the person who cannot see the repository. `Dockerfile.riscv64` had no `RR_BUILD` block
   at all, so the arg would have been dropped on the cross-built architecture; the smoke
   step now greps the short commit out of the installed binary. The record before that,
   the on-demand zero-hop advert round `0a58684`: `rustrepeater:local` =
   `arm64-20261221k` (dev-host image `e38207eaa137`, fadeface `c44ded38458b`), built
   with `--build-arg RR_BUILD_COMMIT=0a58684` and no tag arg; the deploy's proof is the
   running daemon's own answer over the companion socket (`commit: 0a58684`), the
   served bundle `assets/index-B73X2WV3.js` carrying the string `Send 0-Hop Advert`,
   the identity trio in the banner unchanged (`[mc_advertise] node 3f13b5 …`,
   `[nodeinfo] !698b5bcb …`, `mc relay ENABLED … path_hash=3f13b5 … 1 forward
   target(s)`), `rustrepeater:prev` = the image it replaced (one retag to roll back),
   and one real zero-hop advert on air (`mc advert local on demand 3f13b5 …
   mode=0x20 irq=0x0001`, fact 32's receipt) while `identity.mc_advertise.next_epoch`
   came back as exactly one flood interval past the **flood** send that followed it —
   the on-air half of "a local advert does not move the schedule". **`pi-directional`
   was already on the new image before this session's `docker pull` found anything to
   do** (`ghcr.io/dblaber/rustrepeater:latest` → index `3f178c0165ad`, container
   started 18:55:37Z, same bundle hash as fadeface), and no timer, unit or cron on that
   box names the updater — so `docker ps` there, not an assumption, before blaming a
   skipped deploy step. Its banner trio is `d045c0` / `!5f5c82f3` / `mc relay ENABLED
   … path_hash=d045c0 … 1 forward target(s)` and its own zero-hop advert aired
   (`mc advert local on demand d045c0 … irq=0x0001`). The previous record, the MeshCore
   unicast-responder round `072a6e7` (2026-12-20 evening):
   `rustrepeater:local` =
   `arm64-20261220i` (dev-host image `ff030fb9f0ad`, fadeface `7a160d9fe8d4` — the
   ids differ per host, see below), built with `--build-arg RR_BUILD_COMMIT=072a6e7`
   and no tag arg (the commit is untagged); the deploy's proof is the running
   daemon's own answer over the companion socket (`commit: 072a6e7`), the
   container `healthy` after `--force-recreate`, the API `401`-gated, and live
   Meshtastic traffic heard/decoded/deduped within a minute of start. No UI
   change this round, so no bundle-hash check. `rustrepeater:prev` =
   `arm64-20261220h` (`8486621`), so a rollback is one retag.
   **The operator reconfigured the deployed bench at 19:33:30Z — eight seconds
   before that recreate**: the legacy `[mc_advertise]` is off (its comment says
   "interim fadeface bring-up"), the armed MeshCore identity is the
   `[[identities]]` row `mc_advertise-2` = node `788344` "corruptedstack rr
   fadeface" on slot `meshcore-2`, `nodeinfo-1` is enabled but dormant (no slot
   carries it), and **`[mc_relay] enabled = false`**. Two consequences: the
   unicast responder — which rides the `monitor || !mc_relay.enabled` gate and
   `the_relay_gate_silences_the_responder` pins — and all MeshCore forwarding
   are **silent until the operator flips the relay toggle on `/config`** (one
   click, self-applying); and the identity trio the banner check below quotes
   (`0225c4` / `!9d211c4e` / relay ENABLED) is **stale by operator choice** —
   future deploys verify against the trio *now* deployed
   (`[mc_advertise] node 788344 … slot "meshcore-2"` / nodeinfo dormant / relay
   disabled), the rule's point being unchanged: an image must not move the
   identity the run originates as.
   **The dev host's CH341 is absent** (2026-12-20 ~19:45Z: `lsusb` shows no
   `1a86:5512` anywhere, and the local bench daemon will not start —
   `Error: opening CH341` is fatal at startup, and fact 48's reconnect loop is
   for a run that already opened). Per fact 26 that is the cable/power/wiring,
   not software; the last local run's log (`/tmp/ui/hw.log`) was written 11:48.
   Until the adapter is back, the fadeface container is the only bench.
   The deploy before that (the spidev + dashboard-fixes round, `8486621`, same
   day) was:
   `rustrepeater:local` =
   `arm64-20261220h`, built with `--build-arg RR_BUILD_COMMIT/RR_BUILD_TAG` —
   the deploy's proof is the running daemon's own answer (`commit: 8486621`,
   read from both the companion socket and the HTTP JSON index), the served
   bundle carrying the round's new strings ("Assign identities to slots",
   "Send Broadcast Now", "enter a broker password"), the container `healthy`
   after `--force-recreate`, and the identity trio unchanged in the startup
   banner; the bench checkout was fast-forwarded `a181fee` → `8486621` in the
   same step. What it carried, in order: the create-identity focus fix
   (`4066aed`), the "Send Broadcast Now" rename (`dbf8694`), the MQTT round
   (`a30f1d8`: per-protocol fields seeded from the file's own values, the
   shared-broker concept gone, the broker password an inline field whose typing
   alone enables Save, the `not_loopback` refusal removed), the wizard's
   identity→slot→association flow (`fb9c282`), and the spidev round (`8486621`).
   `rustrepeater:prev` =
   `arm64-20261220e` (`67c9d07`, the build-identity round: its own `prev` was
   `arm64-20261220c`, `8746b0d`), so a rollback is one retag.
   **The served-vs-local
   bundle hash check is only valid against the tree the image was built
   from**: the served `index-cNAdak2s.js` was byte-identical to the local
   `ui/dist` at image time, and parallel ui commits landed on main afterwards
   and moved the local hash — a mismatch after that is the tree moving, not a
   bad deploy. The round before that (the most-failed-sources round, `a181fee`) had
   `rustrepeater:local` =
   `arm64-20261220b` = image `edd9780857ff` on the dev host; the served bundle is
   `index-DyLrBxTd.js` + `index-Bs5dm2HD.css`, sha256-identical to the local
   `ui/dist` — both hashes moved because the round added the tally panel and
   its styles. Note `docker save | docker load`
   gives a different id on each host, so an id never proves a deploy landed. The
   previous run is `rustrepeater:prev` = `arm64-20261220a` (the LoRa PHY failure
   viewer round, `6b35dc4dd27c` on the dev host), with `arm64-20261219c`
   (the one-vocabulary terminology sweep, `3df63328442a`), `arm64-20261219b`,
   `arm64-20261219a` behind it, and then
   `arm64-20261213f` (the rust-palettes round, `5e1728dffc1e` dev /
   `24153024d3da` <bench-host>), with `arm64-20261213e` (the one-identity-per-slot +
   dry-run-Preview round, `67d807513e29` dev), with
   `arm64-20261213d` (the slot-identity +
   Packets/Raw-log round), with `arm64-20261213c` (the generator / one-Live-screen
   round), `arm64-20261213b` (the identity-add fix: adding an entity is additive,
   so it cannot take the run's identity), `arm64-20261213a` (named identity
   entities and the slot picker) and `arm64-20261212g` (slot-owned kinds) behind
   it. A merged change is a *running* change
   until something older replaces it — check `docker ps` before blaming a restart
   step that was skipped. Standing facts re-verified by the `h` recreate: the
   USB grant (`/dev/bus/usb/006/002`, `rwm` — the round added
   `docker-compose.spi.yml` but left the radio service's grant alone), the API
   still answering `401` with the Basic scheme unauthenticated, and the startup
   banner reading the identity trio unchanged (`[mc_advertise] node 0225c4 …`,
   `[nodeinfo] !9d211c4e …`, `mc relay ENABLED … path_hash=0225c4 (our identity)`
   — the keys live in the named volume, so a recreate cannot move them). The
   `a181fee` deploy had proved itself the same way — served bundle
   byte-identical to the local `ui/dist` at image time, `/openapi.json` listing
   `/api/phy/failures` with `sources`/`unsourced`/`sources_note` and the
   `PhySourceTally` schema — its ring tally graded offline at 735 daemon tests
   and 22 CDP checks on a sim run at 1440/390/320 px.
  **A deploy of an identity change is verified by the startup
  banner, not just the bundle**: `[mc_advertise] node <id> …` / `[nodeinfo]
  !<id> …` / `mc relay ENABLED … path_hash=<id> (our identity)` must read
  exactly as they did before, because that trio is what the entity ordering
  decides — an image that renumbered the run or moved the stamp would still serve
  a byte-identical dashboard. Still unrun: the `sim` profile, an amd64 image,
  `rustmesh-spidev` nodes in a container, and a fabric in a container.
- `crates/rustmesh-cli/src/` — one-shot CLI ("runs and dies"), symmetric per
  airframe: `mt-send` (alias `send`) and `mc-send` for TX, `mt-listen`
  (alias `listen`) and `mc-listen` for RX (`listen --protocol mt|mc` is the
  generic form), plus `ctl` for the daemon companion socket (`status`,
  `packets --n`, `nodes --n`, `send [--protocol]`, `shutdown`). `args.rs` holds
  the tiny flag parser
  and `args::Proto` — the two live-confirmed presets (MT 906.875/SF11/250/
  0x24B4, MC standard 910.525/SF7/62/0x1424 with the preamble derived from
  the SF) that every `--freq/--sf/--bw/--cr/
  --preamble/--sync-word/--ldro/--usb` flag can override. Repeatable
  multi-slot listening is still the daemon's job.
- `crates/rustmesh-spike/src/main.rs` — the lab notebook. `main()` runs the
  full bring-up in the *verified order*; the other flags are diagnostics
  (`--cad` = Phase-2 CAD feasibility, see fact 13). When you learn
  something new about the chip, add a probe here first.

## Pin map (MeshToad V3, `ch341-usb-sx1262`)

GPIO0 CS (toggle per command!) · GPIO1 RXEN (FEM RX-en: low in TX) · GPIO2 NRST · GPIO3 SCK · GPIO4 BUSY ·
GPIO5 MOSI · GPIO6 DIO1/IRQ (input) · GPIO7 MISO. DIO2 drives the RF
switch; DIO3 powers the TCXO at 1.8 V. The board's own reference settings
are the `radio-settings.json` in an `openhop_repeater` checkout.

## Reference material

- Run `./scripts/get-references.sh` after a fresh clone/boot: it restores
  everything under `references/` (gitignored): the three GPL mesh repos
  (pinned SHAs) **and** the openhop venv (`references/ohvenv`, MIT
  `openhop-core==1.1.3` from PyPI + pyusb). Nothing in `/tmp` is trusted
    to survive anymore.
- `tools/openhop-lab/` (committed): scripts that drive the same board via
  openhop's own driver — the byte-level ground truth for SX1262 sequences
  when `rspike` behavior is in question (`oh_trace.py` logs every SPI
  byte). Ideas only, and cited: the project is GPL-3.0-or-later, so GPL code
  *could* be taken, and nothing has been — the discipline is to read a reference
  for behaviour, re-implement it, and cite it in docs/protocol-adherence.md.
- Sibling projects checked out **beside** this repo (authoritative
  references, not vendored): `../corruptedmesh` (yaymesh client + meshmonitor
  gateway-side decrypt/decode reference) and
  `../ramble` (Kotlin Multiplatform Meshtastic+MeshCore
  chat client, hand-in-hand with yaymesh — client-side framing/handshake
  ideas for both protocols). Ideas only; mind licenses. Every project this
  repo drew on, with its licence, is listed in
  [`docs/third-party-licenses.md`](docs/third-party-licenses.md).
- `docs/low-level-radio.md` (committed): the long-form hardware behaviour
  document — CH341 transport rules, proven bring-up/RX/TX byte sequences,
  SetModulation/SetPacket/sync encodings, register errata, failure→cause
  table. Read it before touching `rustmesh-ch341`/`rustmesh-sx1262`/`rustmesh-radio`; update
  it when you learn something new (probe it in `rspike` first).
- `docs/protocol-adherence.md` (committed, 2026-12-06, statuses updated
  2026-12-21): the audit of our Meshtastic and MeshCore codecs against
  `references/firmware` and `references/meshcore`, cited line-by-line to those
  checkouts. Every one of its 32 gaps carries a **Status** column: **30 landed,
  1 kept deliberate (21), 1 open (23, the multipart-ACK dedup key)**, with the
  commit named for each landed one. P0, P1 and the whole relay-policy block are
  closed. Read it before
  changing a codec constant, a relay gate, or a TX frame size — and note its
  *Verified correct* list, which is the part that saves re-auditing. What is
  left is the multipart-ACK dedup key (23), a 10-minute cosmetic difference.
  Three landed gaps have
  a *half*-grade un-run and say so in the row (4's and 15's sim shapes, 3's live
  witness) — do not claim those proven. It also corrects three claims our own
  comments made about upstream (no PKCS#7 in firmware's CTR path; firmware's
  default signature policy is COMPATIBLE, not STRICT; the TRACE hash gap is a
  false dupe, not a false recompute) — all three now applied in the code, and a
  fourth, the audit's own gap-5 clause, which read firmware's RX-edge
  `hop_start == 0` nulling as a TX stamp rule.
- `docs/ui-audit.md` (committed, 2026-12-09): the full UI/wording audit — every
  user-facing string in `ui/src/` inventoried, all 11 routes rendered at
  1440×900 and 390×844, two confirmed render bugs (null companion port,
  unrounded CAD preamble float) and the sweep's copy rules: one sentence per
  element, nulls as chips not sentences, no footer reader-notes, each rule
  stated once per page, zero-collapsed captions. Read its *What works well*
  before trimming anything — the verbatim-refusal and null-honesty invariants
  there must not be weakened.
- `tools/mc-advert-oracle/` (committed, our own C): compiles the ed25519 from
  `references/meshcore/lib/ed25519` at build time (nothing vendored) and asks the
  question our Rust tests cannot — does *MeshCore's* verifier accept the advert
  *our* signer produces? `./tools/mc-advert-oracle/check.sh` grades three vectors
  (ours, a live capture, a tampered copy). Same pattern as `tools/openhop-lab/`.
- `tools/mc-ecdh-oracle/` (committed, our own C): the same pattern for the
  unicast shared secret — compiles `lib/ed25519`'s `keypair.c` +
  `key_exchange.c` (the arithmetic `Identity::calcSharedSecret` runs) and prints
  the pub/secret pair for a seed + peer. `./tools/mc-ecdh-oracle/check.sh` grades
  the four vectors `rustmesh-meshcore`'s `shared_secret_matches_the_firmware_
  vectors` test pins (two nodes, a self-pair, firmware's test-client key, a
  sign-bit peer) plus the symmetry, so `Keys::shared_secret` is checked against
  the C it claims to reproduce — not against itself.
- `docs/meshtoad/` (committed): MeshToad schematic PDF/txt + bbox.

## Workflow rules

- **Use the `todowrite` tool for session task tracking (operator instruction,
  2026-12-11).** For any task with three or more distinct steps, create the
  list with `todowrite` before starting and send the full list on every call.
  Mark an item `in_progress` when its work starts and `completed` the moment
  it is verified, not in a batch at the end. This is the session-visible
  working plan; the project's own `docs/TODO.md` stays the durable repo
  record, and `todowrite` never replaces it. `todowrite` is enabled by
  `experimental.todo: true` (or `OPENCODE_FLAGS=todo`) in the OpenCode config.
- Commit small, push after every verified milestone — the user asked for
  regular pushes. **The gitea remote is retired (2026-12-23, operator
  instruction); work happens on gitlab/github branches.** The remotes are
  `gitlab` (SSH, the primary — `git@gitlab.com:corruptedstack/rustrepeater.git`;
  the project moved from the personal `dblaber` namespace to the
  `corruptedstack` group on 2026-12-23, and the old URLs redirect) and
  `github` (https, authenticated via `gh auth setup-git` — the mirror stays
  `dblaber/rustrepeater`); a feature branch's review is a merge request on
  gitlab.com, pushed directly from its own checkout.
- **GitLab is the golden source; GitHub mirrors it (2026-12-23).** Both
  repositories are real working checkouts — `~/Projects/rustmesh` and
  `~/Projects/rustrepeater-gitlab` — edited and pushed directly. There is no
  generator and no dev workspace above them: the former
  `tools/make-{libs,app}-tree.py`, `tools/sync-{public,branch}.sh` and
  `tools/release.sh` are retired. Work happens on branches of the two repos;
  a merge request on gitlab.com is the review, and the GitHub mirror (push
  mirroring from GitLab) follows on its own — never push to GitHub directly.
- **Releases are cut by hand on GitLab, under the operator's certification**:
  bump `[workspace.package] version` (and `ui/package.json` for the daemon),
  re-pin the daemon's library dependencies from `main` to the new `vX.Y.Z`
  tag, write `docs/releases/vX.Y.Z.md`, push, then tag both repos
  (lightweight tags) and push the tags. The GitLab tag pipeline creates the
  GitLab release page from the notes file; the GitHub release page is created
  with `gh api` from the same file once the mirror carries the tag. `:latest`
  on ghcr is a release tag and nothing else populates it; `:master` is the
  rolling dev build (every push to main). Full recipe: `docs/publishing.md`.
- **After every verified featureset, restart the bench daemon so the operator
  sees the change**: kill every running `rustrepeater`/`rr-daemon` instance
  (`pkill -f rustrepeater`), rebuild release (`cargo build --release -p
  rr-daemon`), and relaunch with `setsid nohup ./target/release/rustrepeater
  run config/bench-hw.toml` (bind is `0.0.0.0:8099`; log `/tmp/ui/hw.log`).
  The running daemon is the *old* binary until it is restarted — a feature that
  is merged but not running reads as "the change did not land". If the operator
  needs a password, set a fresh one with
  `./target/release/rustrepeater passwd config/bench-hw.toml --password <pw>`
  (the old Argon2 hash is not invertible; restart again to apply it) and tell
  the operator the new one.
- **The sidebar is not a control panel.** It carries exactly three things: the
  nav, the run card (mode badge + the mode switch) and the live metrics strip,
  plus the browser facts that end with the session — the **Auto/Dark/Light**
  theme picker and **Logout** in the foot — and the one server fact the foot
  also carries: the daemon's **version/build line** (`.version`, assembled by
  `format.ts::buildLine` from the stream's `hello`, so it refreshes on every
  reconnect — which is when a config write's exec has put a new build on the
  other end; the More sheet's foot is the phone's copy).
  Destructive run actions (Stop daemon) belong to the pages that own a run —
  Overview and Config — behind `RunControls destructive`, and a browser
  credential belongs where a session ends (the foot's **Logout**), not in
  constant chrome. The run card prints **no explanatory sentence**: the badge
  says `RELAYING` / `MONITORING` / `SCANNING` and the tooltip carries the clause.
  The live strip hides under 1200 px — every number it prints is on `/metrics`.
- Keep `cargo fmt --all` + `cargo clippy --workspace` warning-free. The whole
  list CI runs is `sh tools/ci.sh` (dashboard, fmt, clippy `--all-targets -D
  warnings`, test, doc with `RUSTDOCFLAGS=-D warnings`), and it is the same file
  both published pipelines call — do not add a step to a CI YAML instead of
  adding it there. `cargo doc` runs twice inside it, with and without default
  features: a doc link to something the non-default build does not have
  (`mt_presets`, behind `meshtastic`) is fine in one and a broken link in the
  other, and the published documentation is built from both.
- Two repositories are published from this one tree, `rustmesh` (permissive) and
  `rustrepeater` (GPL), generated by `tools/make-libs-tree.py` /
  `tools/make-app-tree.py` and never hand-maintained. `docs/publishing.md` is the
  record: GitLab primary, GitHub mirror, forced order (push and tag A, *then*
  generate B so its `Cargo.lock` resolves), one initial commit, and never
  `--mirror` / `--all` to a public remote, because the pre-split history is in
  this clone's object store. A correction **after** the first push is a further
  commit on `main`, never a force-push: `main` is protected against forced pushes
  on gitlab.com and a maintainer cannot lift that for its own branch. The recipe
  (clone the published branch over https, `rsync` a freshly generated tree over
  it, read `git diff --cached --stat`, push over the **ssh** URL) is in
  `docs/publishing.md`. Moving A's `v0.1.0` tag means **regenerating B**, because
  its `Cargo.lock` pins the tag's commit — never hand-edit that lock.
- Never gate a commit on `cargo test --workspace | tail` (or `| grep`): a pipeline
  reports the *last* command's status, so a compile error passes the `&&` and lands
  on origin — this happened with `f49d48e`. Use `cargo test --workspace 2>&1 | tail`
  only to read output, and check `${pipestatus[1]}`, or run it unpiped first.
- `rspike` prints `[PASS]`/`[FAIL]` steps; a change to driver code is
  only real when the full probe still prints 6× `[PASS]` on hardware.
- Update PLAN.md (and this file) whenever a hardware assumption changes.
- The user's client sometimes re-sends stale messages in a loop; do not
  redo finished work when that happens — continue the current phase.
