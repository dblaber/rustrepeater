# rustrepeater HTTP + websocket API

Phase 4's backend: the same views `rmesh ctl` reads over the companion socket,
plus a live stream, a config surface, and a machine-readable contract.

* **Off unless you ask.** No `[web] listen`, no server. The dashboard is served
  from the same bind, when the binary carries it (see *The dashboard*). Route
  docs: `GET /openapi.json`.
* **The scan loop owns the radio.** No handler touches the chip. Reads come from
  the engine's published views; the three writes (`send`, `shutdown`,
  `restart`) park a
  request the loop picks up between dwells. A config write is the same shape: it
  writes the file **and** parks the reload that arms it, so the change lands
  without a second click — but it still never pretends to retune a live run from
  the request that posted it. See *Write, and it applies itself*.
* **Secrets never leave.** `GET /api/config` serves the file with every
  `*psk*`/`*secret*`/`token`/`password`-shaped value replaced by
  `{"redacted": true, "len": n}` and lists the paths it hid. No endpoint serves a
  key value in any encoding, including the one that writes a new one: see
  *Channel keys* below. The dashboard that holds a credential carries a
  `Content-Security-Policy` (`script-src 'self'`, no inline script,
  `frame-ancestors 'none'`), so the page that can reach the API cannot be turned
  into someone else's page.
* **One set of views, three readers.** The companion socket, this API and the MQTT
  publisher (`docs/mqtt.md`) all read the same `server::Shared`, and none of them
  owns it or feeds it. So a counter `rmesh ctl status` prints is the counter
  `/api/status` prints is the counter `<root>/status` publishes — with one
  deliberate exception, stated in that document: the identity key's *path* is
  served here and kept off the bus.

## Enabling it

```toml
[web]
listen = "127.0.0.1:8080"        # absent → no API
admin_password_hash = "argon2id$v=19$m=19456,t=2,p=1$…"   # the only credential
# admin_password = "…"           # cleartext: works, warned about, mode → 0600
# admin_password_env = "RR_ADMIN_PASSWORD"                # for containers
live_capacity = 512              # how far a slow websocket may fall behind
key_edits = "loopback"           # who may write a channel key: loopback | any
```

A loopback `listen` is for local use. For a dashboard on another machine, bind
`0.0.0.0` and browse the host's LAN address, such as `http://<pi-ip>:8080`.
Docker's host publishing is separate (`RR_WEB_BIND`); use a credential and a
trusted network or HTTPS for a non-loopback bind. The daemon warns when a
non-loopback listener has no credential.

There is one credential and three ways to spell it. `[web] token` and
`[web] token_env` — the bearer token this table also carried — are **removed**:
`Web` is `#[serde(deny_unknown_fields)]`, so a file that still says
`token_env = "RR_WEB_TOKEN"` is a startup error that names the keys it does
accept (`listen`, `admin_password_hash`, `admin_password_env`, `admin_password`,
`live_capacity`, `key_edits`) rather than a silently ignored line. The reason is
one login field and one way to be turned away: the token was a second door onto
the same rooms, and a script loses nothing by typing `curl -u admin:…` where it
typed `curl -H "Authorization: Bearer …"`.

`key_edits` is the one scope switch on the key endpoint. The default,
`"loopback"`, accepts a key write only from a peer on loopback — over a LAN that
means an SSH forward (`ssh -L 8080:127.0.0.1:8080 bench`), because a credential
authenticates but does not encrypt, and a key typed into a browser is readable by
anything on a cleartext path. `"any"` accepts network peers instead; it requires
a credential (validate refuses it without one, never falls back) and prints a
warning line at startup.

A `listen` outside loopback with **no** credential at all is allowed and warned
about. It used to be a `validate` refusal, and the reversal is deliberate: a
password over cleartext is not encryption, so a credential on a LAN bind was
never real protection — it was a ceremony that produced a log line saying the
radio was protected. The warning (`Web::open_api_note`) says what is actually
true (any host that can reach the port can read the config and ask for a
transmit) and what fixes it (bind loopback, or forward over SSH, or set a
password from the dashboard's first-run step).

A `[[radios]]` fabric serves one API per radio at `listen` + i, exactly like
`[server] port + i`, so `curl` can tell the radios apart instead of racing them.

```sh
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.web.toml
curl -s localhost:8080/api/status | jq
```

## Authentication

One credential opens the API: the **admin password** (`[web] admin_password_hash`,
`[web] admin_password`, `[web] admin_password_env`), offered as **HTTP Basic**
with the user `admin` (or an empty user). There is no second door any more. The
bearer token (`[web] token` / `token_env`, `Authorization: Bearer …`) is
**removed**, and the removal is the whole design argument: it bought a second way
to be turned away that the dashboard could not put in one login field, and a
machine client was never stuck without it — `curl -u admin:…` is the same length
as `curl -H "Authorization: Bearer …"`. A stale `Authorization: Bearer …` header
is therefore **not a credential**: it is a scheme this listener does not hold, so
the request reads as "has not offered the password" and answers `401` naming
Basic, not as a wrong secret.

The password is the one meant for a person, so it is the one the dashboard puts
first. Its Argon2id hash goes in the file, never the password;
`rustrepeater passwd <config.toml>` computes the hash (it prompts twice with the
input hidden, reads a pipe as-is, or takes `--password` — visible in `ps`, so prefer
the prompt or a pipe on a shared machine) and writes it as `admin_password_hash`,
replacing a cleartext `admin_password` if the file had one. The file keeps its own
bytes everywhere else. Given no config at all the command prints the hash and the
`[web]` stanza to paste instead of writing anything. A cleartext `[web]
admin_password` is accepted so an operator can start with a password and no
ceremony, and every run that starts with one says so and what to
run instead — and loading such a file tightens its mode to `0600`, which a hash in
the file does not need. Precedence is **hash, then env, then file**
(`Web::resolve_admin_secret`), and a file that holds both a hash and a cleartext
password is refused at startup rather than guessing which the operator meant.

Both comparisons are constant-time. Argon2 verification costs ~50 ms, so a
verified credential is **cached for 15 minutes** (at most 16 of them): HTTP Basic
rides every request, and a dashboard that polls every 2 s would otherwise burn a
core on an SBC hashing the same password. A failure is never cached. There is
nothing else to invalidate by hand, because there is exactly one way to change the
credential: `POST /api/config/password`, which swaps the running listener's
verifier for a fresh one — the cache lives inside the verifier it replaces, so the
old password stops being believed in the same assignment that writes the file
(`Api::set_admin`). Editing the file by hand and restarting works too, which is how
every other config change here works.

**A refusal never challenges.** `401` carries **no** `WWW-Authenticate` header,
on purpose (fact 47): a `Basic` challenge makes the browser open its own credentials dialog
on top of this dashboard's sign-in page, so the operator was asked for the same
password twice — and the browser's half caches a credential the page cannot
clear. The schemes this listener accepts are named instead in the
`x-auth-methods` header — `Basic`, and nothing else — and in the body's
`auth_methods` array, which is what a
script reads; `/openapi.json` declares the same list. A client that wants to
present Basic simply does, and the daemon accepts what it offers.

**A query credential is for the websocket handshake only.** A handshake cannot
set a header, so `?auth=<base64 user:password>` is accepted — but
only on a request that asks to `Upgrade: websocket`. A URL ends up in proxy
access logs and browser history; that is the reason the query form is limited to
the one request type that has no alternative, not a convenience. There is no
`?token=` any more: the one query parameter this API reads is `auth`, and it
carries the same Basic blob the header does.

A listener with **no** credential answers every request and ignores any offered.
Refusing a wrong password there would claim an authentication the daemon never
performed; it says once, at startup, that the API is open.

`GET /` and `GET /openapi.json` are public: the contract contains no
secrets and a client needs it to learn that auth is required. (An unknown
extensionless path also falls through to `index.html`, which is how the dashboard can
render its own gate at any URL — but there is no `/docs` route.) `/openapi.json`
declares `basicAuth` or nothing — **only what this listener can
actually check**, so a document that advertises password auth cannot come from a
run with no password. `bearerAuth` is gone from the document along with the
scheme, which is what stops a generated client offering a header that can only
ever be refused.

```sh
cargo run -p rr-daemon -- passwd crates/rr-daemon/examples/config.web.toml   # writes the hash
curl -s -u admin:secret localhost:8080/api/status                    # HTTP Basic
curl -s -u :secret localhost:8080/api/status                          # empty user is the same account
curl -s "localhost:8080/api/events?auth=$(printf 'admin:secret' | base64)&since=0&n=1" \
     -H 'connection: upgrade' -H 'upgrade: websocket'                # ws-style
# A listener that holds no credential answers 200 and ignores what it is offered;
# this is what a listener that holds one answers to a request with none — a 401
# that names its schemes and sends no `WWW-Authenticate`, so no browser prompts:
curl -s -D - -o /dev/null localhost:8080/api/status | grep -iE '^HTTP|auth'
```

## Read endpoints

| Route | What it answers |
| --- | --- |
| `GET /` | the dashboard, when the client accepts HTML; otherwise name, version, build (`commit` — short hash, `commit_full` — the full recorded hash, `tag`, `built_epoch` — Unix time the build script ran, `libs` — `{name, version, source, tag, commit, commit_full}`), radio, `mode`, route list |
| `GET /api/status` | version, build (`commit` — the short hash of the commit this binary was built from, `commit_full` — the full recorded hash when the build knew one, `tag` — the release tag when that commit is tagged, `built_epoch` — Unix time the build script ran, `libs` — the rustmesh family `{name, version, source, tag, commit, commit_full}`, `source` being `git` for the published dependency or `workspace` for this repository's path dependencies; every `null` is unknown or not a release, never a guess), radio, `monitor`, `config` (`{path, pending}` — the file this process arms and whether that file has moved since), `now`, `identity` (who this radio transmits as), `radio_link` (the transport's own state: `up` or `lost`, why, and what the loop is doing about it), `mqtt` (**per airframe**: `{meshtastic, meshcore}`, what each session's publisher says about its own connection), `events` (the cursor) and `events_this_run` (what this process logged), per-slot counters + signal, duty used/budget |
| `GET /api/packets?n=&kind=&since=` | the event ring: newest-first, or by cursor |
| `GET /api/nodes?n=&direct_only=` | every node this run knows, newest-first: the name and kind its own frames carried, whether we hear it direct or through a relay, its position where it published one, and the relay bytes heard on the air with what they resolve to |
| `GET /api/config` | the config file, redacted, plus `matches_running` |
| `GET /api/config/effective` | what the config *derives to*: dwell, preamble, sync word, coverage, CAD plan, duty, channel hashes |
| `GET /api/config/slots` | the scan plan as editable slot drafts, each with what it derives to |
| `GET /api/config/presets` | the curated radio presets a slot can start from, both airframes |
| `GET /api/snoop?n=&since=&protocol=&kind=&packet=&decoded=` | every frame the receiver heard, as fields: source, channel, packet label, a non-binary preview, and plaintext where a key opened it |
| `GET /api/snoop/packet/<seq>` (or `…/packet/latest`) | one heard frame unpacked as far as its bytes allow — the packet viewer's data; never decrypts, never touches the radio |
| `GET /api/phy/failures?n=&kind=` | recent LoRa CRC/header failures, newest first, with captured FIFO bytes and best-effort framing — a separate diagnostic ring, never the decoded snoop feed |
| `GET /api/metrics?minutes=` | the engine's counters in one-minute buckets, plus the per-slot signal view and the `condition` block |
| `GET /api/noise[?window_s=]` | the receiver's *own* background floor per slot (`GetRssiInst`), the gaps between frames it watched, and channel-occupancy estimates |
| `GET /api/scan` | the receive-only survey run's table: one row per frequency/SF/bandwidth/protocol combination visited, with visit, hit and decode-outcome counts — zero CAD detections means only that this run found none, never proof the frequency is empty |
| `POST /api/scan/start` | stop relaying and walk the `[survey]` grid for a bounded window (writes the default grid if the file has none; the run returns to the mode it stopped) |
| `POST /api/scan/stop` | close the scan window now; relaying resumes |
| `GET /api/spectrum` | the RX-only analyzer's plan, current partial snapshot, bounded completed sweeps, cursor and process instance |
| `GET /api/spectrum/events` | live completed RSSI/CAD/experimental records plus marked partial RSSI/CAD snapshots |
| `POST /api/spectrum/start` / `POST /api/spectrum/stop` | park the RX-only analyzer mode switch and its resume; `start` accepts `method` = `rssi`, `cad`, `both`, or `spectral-scan` as a one-run override without a config write (an empty body uses the configured method) |

The analyzer's measurement and configuration contract is in
[`spectrum-analyzer.md`](spectrum-analyzer.md).

`/api/status` is byte-for-byte the companion socket's `status` reply — both call
`server::dispatch`, so `rmesh ctl status` and the API cannot drift apart.

Its `config` block is what makes a pending change visible from outside the page
that made it: `path` is the file the run was started from (absent for a run with
no file, which is why `pending` is `null` there rather than `false`) and
`pending` compares the file's current bytes with the ones this process armed
from. `true` is the fact a page can act on — the dashboard offers **Restart to
apply** whenever it sees one, including after a write made by `rmesh`, another
browser tab, or a hand edit. `null` means *unknown*, never *up to date*.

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

**`events` and `events_this_run` are two different numbers, and only one of them
describes the run you are looking at.** `events` *is* the cursor: the highest
`seq` ever issued, which by design does not restart, because a client polling
`?since=` across a restart would otherwise silently re-read or skip rows.
`events_this_run` is that cursor minus the value a restored `[state]` tail
carried in, so it is 0 at the start of a run that loaded a state file and counts
only this process's lines. Any sentence that says "this run" must use the second:
a bench whose overview card printed `events` claimed **54 182 events captured
this run** while the same run had heard 977 frames — 51 900 of those lines
belonged to every earlier run whose tail `[state]` handed forward.

### Hearing vs. transmitting — the relay funnel

`GET /api/status`'s counters answer four different questions, and adding two of
them does not give the third. The rule is that **a duplicate does not merely fail
to add a transmit — under `role = client` it removes one that was already
queued** (firmware's `perhapsCancelDupe`, `fw:src/mesh/FloodingRouter.cpp:52-58`),
so a reader who knows `rx` and `dup` still cannot predict `relayed`.

| field | what it counted |
| --- | --- |
| `rx` | every frame the PHY delivered that parsed — including copies this node must not repeat, and copies of frames it already repeated |
| `crc_err` | total LoRa PHY failures (CRC or header): heard, occupied the air, never parsed. The historical name is retained; `frames == rx + crc_err` |
| `hdr_err` | the header-only subset of `crc_err` (`HEADER_ERROR` without `CRC_ERROR`); `crc_err - hdr_err` is the CRC/combined population |
| `skip` | parsed, and firmware's rules said not ours to repeat: `hop_limit == 0`, `id == 0`, our own frame, a directed relay request naming a different next hop |
| `dup` | parsed and relay-worthy, but this packet id was already seen |
| `relay_cancelled` | a duplicate that found our copy **waiting in the TX queue** and took it back out. The term `relayed` alone cannot explain |
| `relayed` | frames this radio put on air (fact 32's receipt: standby before SetTx, TxDone after) |
| `tx_err` / `budget_drops` | an attempt that failed, and one the duty budget blocked |

So the reconciliation is `relayed + relay_cancelled ≈ relays decided`, and
`rx − skip − dup` is only the *first* copy of each packet — which is why a healthy
single-radio repeater on a busy air sees `rx` outrun `relayed` by a wide margin.
The bench's own captured tail: **37 hearings → 19 distinct packets → 17 relays
queued → 13 on air**, with 8 of those hearings duplicates (4 of them cancelling a
queued relay) and the rest `skip`ped or re-hearings of a packet still waiting.
Before `relay_cancelled` existed, the difference between 17 and 13 was countable
nowhere.

A repeater with `role = router` keeps every pending relay and so reports
`relay_cancelled: 0` forever — that field is a role fact, not a health fact.

### Retries and overhear stand-ins — attempts, never deliveries

The `[retry]` table is opt-in (`mode = "off"` is the default; the empty table
adds nothing to the air) and is documented in `crates/rr-daemon/src/retry.rs`.
Two counter families ride `/api/status` beside the relay funnel, and every
field is an **attempt**, never a receipt — an echo proves a neighbour has the
packet, and running out of attempts proves only that no echo was heard:

| field | what it counts |
| --- | --- |
| `retry_queued` | retry copies queued after a first relay was sent |
| `retry_sent` | retries that came back off the air as a `tx`-kind receipt |
| `retry_cancelled` | queued retries removed because the packet was heard again first |
| `retry_stopped` | tracked frames whose retry run ended without another send (echo heard, held, or exhausted) |
| `overhear_candidates` | MeshCore directed frames watched for a possible stand-in send |
| `overhear_no_route` | candidates with no route shorter than the original or through the silent first hop |
| `overhear_queued` / `overhear_sent` | stand-ins queued and put on air |
| `overhear_cancelled` | a stand-in removed because a further copy arrived before send |
| `overhear_late` | a stand-in cancelled after send because a further copy appeared |

No retry or overhear state is persisted: a restart starts a new run with a
new echo expectation. The dashboard does not render these counters yet; they
are served for a script or a later page, and `rmesh ctl status` answers the
same fields because it calls the same `server::dispatch`.


### Neighbours — `GET /api/nodes?n=&direct_only=`

One route, one table: the rows are the scan loop's merged neighbour store
(`neighbours.rs`), already newest-`last_seen` first and already resolved, so this
handler only selects, sizes and links. Nothing here re-reads the radio, and nothing
here invents a value — a field the daemon did not observe is **absent**, never `0`,
never `""`.

```sh
curl -s "localhost:8080/api/nodes?n=50&direct_only=1" | jq '.data | {count, total, known, direct_rule, truncated}'
curl -s "localhost:8080/api/nodes?n=1" | jq '.data.relays[0]'
```

| key | meaning |
| --- | --- |
| `count` | rows in this reply (after `n`) |
| `total` | rows the `direct_only` rule matched, **before** `n` — so a filtered read can say "5 of 137" |
| `known` | the whole table, filtered or not |
| `direct_rule` | the rule in words, so a page never has to describe a filter it did not compute |
| `truncated` | `total > count` |
| `nodes[]` | the rows, below |
| `airframe`, `airframe_rule` | which protocol the rows were narrowed to, and that rule in words (`both protocols`, `MeshCore nodes only`) so the page's subtitle cannot claim one the daemon did not apply |
| `by_airframe` | the **whole table's** split, deliberately never filtered, so a page can print "255 Meshtastic · 1 MeshCore" beside a MeshCore-only list without counting rows `n` cut |
| `relays[]` | the relay/path bytes heard on the air, with what they resolve to, **narrowed by `protocol` exactly as `nodes[]` is** — a relay byte is one protocol's addressing (fact 29), so a MeshCore read that answered thirty Meshtastic relays under one MeshCore node read as a filter that did not work. `relays_note` replaces it when the table is empty, because "nothing has been repeated in front of this antenna" is an answer, not a gap; under a filter it names the protocol it checked |

`direct_only` accepts `all`, `0`, `1`, `true`, `yes`, `direct`, `last`, `ever`.
`direct`/`1` is **`hops == 0` on the last frame** — what the Neighbours page's
direct-first checkbox partitions on; `last` is the same rule; `ever` is
`direct_seen > 0`, "we have heard it ourselves at some point". An unrecognised
value is `all`, and the reply says which rule answered.

`protocol` is the second axis and takes `meshtastic`/`mt`, `meshcore`/`mc`,
`all`/`both`/absent. It narrows **both** tables — the node rows and the relay
bytes — because a path byte means something only within one protocol's
addressing. Over the companion socket an unrecognised spelling is treated as
`all`; over REST it is a `400`, because a page that typed `protocl=meshcore`
would otherwise be shown every node and told it was shown one protocol.

#### The row

| field | meaning |
| --- | --- |
| `id`, `node`, `proto` | the store key (`mt:A20A12D0`, `mc:b40142`), the bare hex id, the airframe |
| `name`, `short_name`, `hw_model`, `mt_role`, `kind` | what the node **published**: a Meshtastic `User` packet or a MeshCore advert. MeshCore has no short name; `mt_role` stays the published number and `rustmesh_meshtastic::nodeinfo::role_name` spells it |
| `name_source` | `"mt-nodeinfo"`, `"mc-advert"`, or absent — a row we have only ever heard a header from has no name *and no name source*, which is a different statement from a name that arrived and expired |
| `infrastructure` | the node describes itself as a repeater/ROUTER. A claim, and the first tie-break the candidate ranking applies |
| `advert_ts` | newest MeshCore advert timestamp from this node — peers drop a re-advert that is not strictly newer (fact 23), so this distinguishes "it re-advertised" from "we heard it twice" |
| `heard`, `direct_heard`, `relayed_heard`, `hops_unknown_heard` | the hear split. `heard == direct + relayed + hops_unknown` for hearings this store counted; the third term is why "relayed" is counted rather than subtracted — a header whose hop pair made no sense is neither |
| `first_seen`, `last_seen` | unix; `first_seen: 0` is a row restored from a file written before the field existed, not 1970 |
| `rssi`, `snr4`, `snr_last4` | RSSI is the **last** frame's level, `snr4` the best SNR ever heard, `snr_last4` the last frame's (both dB × 4). A failed `GetPacketStatus` leaves the last-measurement fields alone: they are the last measurement, not the last attempt |
| `via[]` | the relay/path bytes seen in front of this node's frames, in the order first seen, as raw byte values |
| `lat`, `lon` | **degrees** — what a map plots. `null` means the node never told us where it is, and `/map` lists such nodes instead of drawing them |
| `lat_e6`, `lon_e6` | the same coordinate as degrees × 1e6, which is what `[state]` stores. Both are answered so no caller has to guess a unit: the two airframes publish different ones (below) and one of them has to be wrong if a page picks |
| `alt_m`, `pos_via`, `pos_ts`, `pos_fix_ts`, `pos_precision_bits` | the position's provenance: metres above MSL (MeshCore adverts carry no altitude at all, so a MeshCore row has none — not zero), who told us (`"meshtastic POSITION_APP"` or `"meshcore advert"`), when *we* heard it, the sender's own fix time when it published one, and `precision_bits` so a coarse position reads as the deliberate choice it is |
| `name_packet`, `last_packet`, `pos_packet` | the packet-viewer links: each is the snoop row (`{seq, ts, protocol, kind, slot, decoded}`) or `null` |

The three links are resolved against the ring **at read time**, not stored: a cursor
the snoop ring has evicted, or that came from a previous process, answers `null`.
That is what lets a page offer "open the packet this name arrived in" without ever
offering a packet that no longer exists.

Names and positions are **claims, not proofs** (fact 19): neither airframe signs a
location, and this daemon does not verify a MeshCore advert's Ed25519 signature, so
a coordinate is as true as the node that sent it — and `pos_via` plus
`pos_fix_ts` are what let a reader judge that. A position's units are converted at
the boundary and validated there: Meshtastic `latitude_i`/`longitude_i` are deg×1e-7,
MeshCore advert `lat`/`lon` are deg×1e-6, and a pair that is out of range or exactly
`0,0` is refused rather than stored — the null island is a place, and no node put
itself there.

#### `hops` and `direct_seen`

| field | meaning |
| --- | --- |
| `hops` | relays that carried the **last** frame heard from that node — `0` is our own antenna hearing the node itself, `null` is that no frame from it carried a hop count we could read |
| `direct_seen` | unix time of the last zero-relay hear, `0` when that has never happened |

They are separate columns because they answer different questions, and `hops` is
deliberately *last, not best*: a node heard direct an hour ago and only through a
repeater since reads `hops: 1` with `direct_seen` an hour old — reachable once,
now out of range — while one we have never heard ourselves reads `direct_seen: 0`.
A frame whose hop pair cannot be read (a `hop_limit` above its `hop_start`)
reports unknown and leaves both fields alone rather than downgrading a known
answer to "relayed".

The count comes from the header and only the header: Meshtastic is
`hop_start - hop_limit`, MeshCore is the advert's flood-path length. A MeshCore
group text carries no identity at all (AGENTS fact 19), so it never makes a row.
The number matters because every other column describes the *frame*: the RSSI of
a relayed copy is the repeater's, not that node's, which is why the row has to
say how the frame reached us. Both fields are serde-defaulted, so a `[state]`
file written before they existed still loads — and an older daemon simply omits
them, which a client must read as "unknown", never as "not direct".

For MeshCore, `hops == 0` means an advert arrived with an empty flood path: that
node's **own radio** was in range. A copy of anything else from it is a flood, so it
can never read direct.

#### The relay table — `relays[]`

One row per path byte observed in front of something, per airframe — the same
number means opposite things on the two airs, so they are never merged:

| field | meaning |
| --- | --- |
| `byte` | two lowercase hex digits, the way it reads on air |
| `protocol` | which air it was seen on, because the match below depends on it |
| `heard`, `first_seen`, `last_seen` | frames that carried it, and when |
| `hops_positions[]` | which position(s) in the path it appeared at, 0 = nearest the origin. MeshCore gives every entry; a Meshtastic header names only the last one |
| `rssi`, `snr4` | the last frame that carried it — a measurement of **that relay's** signal at this antenna, which is a different thing from the origin's |
| `candidates[]` | named nodes this byte could be, best guess first |
| `unnamed_matches` | rows that match the byte and have never announced a name, so "2 more nodes match this byte" stays true when those two never announced |

The match is per airframe, and that is the whole subtlety: a Meshtastic
`relay_node` is the **low byte** of the forwarding node's id (`Match::Suffix`), a
MeshCore flood-path entry is the **leading** byte of a public key, because
`Identity::copyHashTo` is `memcpy(dest, pub_key, len)` (fact 29, `Match::Prefix`).
A suffix-only match names nodes whose `from` never equalled that byte, so each
candidate carries `matched` — `suffix`, `prefix` or `exact` — and a view says *how*
it guessed rather than presenting a guess as an identity.

The ranking is ramble's (`RelayLabeling.kt`): `hops − snr_db/8`, fewest first, with
infrastructure winning the tie — ~8 dB of SNR buys one hop. Unknown hops are the
**worst** case, not zero, so a node we cannot place never beats one we can; unknown
SNR is 0 dB, neutral rather than an invented strong signal. Empty `candidates` with
`unnamed_matches > 0` means "something matches and nothing it matches has a name";
empty with `0` means no node we have ever named can be this byte. Neither is a gap
to fill in.

### Meshtastic role — plan-wide and per slot

`[relay] role` has always been the whole plan's answer, and one radio scanning
two airs does not always play the same part on both: the air with a repeater
beside it wants the late window, the one that is the only path wants the early
one. So a slot carries its own `role`, and the API answers the *resolved* value
next to where it came from:

| field | meaning |
| --- | --- |
| `role` | `client`, `router` or `router_late` for a Meshtastic air; **`null` for a MeshCore slot**, which has no roles at all |
| `role_source` | `"slot"` when the slot block named it, `"relay"` when this air is taking `[relay] role` because it named none |

| endpoint | where |
| --- | --- |
| `GET /api/config` | `slots[]` rows carry both; top-level `role` is the file's `[relay] role` and `role_choices` is the picker's list, so a page does not keep its own copy of three strings |
| `GET /api/status` | `slots[]` rows carry both — the run's own answer, so a file edit that has not been restarted into shows as the difference between these two endpoints |
| `GET /api/config/slots` | `draft.role` is the file's text verbatim (`"Router-Late"` stays `"Router-Late"`); the resolved pair sits at the **top level** of each view row, with `name` and `protocol` — not inside `effective`, which is the physical derivation |

Precedence and spelling are the daemon's, in one place each: `Slot::role(plan)`
resolves, `Role::parse` accepts what `router_late`, `Router-Late` and ` CLIENT `
all mean, and `POST /api/config/slots` writes the canonical spelling (so an odd
one shows up as exactly one normalising diff line, never as a silent rewrite of
everything else). A `role` the daemon cannot parse is a `400` that names it. A
`role` on a **MeshCore** slot is not an error — the value is an air fact the
operator may be keeping for the next plan — so it stays in the file untouched and
the run prints one `warning:` line at startup saying it does nothing. What the
API never does is invent one: a MeshCore row answers `null`, and a Meshtastic slot
that names none in a run with no config file behind it answers `null` too, because
`[relay] role` is a file fact there is no file to read.

### The identity this radio transmits as — `identity` and `now`

`GET /api/status` answers two things no other endpoint does: **who** this run puts
frames on air as, and **what time** the daemon thinks it is. Both exist because a
scheduled identity broadcast is the one transmit an operator cannot see in the
event ring until it has already happened.

`identity` is `server::IdentityView`: two sides, `meshtastic` (`[nodeinfo]`, a
signed `NODEINFO_APP` broadcast) and `meshcore` (`[mc_advertise]`, a signed
advert). Each is a `server::IdentitySide`:

| field | meaning |
| --- | --- |
| `enabled` | the table is enabled in the config **this run armed from** — not the file on disk |
| `armed` | a scheduler exists for this run. `enabled` with `armed: false` is the honest answer for a monitor run (no TX) or a fabric radio whose slots belong to another board: enabled, and not transmitting |
| `node_id` | what peers know us as. MeshCore's is the public-key prefix (fact 29), Meshtastic's is `!crc32(pubkey)` (`NodeDB::setIDs`) — both derived from the key file, so both are read at startup, not configured |
| `name`, `short_name` | the names the broadcast carries; `short_name` is MeshCore-null, which has one name |
| `interval_s` | the promise made to the net, in seconds |
| `sent` | broadcasts this run has put on air — **across restarts**, restored from `[state]`, because "did it go out?" has to survive a restart to be worth reading |
| `next_epoch` | the Unix **second** the next one is due — never a countdown, so it stays true while a page sits open |
| `slot`, `slot_source` | the slot it leaves on, and whether that is the table's own `slot` or the plan's default egress (same shape as `role_source` above). `slot_source` is only answered by an **armed** side — a slot resolved from a table that never armed a scheduler is a plan fact, not a schedule |
| `role` | the Meshtastic `DeviceConfig.Role` number the published `User` carries, derived from `[relay] role`, and answered armed or not. MeshCore adverts have no roles, so that side answers `null` rather than inventing one |
| `channel`, `channel_hash` | Meshtastic only: the row the identity travels in and the hash its header carries. A MeshCore advert has no channel row, so both are `null`; an unarmed Meshtastic side knows the row's name and not its hash, because the hash comes from the key it did not open |
| `key` | the identity key's **path**, never its contents — which file this node's name comes from. A path is not a secret, it is answered whether or not a scheduler was armed, and without it an operator cannot tell the default file from the one they set |
| `public_key` | the hex public half of the identity key, and only when a scheduler was armed. Meshtastic: the Curve25519 key we sign with, the one `node_id` is derived from. MeshCore: the Ed25519 key in front of every advert, whose **first three bytes are the node id** and whose first byte is the flood-path stamp (`identity.public_key()`). Both are inside every frame this node sends, so serving one discloses nothing; it is what `node_id` is derived from, which is the check that matters when a node in someone's list has to be traced to a key file. Absent (not empty) when nothing is armed |

Every field above `enabled`, `armed`, `interval_s` and `sent` is an `Option`, and
that is the point: a table that is off, or a per-radio config with no slot on that
air, has no node id and no timer. A blank cell that means *not configured* must not
look like a cell that means *unknown*.

`now` is the daemon's own clock (`unix_now()`), at the top level of the reply. A
countdown is `next_epoch - now`, never `next_epoch - Date.now()/1000`: a browser on
a host whose clock disagrees with the bench's would otherwise render a broadcast as
overdue.

The view is written by `engine::push_identity`, at startup and after every identity
transmit — the two moments the two fields an operator actually watches (`sent`,
`next_epoch`) change. It is deliberately **not** derived from the config file: a
`[nodeinfo]` toggled over HTTP is a file fact with `restart_required` attached, so
this block keeps answering the identity the loop is using until the restart that
arms it. The MQTT `status` topic carries the same view with `key` replaced by
`key_configured` (`docs/mqtt.md`).

### What the bus reports about itself — `mqtt`

`GET /api/status` also answers **two** `server::BusView` rows, one per airframe:
`mqtt` is `{meshtastic, meshcore}`. The bus is one `[mqtt]` table but two publisher
sessions — Meshtastic's is firmware's contract (a binary `ServiceEnvelope` under
`msh/<region>/2/e/…`, what a stock Meshtastic client or meshmonitor subscribes to),
MeshCore's is this project's own JSON rows under its own root, because the MeshCore
reference tree ships no MQTT to follow — so one row for "the bus" cannot answer for
both: a Meshtastic session refused at CONNACK and a healthy MeshCore session are two
different facts, and a single row would have to pick one. Each row describes
**its own** session's connection. It is here for one reason — `[mqtt]` in
`GET /api/config` and rows arriving on the bus are two different statements, and
neither one tells you the other. Each publisher runs on its own thread and is the
only thing that knows whether the CONNACK was accepted, what a refusal's return code
was, and how many PUBLISHes have actually been written, so each pushes its row at
each change it observes and this endpoint only reads it. Nothing derives bus state
from the config, because a reader cannot tell a refused CONNACK from a firewalled
port.

| field | meaning |
| --- | --- |
| `configured` | this run **asked** for a bus: `[mqtt]` enabled with a URL. `configured: true` with `connected: false` is the row an operator acts on — the file wants a bus and has none |
| `connected` | a CONNACK was accepted and the socket has not been reported closed. Not a promise about the next PUBLISH, and no evidence anything is subscribed |
| `broker`, `client_id` | the `host:port` **this session** is writing to — its slice's url when the file names one for that airframe, `[mqtt] url` otherwise — and the identifier our CONNECT sends, so a reader can tell whether it is looking at the same broker, and can spot two runs sharing one identifier — which is what MQTT-3.1.4-2 makes evict each other, and the usual cause of a bus that shows nothing |
| `topic_root` | includes the per-radio level a `[[radios]]` fabric inserts, because that level is decided at start and is not written in the file |
| `qos`, `plaintext` | what rows are sent at, and whether decoded message text goes out. `plaintext` is the one field here that changes what leaves the building, so it is stated rather than implicit |
| `format` | `"firmware"` or `"json"` — which shape **this session's** frames take (`docs/mqtt.md`); the Meshtastic session is always `firmware`, the MeshCore session always `json`, because neither airframe has a shape to choose. Absent when the run never asked for a bus, so a run with no `[mqtt]` cannot look like it armed a format |
| `encryption` | the firmware uplink's variant switch: ciphertext as heard, or the opened payload. **Meshtastic row only** — the JSON rows have no such switch, so the MeshCore row answers no `encryption` at all. Same absence rule as `format` |
| `gateway` | the node id the Meshtastic session uplinks heard frames under — resolved from `[mqtt.meshtastic] gateway_id`, `[device] node_id` or an existing `[nodeinfo]` key. **Absent on the Meshtastic row means that session uplinks no heard frames**, which is the thing `note` also says; a `null` there would be read as "no gateway configured" about a file that configured one. The MeshCore row has no gateway level: its rows hang under the session's own root |
| `skipped` | frames this format could not uplink, by reason (`meshcore`, `no_gateway_id`, `no_channel_name`, `no_ciphertext`, `not_decrypted`, `ring_wrap`). **Sparse**: a reason that has not happened is absent, not `0`, and the whole block is absent for a run that never started a publisher — a row of zeros would claim a run that decided nothing. Only the publisher counts them, because only it decides |
| `since_epoch` | the Unix second the **current** connection began; subtract `now` for an uptime. Reset by a reconnect, because an uptime spanning two sockets is not an uptime |
| `publishes` | PUBLISHes this run has written, held in an atomic on `Shared` so it survives the row being replaced mid-reconnect. It is not a rate, and it says nothing about what the broker forwarded to anyone else |
| `note` | why nothing is publishing, in the run's own words, when nothing is — including `disconnected — retrying in 4 s` while the reconnect backoff runs |
| `last_error` | the last connect or CONNACK failure, **kept through** a successful reconnect: a broker that refused us at 03:00 is still what someone wants to see at 08:00, and `/api/status` is read long after the log scrolled |

A run that never started a publisher gets a sentence, not a blank: `mqtt::start`
answers `configured: false` with the reason it is off, and `configured: true` with
`last_error` when the file asked for a bus and the session was refused before a
socket opened (a URL this build will not open). The credential is **not** one of
those refusals any more (operator instruction, 2026-12-20): a named `password_env`
falls through to a stored `[mqtt] password` when the variable is unset, and with
neither the session carries no password and connects anonymously — a broker that
requires a credential says so on that row's `last_error` like any other connect
failure.
`{connected: false}` with no `note` would be readable as "connected, zero rows",
which is the opposite of the truth. A refused start still names the **broker, client
id and topic root the file asked for**, derived through the same three calls
`Session::new` makes: `configured: true` beside an empty broker invites a page to
print "no broker is configured" about a file that names `mqtt://broker.lan:1883`, which
sends the operator to the wrong key. `connected` and `since_epoch` stay `false` and
absent in that row, because no thread was ever here to see a CONNACK.

The dashboard reads these rows on the overview's **Runtime policy** table
(`ui/src/components/Dashboard.tsx`), one row per airframe — no separate card, and
no claim either row has not been given: with no `mqtt` block at all neither row is
rendered, and a row never names a broker, an uptime or a frame count it was not
told. The `/config` page's message-bus card renders both sessions' live state the
same way, one strip per session, and above the settings form it carries
**`Broker password`** (`ui/src/components/MqttPasswordCard.tsx`): the secret's own
disclosure, which writes `{"password": …}` and nothing else (`{"password": ""}`
removes it), never reads a value back, and ends in a `Restart daemon` button —
unlike the admin credential, this one is read once at startup by each publisher
thread, so the restart is the write's second half rather than a footnote. What the
file holds is reported as a **state** (`env var` / `password set` / `no password`)
and never as a value or a length.

No credential can appear in this block. `broker` is a host and port the config file
already carries, `client_id` is in every CONNECT on that bus, and `last_error` is
built from failures that name a return code (`connection refused`, `bad user name or
password`) rather than a secret. `password_env` is a variable *name*, and it is
redacted on `GET /api/config`; its value is read by exactly one place in this
codebase — the CONNECT packet — and never stored in a view.

All five answers were read off one `backend = "sim"` run against mosquitto 2.0.22 —
now per session, so the readings above hold for both rows: connected
(`connected: true`, `publishes` climbing, no `note` — a bus that works has nothing
to explain), broker down (`configured: true`, `connected: false`, `last_error`
naming the refusal, `note: "disconnected — retrying in 8 s"` with the countdown
moving), the broker up again (`connected: true` **and** the earlier `last_error`
still there), no `[mqtt]` table at all (`configured: false` with the sentence
naming the key), and an unset `password_env` with no stored password
(`configured: true`, `connected: true` — the session carries no credential and
connects anonymously to the auth-free smoke broker, and its rows land on the
bus). A plan with no slot
of one airframe gets that session's row as `configured: false` with the sentence
*the plan has no \<airframe\> slot, so this airframe publishes nothing* — a session
is only spawned for an air the plan actually scans. `tools/mqtt-smoke/run.sh`
grades every one of them.

## Write endpoints

```sh
# Park a transmit; the loop sends it between dwells. 409 in a monitor run.
curl -s -X POST localhost:8080/api/send -H 'content-type: application/json' \
     -d '{"text":"hello from the API","protocol":"meshtastic"}'

# The cooperative stop: the run still flushes its state. So do SIGTERM and
# Ctrl-C; a second signal is the one that skips it.
curl -s -X POST localhost:8080/api/shutdown

# The cooperative restart: parks the request; the loop exits at the top of
# its next iteration (state flush + MQTT goodbye) and the process re-execs
# itself with the same argv. A `[[radios]]` fabric run refuses it instead.
curl -s -X POST localhost:8080/api/restart
```

`send` accepts `meshtastic` (default) or `meshcore`. A monitor run answers
`409 {"ok":false,"code":"monitor",…}` and nothing is parked — the refusal is at
the door, and again in the scan loop, because "RX only" is the whole promise of
that mode.

A Meshtastic body may name `channel`. The configured `[channel]` is the default;
`"LongFast"` names firmware's public PSK #1 channel, and the reply carries
`channel_hash: "08"` (header hash `0x08`). That row exists only while
`[relay] default_channel` is on, and the file's own row is not already that
channel (same name and PSK #1). Any other name is refused (`code: "no_channel"`) with the names this run
armed, because the header hash is the name ⊕ key and the daemon cannot invent the
missing half. With no `channel`, the configured row is used; with no `[channel]`
table at all, the built-in `LongFast` row is the fallback.

A `meshcore` body follows the same rule with MeshCore's own published key.
`"Public"` names the group channel every MeshCore client ships (hash `11`), and a
file with **no** `[[mc_channels]]` row signs a MeshCore send with it — MeshCore's
hash is `sha256(secret)[0]`, so that key is one addressable channel rather than a
name-and-key pair, and it needs no `[channel]`-shaped table entry behind it. A
file that does have rows keeps the transmit default on `mc_channels[0]`, with
`Public` still nameable; `engine::mc_egress` is that one resolver. Only
`[relay] default_channel = false` removes the fallback, and then the refusal says
so instead of answering "no channel is armed" about a run whose airframe ships a
usable key.

A MeshCore group text also embeds a **sender name** in its message: the
plaintext is `"<sender>: <text>"` (firmware's `sendGroupMessage`), and every
client holding the channel key — the official app, meshmonitor, every repeater —
displays it as the message's sender, because the frame itself carries no sender
address. The embedded name is therefore the run's **MeshCore identity name** —
the primary `[mc_advertise]` / `[[identities]]` row, the same name peers show in
their contact list — and the TX receipt (`tx mc GRP_TXT [Public] hash=11 as
"<name>" …`) carries it beside the hash. A run with no armed MeshCore identity
has no honest name to embed, so the send is refused on the `tx-refused` channel
naming `[mc_advertise]` as the fix — the same rule a Meshtastic send without a
node number follows (gap 20). The path used to embed a hardcoded
`"rustrepeater"`, which put every text on the air as if a node by that name had
sent it.

`restart` parks the request exactly like `send` and `shutdown`: the answer is
immediate — `queued: true`, the radio's name and the note `restarting — the loop
flushes state, then re-execs` — and the request itself never kills the process.
The scan loop acts on the parked flag at the top of its next iteration:
a single-radio run exits cooperatively — state flush + MQTT goodbye — and the
process re-execs itself with the same argv; a `[[radios]]` fabric run refuses
it with a clear message instead of re-execing a process that serves every
radio. Auth is like every other POST.

## Config endpoints

```sh
curl -s localhost:8080/api/config | jq '.data | {source, matches_running, redacted}'
curl -s localhost:8080/api/config/effective | jq '.data.slots'
curl -s -X POST localhost:8080/api/config/validate --data-binary @new.toml | jq
curl -s -X POST localhost:8080/api/config/apply    --data-binary @new.toml | jq

# The two scheduled identity broadcasts, one route each (see *Identity broadcasts*).
curl -s -X POST localhost:8080/api/config/adverts  -H 'content-type: application/json' \
     -d '{"action":"disable"}' | jq '.data | {changed, restart_required, note}'
curl -s -X POST localhost:8080/api/config/nodeinfo -H 'content-type: application/json' \
     -d '{"action":"set","long_name":"bench","short_name":"BCH","interval_s":10800}'

# The credential itself — the one config write that needs no restart (see
# *Changing the admin password*). `current` is the password in use now; omit it
# only on a daemon that has none yet.
curl -s -u admin:oldpass -X POST localhost:8080/api/config/password \
     -H 'content-type: application/json' \
     -d '{"current":"oldpass","password":"newpass"}' \
     | jq '.data | {changed, restart_required, now_enforced, diff}'

# The broker this host publishes to (see *The message bus*). No `action`: a key
# the body omits keeps the file's value, which is how a password stays alone.
# The per-airframe keys live in the `meshtastic`/`meshcore` objects.
curl -s -X POST localhost:8080/api/config/mqtt -H 'content-type: application/json' \
     -d '{"enabled":true,"meshcore":{"url":"mqtt://broker.lan:1883"},"meshtastic":{"topic_root":"msh/US/NY"}}' \
     | jq '.data | {changed, restart_required, effective}'

# The broker credential on its own — the field's whole body, inside the protocol's
# object. `""` removes the stored password. The route carries no peer gate for it
# (operator decision 2026-12-20 — the API's credential is the door); a variable
# *name* is not a secret either, and `new_toml`/`diff` answer `password = "[redacted]"`.
curl -s -u admin:pass -X POST localhost:8080/api/config/mqtt \
     -H 'content-type: application/json' -d '{"meshcore":{"password":"hunter2"}}' \
     | jq '.data | {changed, restart_required, warnings, new_toml}'

# MeshCore relay — the plan-wide default a slot's `relay` key overrides
# (the switch itself is per slot; see *MeshCore relay* below).
curl -s -X POST localhost:8080/api/config/mc_relay -H 'content-type: application/json' \
     -d '{"enabled":true}' | jq '.data | {enabled, changed, restart_required, warnings}'
```

### Write, and it applies itself

Every config route here writes the file **and** asks the run to come back up on
it: `apply`, `/slots`, `/channels`, `/mc_relay`, `/mqtt`, `/adverts`,
`/nodeinfo`, `/position` and `/identities` all end in the same call
(`config_api::park_reload`), which parks the identical request
`POST /api/restart` parks. The scan loop reads it at the top of its next
iteration and leaves through the cooperative exit a shutdown takes — `[state]`
flush first, then the MQTT good-bye published before DISCONNECT — after which the
process `execvp`s its own argv. Same PID, same ports, same supervisor, and the
`[state]` the child restores is the one the parent just wrote, so a restart does
not re-advertise on a stale timestamp or re-send a packet id peers dedup on.
A `survey` run reloads the same way, between grid steps.

Three fields, three facts, because none of them substitutes for another:

| field | what it answers |
| --- | --- |
| `changed` | did the file move — `false` means nothing was written, no backup, no reload |
| `restarting` | did **this write** park the reload — `true` means the run is on its way |
| `restart_required` | is this run still armed from something other than the file — and it is `true` even in the answer that started the reload, because the answer is written before the loop leaves |

`restarting: false` is three different facts, told apart by `changed`: nothing
moved, the caller staged it (`"restart": false`), or the run refused to. A
`[[radios]]` fabric is the refusal — one process serves every board, so
re-execing it on one member's write would drop the other radios' scan state — and
`restarting: false` is what tells a page to keep offering its own restart button
instead of waiting for a reload that will not come.
`POST /api/config/password` takes neither field and never answers `restarting`:
the credential belongs to the listener, so it swaps the live verifier in place.

What the reload costs, said rather than hidden:

* it does not interrupt the dwell in progress — the loop leaves at the top of the
  next one, so the gap is the rest of that dwell plus the new process's bring-up
  (the cooperative exit itself measured 305 ms from signal to exit);
* the in-memory TX queue does not survive. A relay that had not left yet is gone
  with the process, which is why a write is parked and not performed mid-frame;
* `/api/metrics` starts a fresh series (those counters are per-process, and a
  fresh run subtracting another process's totals would be a lie), and the snoop
  ring starts empty — it is not persisted; the event ring does **not**: `[state]`
  restores its tail and cursor, which is why `events` survives every restart by
  design;
* mode, `[radio] backend`, `[[radios]]`, `[server] port` and `[web] listen` are
  the reason this is a reload at all: nothing an in-process reload does can move
  them, so the daemon does not pretend otherwise.

The exec keeps the PID, and that is what makes it safe inside a container: the
child is still PID 1, still answers `docker stop` with the cooperative exit
(measured as the init pid of a fresh pid namespace — 102 ms from SIGTERM to
exit, after a write that had just made the process exec itself). A run that
reloads itself is therefore not a run a supervisor loses.

`restart` is `true` when a body omits it, because a write is the operator asking
the **run** to change, not only the file. A script staging five writes behind one
reload sends `"restart": false` on each and one `POST /api/restart` at the end —
five reloads for one intended change is five radio gaps. `apply` posts raw TOML
rather than a JSON object, so its flag is the query parameter `?restart=false`
where every other route carries the field in its body.

```sh
# The default: the write moves the file AND parks the reload — one action.
curl -s -X POST localhost:8080/api/config/mc_relay -H 'content-type: application/json' \
     -d '{"enabled":true}' | jq '.data | {changed, restarting, restart_required, note}'

# Staged: write the file, leave the run alone — several writes, one reload.
curl -s -X POST localhost:8080/api/config/mc_relay -H 'content-type: application/json' \
     -d '{"enabled":true,"restart":false}' | jq '.data | {changed, restarting, note}'

# `apply`'s body is the TOML document, so its flag is a query parameter.
curl -s -X POST 'localhost:8080/api/config/apply?restart=false' --data-binary @new.toml | jq
```

`tools/mqtt-smoke/run.sh` passes `"restart": false` for exactly this reason: its
phases watch a live bus, and a write that reloaded the run would end every
session and restart the counters underneath them — a phase boundary that
restarted the run it was watching would grade the wrong process.

* **Body** is raw TOML (`--data-binary @file.toml`) or `{"text": "<toml>"}`. A
  bare JSON config object is refused with the reason — the object
  `GET /api/config` serves is redacted, so posting it back would drop every
  channel key.
* **`validate`** parses and runs the same cross-field checks as startup
  (`sync_word` vs protocol, dwell vs airtime, CAD fit, duty, `[web]` bind), and
  `warnings` lists what is legal and still hurts **in the scan plan**: a dwell
  shorter than the frame it expects, a CAD plan that cannot fit the shortest
  preamble. The listener's credential policy is deliberately not one of them —
  `Web::open_api_note` says that once, at startup, in the run log; repeating it
  in every write answer put a sentence about `[web]` under a slot edit that
  never touched `[web]`.
* **`apply`** validates, writes `<path>.bak`, then swaps the new file in
  (same-directory temp + rename) and — unless `?restart=false` — parks the
  reload that arms it, answering `restarting: true` with the note `restarting`.
  Staged with `?restart=false` it answers the note `restart to apply` instead. It refuses with `409 {"code":"secret_loss"}` when the
  candidate drops a secret the running
  config holds — override with `?allow_secret_loss=true` if that is genuinely the
  intent. The backup is written `0600`, and a document that holds a key loses its
  group/other bits (`0644` → `0600`) with a `warnings` line saying so: keeping the
  file's own mode is right for a slot edit and wrong for a file whose key should
  not be readable by every local account. A config with no keys keeps its mode.

**The `effective` object is the derivation, not the file.** The file says
`sf = 7`; this says what the radio will be told — dwell, preamble, sync word,
coverage, the CAD plan, the duty budget, the channel hashes — and it is
`config_api::summary`, the same function the startup banner's numbers come from.
Which config it describes depends on the route, and the difference is the whole
point of `matches_running`:

| route | `effective` describes |
| --- | --- |
| `GET /api/config` | `.data.effective` — the config **this run armed from**, beside the redacted file and `matches_running` |
| `GET /api/config/effective` | the same running summary, plus the file's own half of the tables an editor writes: `channels_file`, `mqtt_file`, and `mc_advertise_file` / `nodeinfo_file` / `position_file` — each read from **the file on disk** (`config_api::effective_payload`), because a write there is pending until the run reloads it — which a default write does by itself. Parse-only on purpose, so a hand edit that would fail `validate` still shows its rows instead of hiding them behind the run's older table |
| `POST /api/config/validate` | `.data.effective` — the **candidate you just posted** (`?plan=false` for a bare yes/no) |

Three of its keys are the broadcast tables the routes below write —
`effective.mc_advertise`, `effective.nodeinfo` and `effective.position` — and all
three answer what **this run armed**, because that is what is scheduled. Beside
each sits its `_file` twin (`mc_advertise_file`, `nodeinfo_file`, `position_file`),
the same view shape with a different subject: the **file on disk**, which is what
the next start will arm and what an editor is actually editing. After a cadence
write the two disagree on purpose until restart — that is the `channels_file` / `mqtt_file`
convention extended to the identity tables, and it exists because every identity
write is a file write: a page that re-read the armed table after posting a new
cadence would show the operator the number they started with, which reads as a dead
button rather than as a pending change. Each `_file` key is `null` when this run has
no config file or the file no longer parses.
Each of the three also carries the range an editor may offer, as `interval_min_s`,
`interval_max_s` and `interval_default_s`, plus **`interval_route_min_s`**: an editor
that hard-codes a floor is an editor that breaks the day the floor moves, and a picker
that offers a refused value teaches the operator that the button does not work.
**`interval_min_s` is the dashboard's minimum, not the route's floor**: it is
`BROADCAST_MIN_PICKER_S` (3 hours, or the table's own floor when that is slower), while
the write still accepts anything at or above its validation floor — and that floor is
served beside it as `interval_route_min_s` (`ADVERT_MIN_INTERVAL_S` 60 s,
`NODEINFO_MIN_INTERVAL_S` 1 hour, `1` for a position) so the editor's typed field
validates against what the route takes. The bench advertises every 900 s: a picker rule
must never make that file fail to start, and a typed field keyed to the picker's 3 h
would grey out Write over the daemon's own working number. A file that already says
something faster is not refused; the picker prints it and says the menu is narrower.
For `[position]` none of these is the stationary floor — the route accepts from `1` s
and lifts a stationary value to `POSITION_STATIONARY_FLOOR_S` on air, so
`interval_floor_s` (21 960 s) is the number it is lifted to, beside
`effective_interval_s`, the value that actually goes out. Conflating the two
would make the editor refuse the floor itself.
`effective.nodeinfo` adds what the
daemon derives so a page never shows a value the air will not see: `long_name` and
`short_name` with `[device] name` standing in (`name_from_device` says when it
is), `slot_resolved`, `key`, the `role` the claim is following
(`[relay] role`, a string like `client`) and `role_number`, the number that same
role becomes in the published `User`, and `channel` — the operator's row's `name`
with its `hash` when its key decodes, `null` when there is no Meshtastic row or
its key does not. The node id and the public key are **not** here — they come
from the key file, and they are `GET /api/status`'s `identity` block to report.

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
slots it did not mention. The thirteenth key is `role`, and it is absent more often
than not: a slot that names none takes `[relay] role` (see *Meshtastic role* above).
A MeshCore slot may also carry `relay` (a bool): the per-slot MeshCore forwarding
switch, absent = inherit the plan-wide default — relaying is **on by default**
unless `[mc_relay] enabled = false` — and `true`/`false` overriding it either way
(see *MeshCore relay* below). A `relay` on a Meshtastic slot does nothing —
the key stays in the file with a startup WARN, the same treatment `role` gets.
Next to each draft, `effective` splits the two answers:
`preamble`/`sync_word`/`ldro` are what the file said (a string, null when it said
nothing) and `derived_*` is what the radio is told; `dwell_ms`,
`airtime_128b_ms`, `rx_window_ms` and `coverage_pct` are the coverage model
`coverage.rs` computes, the same numbers the startup banner prints. The resolved
`role`/`role_source` are **not** in `effective` — that object is the physical
derivation, and a role is not one.

`POST` takes the whole plan and answers what applying it would do. Only the
`[slot]`/`[[slots]]` region is rewritten — every other table keeps its bytes,
comments included — with **one exception**: a plan that arms MeshCore relaying
over an **explicit** table state (a slot's `relay = true` on a file whose
`[mc_relay] enabled = false`, or a hand-written `enabled = true`) on a file whose
`[mc_relay] path_hash` is absent gets `path_hash = "auto"` written in the same
write — the one stamp the engine can derive, taken from the armed MeshCore
identity (`[mc_advertise]` or an enabled `[[identities]]` row) — and the answer
says so in `warnings`. With the keys absent no write is needed: a missing hash
already reads as `"auto"` and resolves from the armed identity. A typed value is
never overwritten (a malformed one still refuses, with the file's bytes intact),
and with no armed identity the validation refusal stands. Separately, a candidate
that arms MeshCore relaying on a slot with **no egress** — `same_slot = false`
over a one-MeshCore-slot plan, the shape where a forward has nowhere to leave —
answers a `warnings` line naming the slot and `same_slot`; the route states the
fact and does not rewrite the direction decision (the same fact
`POST /api/config/mc_relay` states for its own writes). Inside the region a key
whose value did not move keeps the text the file used for it, so `freq_hz = 906_875_000` and `sync_word = 0x1424` come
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
* **This route is the write.** A plan that moved goes to the file through
  `config_api::write_toml` — the one write path `apply` and the channel editor
  use, so the `.bak`, the file mode and the refusal rules stay one set — and the
  answer carries `written`, `backup` and — a new plan being a new run — the
  parked reload: `restarting: true` and the note `restarting`. `"restart": false`
  stages it instead and answers `restart to apply`. `apply`
  stays the writer for arbitrary pasted TOML; the slot plan no longer needs it.
* **`"dry_run": true` is the review pass.** The same candidate, validated by the
  same `check`, answered with the same document — `changed`, the diff, the armed
  per-slot view, the warnings — and nothing written: no file, no `.bak`, no parked
  reload (`restarting: false`, note `Preview only — nothing was saved or applied`). A refusal
  comes out of the validation arm above carrying the same payload, so what Preview
  shows is what Apply would answer. The dashboard's Preview button sends it; before
  this flag existed, Preview POSTed the write route and wrote the file, which made
  the page's own "nothing is written until Apply" false.
* `changed: false` means the file already says exactly this plan, and then
  `restart_required` is false too. Because an untouched key keeps the file's own
  text, that is a byte-for-byte no-op — `906_875_000` and `0x1424` are not turned
  into decimals. The one thing that does move itself is `ldro`: the driver knows
  only `auto|on|off` in lower case, so a file that wrote `"Auto"` gets that one
  line normalised, and the diff says so.
* A run with **no config file** behind it (`--config` was not a file, or the run
  came from the fabric's derived config) has nothing to write to: with no
  `base_toml` posted the route answers **409** naming that, and with one posted it
  answers the candidate instead — `written: null`, `changed: true` — with the note
  ``this run has no config file: the plan is in `new_toml` — write that and
  restart``. A posted `base_toml` is the text that gets rewritten, but when a
  file exists the diff is still against the **file on disk**, because that is
  what the write overwrites: a stale buffer shows up as the change it would make
  to the file, not as a no-op.

### MeshCore relay — the slot switch, and `POST /api/config/mc_relay`

```sh
# The switch itself is per slot: /slots carries a relay select per MeshCore
# slot, and POST /api/config/slots writes it (see *The slot editor* above).
curl -s -X POST localhost:8080/api/config/mc_relay -H 'content-type: application/json' \
     -d '{"enabled":true}'   # or {"enabled":false} — the plan-wide default
```

MeshCore forwarding is decided **per slot**: a MeshCore slot's `relay` key
overrides the plan-wide default in either direction, and the question the engine,
the validator and the banner all ask is `Config::any_mc_slot_relaying()` — one
resolver, so a slot that opted in cannot be told "relay is off" by the table it
overrides. **Relaying is on by default** (operator ask, 2026-12-20): `[mc_relay]
enabled` is three-state — the key **absent** means on, `true` arms it, `false`
turns it off — and a slot that names no `relay` of its own inherits that
default. What the default waits for is a **stamp**: relaying arms when the
flood-path hash resolves — explicit bytes, or `"auto"` (or the key absent) with
a MeshCore identity enabled **and carried by a slot**; a declared row no slot
references is dormant and must not borrow the first slot of its kind. A box with
nothing to stamp from starts **dormant** — the run starts, hears and decodes,
repeats nothing, the startup banner says so, and the identities route warns on
every write while the relay is dormant; generating the identity and carrying it
on a slot are the writes whose restart arms it. An explicit `enabled = true` is
not refused for a missing identity — `"auto"` beside none is dormant like any
other — but `true` beside an absent or malformed `path_hash` is still refused,
naming both fixes. It is small and easy to get wrong silently:
with relaying off the loop returns before the relay decision is logged, so RX
looks healthy (a decoded frame, a snoop row) and TX stays at zero with no refusal
line to explain it — the dashboard's `/slots` is the switch, and /config's row is
a read-only resolved view pointing at it.

The view served beside these rules (`effective.mc_relay` on `/api/config`,
`mc_relay_file` in this route's answer) carries the **resolved** answers beside
the table's own keys: `active` is `Config::any_mc_slot_relaying()` — what the run
does, so a slot opt-in can never be rendered "off" by the table it overrides —
and `egress` is `Config::mc_forward_targets()`, the honest forward-target count
summed over the *relaying MeshCore* slots (a Meshtastic slot's egress list is
dead code at runtime: a MeshCore frame is never heard on Meshtastic air).
`enabled` remains the key **as written**. A page reading only `enabled` says
"off" over a slot that opted in — that exact reading is what the operator saw on
2026-12-20 while the run's own banner said ENABLED, and `egress: 0` beside
`active: true` is the zero-egress shape the banner and the Overview's note both
name.

The body moves **only** `enabled`; `same_slot`, `contention`, `max_hops` and
`transport_codes` stay as the file states them, and an unknown key is a 400, not
ignored. The route is not gated by `[web] key_edits`: it carries no credential,
and `new_toml`/`diff` go through the channel scrubber so a neighbouring PSK
cannot leak through diff context. Because an absent table is the on-by-default
state and not the off one, toggling **off** on a table-less file writes the
explicit `false` — the "already off, nothing moved" shortcut is gone.

Two things are answered rather than assumed:

* **A missing stamp.** A relayed copy must carry this node's flood-path hash. If
  the file has no `path_hash` and arms a MeshCore identity — `[mc_advertise]`
  **or** an enabled `[[identities]]` row — the same write puts `path_hash =
  "auto"` beside the bit (the identity the engine can resolve it from) and says
  so in `warnings`. The slots route performs the same repair when a slot's
  `relay = true` arms relaying over an explicit table state (see *The slot
  editor*); with the keys absent the missing hash already reads as `"auto"`, so
  no write is needed. A file with no armed identity and an **explicit** on is
  refused by the startup validator instead — 400 with `new_toml` and `diff`,
  file untouched.
* **A one-radio plan.** `enabled = true` with `same_slot = false` has no egress
  slot for a MeshCore forward. The route does not change that direction for the
  operator; the answer carries a `warnings` line naming `same_slot` — and so does
  `POST /api/config/slots` when a candidate arms relaying on a slot whose egress
  is empty, naming that slot (the switch the operator toggled is the write that
  must say so). (`same_slot` itself defaults to `true` — the single-radio shape
  every MeshCore repeater has.)

Base, refusals and flags are the other config writers' rules: the file on disk is
the base, a file that no longer parses is refused before any value rule, the
candidate goes through `Config::validate`, and a no-op write moves no byte and
answers `the file already says enabled = true` (or `false`). A write answers
`restart_required` plus `restarting`, and by default parks the reload that arms
the new bit with no second click (note `restarting`). `"restart": false` stages
it and answers the clause naming what is staged — `restart to enable the MeshCore
relay`, or `restart to stop the MeshCore relay` — and until the loop is off and
back on it keeps relaying exactly as it did.

### Flood-path hash size — `POST /api/config/mc_path_size`

```sh
curl -s -X POST localhost:8080/api/config/mc_path_size -H 'content-type: application/json' \
     -d '{"path_hash_size":3}'   # 1, 2 or 3
```

`[mc_relay] path_hash_size` is the originator's choice (the companion's
`hash_mode` + 1): a fresh flood declares the size in its `path_len` byte with
zero entries, and every relay behind it preserves the declaration and stamps
that many bytes. It governs only what this node originates — adverts and
`/tx` group texts; relaying a heard flood always keeps the size its
originator declared. The default is 3 bytes, the least ambiguous size
firmware accepts; 1 is shipped firmware's default.

The body moves **only** `path_hash_size`; an unknown value is a 400 naming
the three sizes, and an absent `[mc_relay]` table is created. Base,
refusals and flags are the other config writers' rules: the file on disk is
the base, a file that no longer parses is refused before any value rule, the
candidate goes through `Config::validate`, and a no-op write moves no byte
and answers `the file already says path_hash_size = 3`. A write answers
`restart_required` plus `restarting`, and by default parks the reload that
arms the new size. The effective view serves `mc_relay.path_hash_size` plus
`path_hash_size_choices` — the sizes this route takes, as `{size, note}`
rows — so the page lists what the daemon accepts instead of keeping its own
copy of three numbers.

### Receive mechanism — `POST /api/config/relay`

```sh
curl -s -X POST localhost:8080/api/config/relay -H 'content-type: application/json' \
     -d '{"scan":"cad"}'   # or {"scan":"dwell"}
```

`[relay] scan` decides **how** a multi-slot plan listens, and it moved default
on 2026-12-22: `"cad"` is now the default — yayrf's shape, and the reason a
multi-slot plan hears most of what airs. Every slot gets a short CAD probe per
cycle and RX is armed only on a detection; the planner sizes the probes so the
whole cycle fits inside the shortest preamble, and the answer carries that plan
(`cad`: symbols, cycle, shortest preamble, `fits`, the banner's own `report`).
`"dwell"` is the older mechanism, kept as an explicit opt-in: it time-slices
continuous RX across the plan, whose coverage is `dwell − airtime` over the
whole cycle — structurally blind for most of each cycle. **A single-slot plan is
unaffected by either**: one air needs no switching, so the radio is simply
received on it continuously.

The body moves **only** `scan`; `role`, `lbt`, `rx_timeout_s`, `wake_slot` and
the slot plan (including a slot's `dwell_ms`) stay as the file states them, and
an unknown value is a 400 naming both mechanisms. An absent `[relay]` table is
created — the default the file inherits is `"cad"` now, and a file that never
named the key must still be able to name it. A CAD plan whose cycle does not fit
the shortest preamble is answered as a `warnings` line, not a refusal: it is a
legal plan, and the operator may be probing one air they know is quiet.

Base, refusals and flags are the other config writers' rules: the file on disk
is the base, a file that no longer parses is refused before any value rule, the
candidate goes through `Config::validate`, and a no-op write moves no byte and
answers `the file already says scan = "cad"`. A write answers `restart_required`
plus `restarting`, and by default parks the reload that arms the new mechanism
with no second click; `"restart": false` stages it. The effective view serves
`scan` plus `scan_choices` — the mechanisms this route takes, as `{name, note}`
rows — so the page lists what the daemon accepts instead of keeping its own copy
of two strings.

### RX LED pulse — `POST /api/config/radio`

```sh
curl -s -X POST localhost:8080/api/config/radio -H 'content-type: application/json' \
     -d '{"rx_led_pulse_ms":40}'   # or {"rx_led_pulse_ms":0} to turn it off
```

`[radio] rx_led_pulse_ms` dips `RXEN` low for that many milliseconds after
each RX-Done, so the MeshToad's green LED — gated by `RXEN` through Q1, with
no LED pin of its own — blinks once per received packet instead of staying
lit for as long as the radio sits in RX. `0` (the default) leaves it a plain
"in RX" lamp. The pulse exists only on the CH341 backend: `Config::validate`
refuses a non-zero value on `spidev` or `sim`, so a candidate for such a file
is a 400 carrying `new_toml` and `diff`. The body moves **only**
`rx_led_pulse_ms` in `[radio]` (the primary radio); a `[[radios]]` member's
own copy is a hand edit. The effective view serves `radio` (`backend`,
`rx_led_pulse_ms`, `rx_led_supported`) so the Config page's toggle is gated on
what the daemon can actually blink.

Base, refusals and flags are the other config writers' rules: the file on disk
is the base, a file that no longer parses is refused before any value rule,
the candidate goes through `Config::validate`, and a no-op write moves no byte
and answers `the file already says rx_led_pulse_ms = …`. A write answers
`restart_required` plus `restarting`, and by default parks the reload that
arms the pulse with no second click; `"restart": false` stages it.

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
  what `/slots` does. Nor does a preset carry `role`: a preset is where an air is,
  a role is what the repeater plays on it, and the two are not chosen together.
* **`verified: true`** means this bench has received that air itself. Exactly three
  entries say so (`longfast-us`, and the MeshCore net at both SFs it has run:
  `us-ca`, `us-ca-legacy-sf11`); the rest are cited from firmware or
  upstream docs. A picker must not present the two identically, because the first
  silence is otherwise indistinguishable from a wrong number.
* **`bw_khz` is integer kHz** — the unit the config field and the radio's
  bandwidth byte use — so `62` is 62.5 kHz and `31` is 31.25. The `note` states
  the real bandwidth for those rows.
* **Region.** `regions` is the region menu, per airframe — the same two tables
  grouped by the region each row cites, derived from the rows themselves, so a
  region with no preset is never offered. Each region carries its `label`, its
  `code`, an optional `duty` (the firmware duty-cycle default) and a `count` of
  presets in it. A picker filters on it exactly like a country list: the `/slots`
  preset picker opens on the region of the preset the slot already matches, and
  `All regions` is what a slot that matches no preset opens on. The region is
  *view state only*; it is never written into a draft or the config file.
* **`starters` is the one-click half — but it lives on `/api/config/slots`,**
  never on this static table, because a starter is only valid *for the file it
  would rewrite*. `GET /api/config/slots` answers three entries (Meshtastic
  LongFast, MeshCore US standard, Meshtastic + MeshCore) already resolved to slot drafts,
  plus `added`: what the file's own sections forced it to keep. A file arming
  `[mc_advertise]`/`[mc_relay]` sends MeshCore air, so the Meshtastic starter
  **keeps one MeshCore slot** instead of handing the validator an MC-less plan —
  the exact error a first click used to produce. `[nodeinfo]` does the symmetric
  thing the other way. A click fills drafts and writes nothing; Apply writes.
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
  was the one a send signs with (`[channel]`, or `mc_channels[0]`). `warnings`
  name the row that takes over — after a `[channel]` or last-`[[mc_channels]]`
  remove that is the built-in `LongFast` / `Public` row when
  `[relay] default_channel` arms it, which is a fact worth saying plainly: the
  protocol's sends still leave, under a key the file does not name — or, with
  `[relay] default_channel` off, state that sends of that protocol are refused
  until a channel exists. `channel` is null.
* The candidate goes through the same checks as `validate`; a refusal is a 400
  that still carries `new_toml` and `diff`, and the file is untouched. Every
  other table keeps its bytes — a value is moved with `toml_edit` in place, not
  re-rendered, and a new block is appended as text.
* It writes, and by default reloads the run onto what it wrote, answering
  `restarting: true` with the note `restarting`. `"restart": false` stages the
  edit and answers one clause naming what is staged — `restart to use the new
  key` (`set`), `restart to rename the channel` (`rename`), `restart to remove the
  channel` (`remove`); a no-op answers `The saved configuration already matches.` The running loop keeps the configuration it started with until the daemon reloads —
  and `restart_required: true` with
  `matches_running: false` afterwards are where that fact is answered.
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
* `key.psk_index` is set on a Meshtastic row whose `psk_b64` is **one byte**:
  firmware's `Channels::getKey` reads a 1-byte PSK as an index into its published
  table, so the file holds *which published key*, not a secret, and the expansion
  is what the hash is computed over. `key.note` then says so in one sentence,
  because "the key you typed" and "the key that hashes the channel" are different
  bytes.
* `key.derived` is `hashtag-sha256` on a MeshCore row named `#hashtag` that
  carries **no** `secret_b64`: its key is `sha256("#name")[..16]`, derived from a
  name anyone may type. Such a row is armed, and it is not private — a page that
  showed it as a normal key would be lying about the confidentiality.
* `.data.channels` is the **armed** table, including the two `builtin: true`
  rows for the published public channels: `LongFast` (PSK #1, hash `08`) and
  MeshCore's `Public` (group secret, hash `11`), each with `index: -1`.
  Each is served only while `[relay] default_channel` is on, and only when the
  file has no row that already *is* that key (Meshtastic: same name and PSK #1;
  MeshCore: a hash of `11`, since the hash is the key alone). No editor can write them.
  `is_tx_default` on a built-in row is a fact about the **file**: the first
  `[[mc_channels]]` row keeps the MeshCore egress whenever the file has one, so
  `Public` is the default only for a file with no MeshCore rows at all.
* `.data.channels_file` is the same facts read from the **file on disk** (null
  when this run has no file, or it no longer parses) and is deliberately
  file-only: both built-in rows are filtered out because no editor can address
  them. A key edit writes the file, answers `restart_required` and parks the
  reload, so the editor
  reads the file half — the armed half is exactly the table the edit replaced.
  Neither half carries a key.

### The published default keys (`default_channel`)

`effective.default_channel` describes the keys that are not file rows. They are
switched by `[relay] default_channel`, not by a channel write. Neither half's
bytes are ever served — `bytes` is a length — but only the **Meshtastic** half is
receive-only: MeshCore's `Public` is also the row a MeshCore send signs with
whenever the file names no `[[mc_channels]]` entry, and the matching
`builtin: true` row in `channels` is where a caller picks it.

```json
{"armed":true,
 "meshtastic":{"armed":true,"builtin":true,"name":"default #1","hash":"02",
   "psk_index":1,"bytes":16,"source":"meshtastic-firmware",
   "is_tx_default":false,"note":"Tried against any hash not covered by a configured channel. Receive only."},
 "meshcore":{"armed":true,"builtin":true,"name":"Public","hash":"11",
   "bytes":16,"source":"meshcore-firmware",
   "is_tx_default":true,"note":"One hash. Used to sign a MeshCore message while the file has no MeshCore channel row."}}
```

`note` is **one short line**, because the dashboard prints it in a table column: the
facts it used to spell out are fields (`is_tx_default`, `hash`, `builtin`) or the
bullets below, and a card that reprints them in prose is what the operator asked to
have removed.

These are the keys that ship **in the firmware itself** — Meshtastic's short PSK
#1 and MeshCore's `Public` group secret, both printed in their own project's
docs. They are still not *served*: an endpoint that hands out one key by name is
an endpoint an operator cannot lock down, and `bytes` here is a length.

* The two `note`s are the difference between the two airframes and must not be
  flattened into one sentence. A **Meshtastic** hash is `xor(reduce(sha256(name ‖
  psk)))`, and the name never travels, so a frame's hash cannot be predicted from
  the key alone — which is exactly why the default key is tried against **any**
  hash no configured row covers. A **MeshCore** hash is `sha256(secret)[0]`, a
  function of the key alone, so the `Public` row answers one hash byte
  (`0x11`) and nothing else.
* `is_tx_default` answers one question per half, and the two airframes have
  different answers. The unnamed **Meshtastic** default (`02`) is `false` by
  construction: it is a fallback tried against any unclaimed hash, so naming it
  would not identify a channel, and Meshtastic's public transmit row is the
  separate built-in `LongFast` in `channels`. **MeshCore's `Public` is `true`
  exactly when the file names no `[[mc_channels]]` row** — its hash is the key
  alone, so it *is* one addressable channel and `engine::mc_egress` falls back to
  it; with rows in the file, `mc_channels[0]` holds the default and this half is
  `false`. The rule both halves share is that a published key never signs a send
  the operator did not ask for: Meshtastic's `[channel]` always outranks
  `LongFast`, MeshCore's own rows always outrank `Public`, and
  `[relay] default_channel = false` removes both fallbacks outright.
* `builtin` is `false` when a row of the file's own table **is** this key (a
  Meshtastic row whose key expands to these bytes, or a MeshCore row whose hash is
  `0x11`). Then that row is the label — its name, and `is_tx_default` if it is
  the egress — and this half only reports the overlap, because two "default" rows
  would make a page count two egresses where the file has one. The `LongFast` and
  `Public` rows carry the same `builtin: true` marker in `channels`, where it
  means "firmware ships this row", not "overlaps the file".
* When `[relay] default_channel = false`, both halves answer `{"armed":false}` and
  the page says so rather than showing two rows it knows are not armed.

The same fact appears per frame: a snoop row that no armed key opened and that the
published default did not open either carries `"tried_default": true`. That is the
difference between "no key here" and "not the public channel", and it is only ever
true when the key is armed.

### Identity broadcasts — `[mc_advertise]` and `[nodeinfo]`

Two routes, one body shape, one set of rules — because they are the same feature on
two airs: an opt-in, timer-driven transmit of a **signed** frame that identifies
*this radio*. `POST /api/config/adverts` writes `[mc_advertise]` (a MeshCore advert;
fact 23 — the only MeshCore TX a peer can attribute to us). `POST
/api/config/nodeinfo` writes `[nodeinfo]` (a Meshtastic `NODEINFO_APP` broadcast,
which since firmware 2.8 is the only way to appear in someone's node list at all:
`NodeDB::refusesUnsignedIdentity`). Neither exists unless the operator turns it on,
and both take a key **path** rather than a key — which is why these routes may read
and write the file and still never serve a secret.

```sh
# Off, and nothing else.
curl -s -X POST localhost:8080/api/config/adverts -H 'content-type: application/json' \
     -d '{"action":"disable"}' | jq '.data | {changed, restart_required, note}'

# MeshCore refuses a nameless advert, so `enable` may carry that one field.
curl -s -X POST localhost:8080/api/config/adverts -H 'content-type: application/json' \
     -d '{"action":"enable","name":"rustrepeater bench"}'

# Values. `action` is optional and defaults to "set".
curl -s -X POST localhost:8080/api/config/nodeinfo -H 'content-type: application/json' \
     -d '{"interval_s":21600,"slot":"longfast-us"}' | jq '.data | {changed, diff, planned}'
```

| field | `/api/config/adverts` | `/api/config/nodeinfo` |
| --- | --- | --- |
| `action` | `set` (default) \| `enable` \| `disable` | same |
| `enabled` | `set` only | same |
| `interval_s` | 60 s … 30 d | 3600 s … 30 d |
| `name` | the MeshCore node name; needed to enable unless the file already has one | refused — that is this route's other half |
| `long_name` / `short_name` | refused | ≤ 24 / ≤ 4 UTF-8 bytes |
| `slot` | legacy only — assignment lives on the slot | legacy only — assignment lives on the slot |
| `key` | the seed file's path | the seed file's path |

**Slot assignment is owned by the slot, not by these tables.** A slot carries
`identities` (`mc_advertise`, `nodeinfo`, `position`) and `POST
/api/config/slots` writes that region. `slot` remains accepted on these two
routes for older clients and files, but the dashboard no longer sends it: the
identity page writes no slot and shows `carried by slot X` read-only. A slot
that is removed takes its assignment with it; the identity is dormant, and no
`slot = …` mismatch refuses the plan. **Removing an entity detaches it from
every slot that named it**: `remove` strips the id from `[slot]` / `[[slots]]`
`identities` (and the legacy `identity` key) before validation, so Remove is
not refused as a dangling reference. If that was the only id in a slot's list,
the list is removed rather than left as `[]`.

**A slot carries ONE identity entity (2026-12-14, the operator's decision).**
The `/slots` picker is a single select — pick replaces the whole assignment —
and both `Config::validate` and the slot draft check refuse a second value by
name (`slot "longfast" carries 2 identities (nodeinfo, position) — a slot
carries one: keep one here and move or remove the rest`): egress resolves by
kind, so two entities of one kind on one slot would share an egress
ambiguously, and the editor cannot show two. The picker still shows a draft
that holds more than one (an old file, or a daemon older than the rule) as an
amber badge and collapses it on the next pick. **An id that names a removed
entity is a refusal that says what happened** — `identity "nodeinfo-1" is not
a known identity entity — it was removed or renamed; pick another for this
slot, or add it again on /identities` — because the operator's saved browser
draft can outlive the row it named, and the old message left them guessing
which of the two files was wrong.

**`POST /api/config/identities` edits these same tables as named rows** —
`[[identities]]` entities a slot picker selects, with the legacy
`[mc_advertise]`/`[nodeinfo]`/`[position]` blocks merging in as implicit
entities — and holds the same contract: `restart` in the body, `restarting` in
the answer, and a write that moved the file parks the reload. One of its notes
is the deliberate exception to the collapse: `remove` keeps its own sentence
mid-reload (`identity removed — it is no longer assigned to a slot`), because
it states what a removed identity *is*, not something the operator still has to
do.

**Which entities a run has, and which one it *is*.** An identity is a row, not a
table: every enabled `[mc_advertise]` / `[nodeinfo]` / `[position]` block is one
entity (its `id` is its kind name) and every `[[identities]]` row is another. A
declared row does **not** cover or replace its kind — an added row is *added*, and
turning it on does not switch the built-in one off. The order is the built-in
tables first, then declared rows in file order, and it is load-bearing: "first
entity of a kind" is the identity this radio originates as (`run.my_id` is that
nodeinfo key's node number) and the one `[mc_relay] path_hash = "auto"` stamps
repeats with, so **adding an identity never renumbers the run or moves its
stamp**. To hand a declared row the run's own identity, turn the built-in table
off — that is what `remove` on `mc_advertise` / `nodeinfo` / `position` does,
which is why it writes `enabled = false` rather than deleting a block.

* **`add` honours `enabled` and answers the row it wrote.** The dashboard creates
  an identity switched off (a MeshCore advert with no name yet is refused by every
  peer), so the write must not arm it; and because the page sends no `id`, the
  answer's `entity` names the generated one (`mc_advertise-1`), not `null`.
* **`generate` is `add` with a key.** It creates or adopts the identity seed
  through the schedulers' own loaders — one key format, one directory rule — and
  answers the public `identity` beside the `entity`: `node_id` (`!xxxxxxxx` for
  Meshtastic, three bytes' hex for MeshCore), `public_key` (hex), `path_hash`
  (MeshCore only), the `key_path`, and `created`. The key is made **after** the
  candidate validates and **before** the file moves, so an existing key that does
  not parse is a 400 with the daemon's reason and neither file moves; an existing
  valid key is adopted with `created: false` — and an answer that adopted says so
  in `warnings`, because a reused seed is not a new identity. An auto-named row
  (`id` absent) never lands on an orphaned seed: ids whose derived key file
  already exists are skipped, so remove→generate mints a **fresh** identity
  instead of re-adopting the removed row's — the trap that once answered a
  regenerate with the same node id the remove was meant to escape. A MeshCore
  advert needs a `name` (refused before a key exists); a nodeinfo needs none —
  `[device] name` and its first four bytes stand in. A position is refused
  outright: it has no identity.
* **Entity rows carry the key's public facts.** `GET /api/config/effective`'s
  `identities` rows answer `node_id` and `public_key` read-only whenever the
  entity's key file exists — a GET never creates a key, never serves the seed,
  and answers `null` when no usable key file exists. The engine's `/api/status`
  `identity` block stays the authoritative one for the armed run.
* **`kind = "position"` is accepted, and only once.** A position is a property of
  the radio, not a second voice on the air, so `add` needs `lat` and `lon` and
  refuses a second one — `[position] enabled = true` counts — and
  `Config::validate` holds the same rule for a hand-written file.
* **An id that names a built-in identity is refused.** `mc_advertise`, `nodeinfo`
  and `position` are ids in this API (they address the tables), so a declared row
  that took one would be indistinguishable from the block beside it.
* **The stamp goes dormant, it is not refused.** `[mc_relay] path_hash = "auto"`
  takes our flood-path byte from the MeshCore advert's key prefix, so it needs an
  enabled advert **a slot carries** — the table's or a row's. Disabling, removing
  or leaving unassigned the one that stamps is allowed: the write answers a
  `warnings` line saying the relay is dormant (frames are heard and decoded, never
  repeated), and the run starts the same way. A `path_hash` that is neither
  `"auto"` nor valid hex is still a 400. Before the dormancy semantics this very
  state was a refusal, and since every identity write revalidates the whole file,
  removing the MeshCore identity answered `Not saved`.

* **`enable` and `disable` write `enabled` and nothing else.** A body that also
  retunes the interval or moves the identity key while switching the schedule off is
  two intents in one request, and the second would be invisible in the note; the
  refusal names the fields to drop, or to send with `"action": "set"`. `name` is the
  one field `enable` accepts, because MeshCore cannot be enabled without it —
  "advertise, as this name" is a single intent.
* **A field the other table owns is refused, not ignored**, with a sentence naming
  the route that takes it. Both routes accept both name shapes for exactly this
  reason: the alternative is serde's list of one candidate.
* **Names are refused, never trimmed into something else.** MeshCore's
  `isValidName` forbids `[ ] \ : , ? *` and its advert data **strips** them, so
  accepting one would mean the file says a name and the air carries another;
  `advert_api::check_advert_name` refuses instead, at 31 bytes for the same reason
  (MeshCore truncates there, so the tail would be invisible). Meshtastic's caps are
  firmware's — 24 bytes for `long_name`, 4 for `short_name` — and a name we could
  not broadcast whole is worse than a refused request. An empty value of any of them
  is refused: omit the field to keep the file's own, or the default.
* **Each broadcast table defaults to the cadence its own protocol ships with**,
  not to one number chosen here:

  | table | default | where it comes from |
  |---|---|---|
  | `[mc_advertise]` | **169 200 s (47 h)** | `_prefs.flood_advert_interval = 47` in MeshCore's own repeater (`examples/simple_repeater/MyMesh.cpp:905`) |
  | `[nodeinfo]` | **10 800 s (3 h)** | `default_node_info_broadcast_secs 3 * 60 * 60` (`src/mesh/Default.h:34`) |
  | `[position]` | **43 200 s (12 h)** | `default_broadcast_interval_secs IF_ROUTER(ONE_DAY / 2, 60 * 60)` (`Default.h:20`), the router arm |

  `MC_ADVERTISE_DEFAULT_INTERVAL_S`, `NODEINFO_DEFAULT_INTERVAL_S` and
  `POSITION_DEFAULT_INTERVAL_S`; `default_interval_for_kind(kind)` answers them by
  the kind spelling `POST /api/config/identities` carries, and `interval_default_s`
  serves the same function, so a refusal, a generated `[[identities]]` row and the
  dashboard's preset cannot disagree about what "the default" is. A file's own
  value always outranks a default. One gap worth knowing: a shipped MeshCore
  repeater runs **two** advert timers — a zero-hop local advert every 2 minutes
  (`MyMesh.cpp:904`) beside the 47 h flood advert — and this daemon schedules only
  the flood frame, which is the honest reason an operator may want a faster value
  than the default.
* **`interval_s` has a floor per air** (`ADVERT_MIN_INTERVAL_S` 60,
  `NODEINFO_MIN_INTERVAL_S` 3600, `POSITION_MIN_INTERVAL_S` 1) and one 30-day
  ceiling (`MAX_INTERVAL_S`): a signed
  identity frame more often than the floor is channel filler, and 30 days is `off`
  with extra steps. The route refuses first, in `plan()`, quoting the range and the
  default the file would have used; `Config::validate` holds the same floor for a file
  edited by hand, so startup refuses what the route refused. The same three numbers
  are served beside each table in `GET /api/config/effective` as `interval_min_s`,
  `interval_max_s` and `interval_default_s`, so an editor cannot offer a value the
  route will refuse — see *The `effective` object*.
* **`slot` is judged by `Config::validate`, not by a lookup here** — which means it
  is judged *when the table is enabled*, because that is when the air matters. An
  advert aimed at a Meshtastic slot, or a nodeinfo aimed at a MeshCore one, is a 400
  that names the slots which are the right air (fact 30's deafness, this time pointed
  at TX), and so is either one naming a slot the plan has no row for. While the table
  is still off the same value is **written**: an operator about to add the MeshCore
  slot should not have to do it in two requests. A moved `slot` on a `[nodeinfo]` no
  plan row matches earns one `warnings` line saying the schedule will not run until
  the plan gains it; a value that did not move earns nothing.
* **Enabling `[nodeinfo]` inherits `[channel]`'s requirements.** The published `User`
  is encrypted like every other Meshtastic send, so a candidate with no `[channel]` is
  refused — there would be no hash for its header and no key for its payload — and a
  `psk_b64` that does not decode is refused at the same point. That is the one
  key-shaped check `Config::validate` still makes, and it can only fire when this table
  is enabled: key usability otherwise belongs to startup, which is where a placeholder
  PSK in a committed example gets its warning.
* **In a `[[radios]]` fabric both tables must name `slot`** while enabled: each radio
  would otherwise default to *its own* first slot on that air and put one identity out
  N times, which is a self-inflicted duplicate.
* **`key` is a filesystem path.** It is served back on purpose — an operator needs to
  see which file this node's name lives in — and moving it earns a warning, because
  the node id is derived from the key itself (MeshCore's stamp is the public-key
  prefix, Meshtastic's node number is `crc32(pubkey)`): peers that met this radio
  will see a second node.
* **`disable` on a file with no such table is not a change**: an absent block *is* the
  default, which is disabled. That answers `200` with `changed: false` and a `note`
  saying so, rather than reporting a change and asking for a restart over a value
  that did not move. Nothing is written, so there is no `.bak`.
* **Disabling adverts can be refused by the relay.** With `[mc_relay] enabled` and
  `path_hash = "auto"`, our flood-path stamp *is* the advertising identity's key
  prefix (fact 29), so switching adverts off would silently destroy the relay's
  stamp. `Config::validate` refuses the resulting file, and the route answers the
  `400` that carries — with `new_toml` and the diff, because that is the text to fix,
  and the file is left byte-identical.

The order of refusals is a decision. Body rules (`advert_api::plan`) are answered
before the file is opened at all, so a request that cannot be honoured does not
depend on what the file happens to say. After that, **a file that no longer parses
is answered before any rule that reads values out of it** — that is true whatever
this request asked for, and the alternative is a stale browser tab reading as "there
is no `[mc_advertise]` block" while the real problem is unreadable bytes.

| status | when |
| --- | --- |
| `400` | the body, a name, an interval, a slot, or `Config::validate` on the candidate. A validation refusal still carries `new_toml` and `diff` |
| `409` | this run has no config file to write; the file on disk no longer parses; the table is an inline table, an array of tables, or not a table at all |
| `500` | the write itself failed |

A successful answer (`advert_api::finish`, one builder for the written path and the
no-op path so the two cannot disagree about what their flags mean):

| field | meaning |
| --- | --- |
| `table`, `action` | which table was written, which action was performed |
| `written`, `backup` | the file and its `.bak`, or `null` when nothing was written |
| `changed` | whether a value actually moved. `false` means no write and no `.bak` |
| `restart_required` | `false` only when nothing moved **and** the run is armed from exactly this text; a file already ahead of the run has a restart pending whatever this request did. It is `true` even in the answer that started the reload, because the answer is written before the loop leaves |
| `restarting` | whether **this write** parked the reload that arms it (see *Write, and it applies itself*). Every route takes `restart` and defaults it to `true`; the three cases that answer `false` are `changed: false`, `"restart": false`, and a `[[radios]]` fabric run, which refuses to re-exec the one process serving every board. `POST /api/config/password` has neither field: it swaps the live credential instead of reloading |
| `matches_running` | that same comparison, `null` when the run has no file behind it |
| `new_toml`, `diff` | the candidate and its unified diff — **scrubbed** of every secret either text contains |
| `warnings` | one list, in the order it is built: what `check` found in the candidate (a receive window that cannot complete a frame), then what the action does to the air in the operator's terms (`action_warnings` — a moved key path, a slot the plan has no row for), then the write's own note (a tightened file mode) |
| `note` | **one short clause**, because `restart_required`, `changed`, `restarting` and `matches_running` are the fields a machine reads and a note that restates them has to be read past to reach what is new. A write that parked a reload answers the single word `restarting` — a box that says the run is reloading and then promises `restart to apply what changed` is the daemon contradicting its own spinner, which is what the operator's 2026-12-11 complaint was about — and every clause below is what a **staged** write answers instead. It names what the restart does, in the card's own words: `restart to start broadcasting` / `stop broadcasting` / `apply what changed`, and for `[position]` `restart to start broadcasting the position` / `stop broadcasting the position` / `apply the new position`. A `disable` of an airframe this run **is** broadcasting appends that run's own countdown — `— until then, the next frame goes out in 52 s`, `— this run's next frame is already due`, `— nothing has gone out in this run yet` — because the write cannot stop the frame already timed; the clause is phrased as a consequence of not having restarted yet, because the old `next frame due in 52 s` beside `stop the schedule` read as the daemon promising two opposite things in one line (operator report, 2026-12-11). A run with no scheduler for that airframe (a monitor run, a fabric radio whose slots belong to another board) gets the same one clause — the unarmed fact belongs to the card's not-armed badge and the startup banner, and the operator's second report on 2026-12-11 called `; nothing is scheduled in this run` "does not help the user". When nothing moved: `The saved configuration already matches.`, or, for a `disable` of a table the file never had, `already off — the file has no [mc_advertise] block`. On the dashboard these routes render as **`Config updated`** — `No changes` for a write that moved nothing — and a write that parked a reload adds a live `Applying changes…` → `Applied` line instead of a clause or a button; the `Restart daemon` button stays only where the daemon did **not** park one (a staged write, a `[[radios]]` fabric) |
| `planned` | the table as this file will arm it after a restart — `config_api::summary`'s own view, not a second spelling of the same four facts |

`new_toml` and `diff` are scrubbed because an appended block lands at the **end** of
the file, where a `[channel]` table written last has its `psk_b64` inside the diff's
three context lines: without scrubbing, turning on an advert would print the PSK.
The file gets the real bytes.

**`[web] key_edits` does not gate these routes**, and that is deliberate. That gate
exists because a PSK typed into a browser crosses the wire in cleartext; nothing here
crosses the wire that is a secret — a name, an interval, a slot name, a path. A
credential gates the write — the admin password, the only one there is —
which is the bar `POST /api/config/apply` already holds and that route can rewrite the
whole document, keys included.

**There is no `action = "remove"`.** These tables' schedules live in `[state]`'s file
and their identity seeds beside it; deleting the block would leave both behind and
lose the operator's name and interval with them. `disable` says what it means —
`enabled = false`, everything else kept — and deleting a block from one's own file is
what `/api/config/apply` is for.

What the routes never do is start a schedule from the request itself. They write
the file and park the cooperative reload that arms it (`restarting`), like
`/api/config/slots` and `/api/config/channels`: a schedule
started mid-run would be a second owner of the transmit path, and both schedulers
keep state that a mid-run start would silently reset — a MeshCore re-advert must
carry a **strictly newer** timestamp or every peer drops it as a replay (fact 23),
and a Meshtastic one must carry a fresh packet id or a peer's dupe cache eats it.
The reload keeps both: the fresh process restores the schedulers' `[state]`
bookkeeping before it arms anything.

### The message bus — `[mqtt]`

```sh
curl -s localhost:8080/api/config/effective | jq '.data | {mqtt_file, mqtt_effective}'
# One protocol's topics:
curl -s -X POST localhost:8080/api/config/mqtt -H 'content-type: application/json' \
     -d '{"meshtastic":{"topic_root":"msh/US/NY"}}' | jq '.data | {changed, restart_required, diff, note}'
# MeshCore on a broker of its own, at its own QoS on its own timers — and `{"meshcore":{"url":""}}`
# gives it back the shared `[mqtt] url`:
curl -s -X POST localhost:8080/api/config/mqtt -H 'content-type: application/json' \
     -d '{"meshcore":{"url":"mqtt://mc-broker:1884","qos":1,"metrics_interval_s":0}}' \
     | jq '.data.effective.meshcore | {broker, qos, metrics_interval_s}'
# A broker key at the top level is refused by name, with the object it moved to:
curl -s -X POST localhost:8080/api/config/mqtt -H 'content-type: application/json' \
     -d '{"url":"mqtt://127.0.0.1:1883"}' | jq -r '.error'
```

**A broker is a protocol.** Each airframe is its own MQTT connection, so the keys
that describe a connection — `url`, `username`, `password`, `password_env`,
`qos`, `keepalive_s`, `status_interval_s`, `metrics_interval_s` — live inside the
`"meshtastic"` and `"meshcore"` objects and are written to `[mqtt.meshtastic]` /
`[mqtt.meshcore]`. So is the per-airframe shape: `topic_root`, `client_id`, plus
Meshtastic's own `encryption` and `gateway_id`. **The top level of the body keeps
`enabled` and `plaintext`** (the first starts both sessions, the second decides
whether a MeshCore row carries decoded text — neither is about how a socket is
dialed), and naming one of the eight moved keys there is a `400` that names the
object it belongs in. The file still *honours* them at the top level as the
defaults both protocols inherit, so an existing one-broker file needs no edit;
this route simply never writes them, which is why the refusal is where the rule
lives. A top-level `topic_root`, `client_id` or `format` is refused the same way.
There is no `format` key at all: the bus shape follows the airframe.

**A protocol's own slice wins for that session alone**, with the same
normalization and refusals as the table's — a bare `host` becomes
`mqtt://host:1883`, TLS and credentials-in-the-authority are refused, and the
refusal names the key it read (`[mqtt.meshcore] url …`). The fallback is
per key: `url`, `username` and the four tunables inherit `[mqtt]`'s when the
slice omits them, resolved by `qos_for` / `keepalive_s_for` /
`status_interval_s_for` / `metrics_interval_s_for` — the same helpers
`Session::new` uses, so `mqtt_effective` cannot disagree with the socket that
gets dialed. The credential is different: **shadowing**. A slice holding a
`password` or a `password_env` resolves its own chain alone, and the table's pair
never reaches that session; a slice with neither inherits `[mqtt]`'s chain
exactly. `enabled = true` needs a broker *somewhere*, not everywhere — a file
naming only one slice's url is a coherent file, and the other airframe's
`effective` row simply **omits `broker`** and dials nothing until restart. **No
answer carries a credential**: which chain a protocol's password comes from is read
from `mqtt_file`'s own `password` (`{set, len}`) and `password_env` (a name) per
protocol, and why a run cannot connect is `/api/status`'s `mqtt.<protocol>.last_error`.

**There is no `action`, and a key the body omits is a key the file keeps.** That is
the whole shape of the route: `password` absent means the file's own password stays
as it is, `password: ""` removes the key, and a body that moves nothing is a `400`.
A page that round-tripped a whole table would have to be handed the password to
preserve it, and this route is the one place in this API that is allowed to receive
a credential.

**A password write does not leave a dead `password_env` behind.** The variable
wins while it is set — `password_env` outranks `password` — so a password written
behind a name whose variable is **not** in this daemon's environment removes that
name in the same write, through the one write path, and says nothing: the card's
own state line and the file are the receipt. A body that sets or removes the name
itself is left to the operator: naming an unset variable behind a stored password
proceeds (the run falls back to the stored password and says so at startup), and
with nothing stored the name is **written, not refused** (operator instruction,
2026-12-20: the password is a config field, not an env requirement) — the session
simply carries no credential until one is stored or the variable appears. When the
variable **is** set, the name stays. The same two rules apply **per slice**: a
`{"meshcore":{"password": …}}` write removes a dead `[mqtt.meshcore]
password_env` in the same write, and a slice `password_env` naming an unset
variable with no slice password stored writes the name and resolves to no
credential — because a dead name behind a new password is the same dead button
whichever broker it pointed at.

**Everything the file does not state stays unstated.** The rewrite touches only
keys the request carries, so posting back what `GET /api/config/effective` answered
does not turn the build's defaults into operator-written keys. `encryption` is the
exception in the *form*, not the file: a switch must display one thing, so it shows
`true` and the field is tagged `not in the file` — and the tag is what stops an
untouched Save from claiming a key nobody wrote.

**A refusal quotes the file's own address, never its credential.** Each rule exists
because a mistake here costs an operator the bus with no explanation:

| Refused | Because |
| --- | --- |
| `mqtts://`, `ssl://`, `tls://`, `mqtt+tls://` | this build has no TLS, and it will not silently downgrade to plaintext on the way to a broker that wanted TLS |
| a URL with `user:pass@`, or a URL path | a password in a URL is echoed in the startup line and in any error naming it; a broker address has no path |
| a **top-level** `url`, `username`, `password`, `password_env`, `qos`, `keepalive_s`, `status_interval_s` or `metrics_interval_s` | each moved into a protocol's own object; the refusal names the key and both objects, and writes nothing — the file keeps honouring them as inherited defaults, so this is the only place the rule can be taught |
| `qos` other than `0` or `1` (the table's or a protocol's), a `format` key, `status_interval_s = 0`, a `keepalive_s` over 65 535 | a broker that refuses the CONNECT says nothing useful about why; startup says it instead, and a `400` says it sooner |
| `encryption` or `gateway_id` inside `"meshcore"` | the JSON rows have no firmware contract: no encryption switch, and no `2/e/` topic for a gateway id to hang on |
| empty / `+` / `#` / `$`-prefixed `topic_root` | those are not topic levels — one of them is a wildcard, one is reserved for the broker |
| a `gateway_id` that is not a node number | it is the last level of every uplink topic; a typo silently drops every frame into a topic nobody subscribes to |

An unset `password_env` is deliberately **not** on that list: the credential chain
never refuses (operator instruction, 2026-12-20) — it falls through to the stored
password and then to no credential, and a broker that requires one says so on the
bus row.

**`[web] key_edits` does not gate this route** (operator decision 2026-12-20): a
broker password is written by whoever the API's credential admits, from loopback
or the LAN alike — a LAN dashboard refused `ssh -L` or `key_edits = "any"` as the
price of setting its own broker's password is a dead end, and on a credentialed
run the credential already guards every write. The gate keeps guarding the
channel key writer, the one secret that decrypts air traffic; this route's secret
rule is the write-only one instead — no answer ever carries the value. A file
that no longer parses is a `409` **before** any value rule, so a stale browser
tab reads as a parse refusal instead of overwriting a hand edit.

**`GET /api/config/effective` answers `mqtt_file`**, the file's table read from disk
for the same reason `channels_file` exists: the route writes and answers
`restart_required`, so the editable half is the file's and `GET /api/status`'s
`mqtt` is the run's. It echoes **only the keys the file has** — a key the file omits
is absent here, not filled in with a default — rewrites `url` to
`mqtt://host:port`, drops a literal `password` key and always appends `password` as
`{set, len}` or `null`, and answers `unparseable: true` for a URL it cannot read.
The two airframe slices answer as nested objects (`mqtt_file.meshtastic`,
`mqtt_file.meshcore`), each carrying the keys the file states plus
`topic_root` defaulting to what a restart would arm; `password_env` stays visible:
it holds the *name* of a variable, which is the thing an operator needs in order to
export it. A slice that names **its own broker** answers `url` the same way the
table's does — parsed, or `unparseable: true` — and `password` as `{set, len}` or
`null`; an absent `url` is the answer for a slice that inherits the shared broker,
never a filled-in default.

The reply carries `effective` — per airframe, the file's table re-read after the
write, with the derivation the form cannot do: `broker` as `host:port` — **the
broker that airframe's session would dial**, its slice's url when it names one and
the table's otherwise — and on the Meshtastic row the `example_topic` a heard frame
would go to and a `gateway` resolved through the fallback chain. `bus_now` is the
**run's** two rows unchanged — proof the write did not touch them — and the `note`
is one short clause — `restarting` when the write parked the reload, otherwise
naming what the staged restart does: `restart to apply — this run
publishes meshtastic + meshcore to 192.0.2.10:1883` when the connected sessions
share one broker, `… publishes meshtastic to 192.0.2.10:1883 + meshcore to
192.0.2.11:1883` when they do not, `restart to apply — this run asked for a meshcore
bus and has none` (a configured session that is not connected), or `restart to
apply — this run publishes nothing`, each extended `; Meshtastic still needs a
gateway id` when the written table resolves no gateway id. A no-op answers `the
file already said this`. **Why** a bus is down is not in the note: it is the
`last_error` of the per-airframe `bus_now` row — kept through a reconnect — and
`/api/status`'s `mqtt` block carries the same rows.

### Changing the admin password — `POST /api/config/password`

The one write whose subject is the credential the request is gated by, and that
fact shapes all three of its rules (`web/password_api.rs`). Body
`{"current": "…", "password": "…"}`:

```sh
# First password on a daemon that has none: `current` is refused there, not
# ignored — there is nothing to confirm, and accepting one would be theatre.
curl -s -X POST localhost:8080/api/config/password -H 'content-type: application/json' \
     -d '{"password":"first-secret"}' | jq '.data | {written, password_set, restart_required}'

# A change: the body must also carry the password in use now.
curl -s -u admin:first-secret -X POST localhost:8080/api/config/password \
     -H 'content-type: application/json' \
     -d '{"current":"first-secret","password":"second-secret"}' \
     | jq '.data | {changed, backup, restart_required, now_enforced, diff}'
```

* **`current` is required whenever a password exists, and refused when none
  does.** A header that got the request in proves the caller held the old
  password *at some point*; it does not prove the person holding a signed-in
  browser also typed the one they are replacing. A hijacked session must not be
  able to take the daemon over quietly, so the body confirms it. On a first-run
  listener there is no old password to know, and a `current` there is a mistake
  rather than a formality — `400 no_current_needed`.
* **It is the one config write here that answers `restart_required: false`,** and
  the only one that takes no `restart` field and answers no `restarting`: a
  schedule, a slot plan or a broker belongs to the scan loop, which those writers
  leave and come back from. A password belongs
  to the **listener**, and leaving the listener stale would either lock the operator out
  of a live daemon or leave it accepting a password the file says is gone. So the
  order is hash → validate the candidate → write the file → swap the verifier
  (`Api::set_admin`), and the swap happens only after the file says so: a crash
  between the two cannot leave a listener whose credential no file describes.
  `matches_running` keeps its usual meaning (file vs the text this run loaded) so
  it is `false` on a real change — the file is ahead by exactly this line — and
  the `note` is what stops the two flags reading as a contradiction.
* **The password and its hash are never echoed.** The value lands in a key named
  `admin_password_hash`, which every writer's scrubber already classifies as a
  secret, so `new_toml` and `diff` carry `[redacted]` on that line. The route
  hashes with `crate::auth`'s Argon2id — the same parameters
  `rustrepeater passwd` uses — so a password set from a browser and one set from
  the CLI are indistinguishable in the file.
* **Six characters is the floor** (`MIN_PASSWORD_LEN`). Not a strength policy: a
  five-character password on a listener that may be bound to `0.0.0.0` is a
  mistake rather than a preference. `rustrepeater passwd` has no floor, because
  that path is the scripted one and this is the human one.
* **A password the file already accepts is not a change.** `changed` from a text
  diff cannot answer that — hashing the same password twice mints a fresh salt, so
  a byte comparison would report a move in a file whose meaning is identical and
  roll a `.bak` on every repeated click. So the question is asked the way a
  verifier asks it (does the credential in the file accept this password?), before
  the KDF runs, which is also why a duplicate `POST` costs nothing. It answers
  `written: null`, `changed: false`, no `.bak`, and arms the listener with the
  file's hash if it was not already armed.
* **The file it writes must exist.** A `--config`-less run (or a fabric radio whose
  config was derived, not read) answers `409 no_file` saying to run
  `rustrepeater passwd <config>` against the file it starts from, instead of
  pretending to write one.
* **`[web] key_edits` does not gate this route**, and no gate could: the credential
  is in the body, so the caller proves knowledge of it rather than proving where it
  sits on the network. A loopback-only run can therefore set its first password
  from its own dashboard, which is the first-run step.

| field | meaning |
| --- | --- |
| `written`, `backup` | the file and its `.bak` (both `0600`), or `null` when nothing was written |
| `changed` | whether the credential actually moved. `false` means no write and no `.bak` |
| `password_set` | the file now states a password — true on every `200`, including the no-op |
| `now_enforced` | the running web listener uses the new password **now**: the verifier was swapped in this same call, so nothing waits on a restart |
| `restart_required` | `false`, always: the credential belongs to the listener, and the listener was moved |
| `matches_running` | file vs the text this run loaded — `false` after a real change, `null` with no file behind the run |
| `new_toml`, `diff` | the candidate and its unified diff, with the hash line as `[redacted]` |
| `warnings` | what `check` found in the candidate, then the write's own notes: a tightened file mode, or a cleartext `admin_password` line removed |
| `note` | one clause: a write answers `The running web listener now uses the new password; sign in again with it` — which is also why `matches_running` is `false` without anything being pending; a no-op answers `{the config file's path} already has this password` |

| status | when |
| --- | --- |
| `400` | `unknown_field` (an unknown key — a client that posts `new_password` and gets a `200` would believe the password changed), `need_password`, `no_current_needed`, `too_short`, or any `Config::validate` refusal on the candidate (`invalid`, which still carries `new_toml` and `diff`) |
| `401` | `need_current` (a password exists and the body did not carry it) or `bad_current` (it did, and it is not the one this daemon has) |
| `409` | `no_file` (this run started from no config file), `unreadable` (the file on disk is gone or no longer parses — answered **before** any value rule, so a broken bracket three tables earlier is not blamed on `[web]`), `not_a_table` (`[web]` is an inline table or not a table at all) |
| `500` | the write itself failed |

Measured against a live sim daemon: setting a first password with no `current`
creates it and answers `restart_required: false` + `now_enforced: true` with the
file at `0600`, a `.bak`, and `[redacted]` in `new_toml`/`diff`; `need_current` and
`bad_current` answer `401`; after the change the old password is `401` and the new
one `200`; repeating the same password answers `written: null`; a five-character
password is `too_short`; an unknown field is `unknown_field`; a restart loads the
written hash.

The route cannot lock out a container by accident, but it can **shadow** one:
`Web::resolve_admin_secret` puts the file's hash ahead of `admin_password_env`, so
a password set from a browser outranks the variable compose passes through, and it
survives a `--force-recreate`. `container/README.md` has the one-line remedy
(delete `admin_password_hash` from the mounted file).

## `GET /api/events` — the live stream

A websocket. Frames are JSON objects; `kind` says which:

| Frame | Meaning |
| --- | --- |
| `{"kind":"hello", version, commit, commit_full, tag, built_epoch, libs, radio, mode, filter}` | sent on connect — the build facts travel with it, so a client that stays connected across a restart reads the new build from the new hello |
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

## The snoop feed — `GET /api/snoop` and `GET /api/snoop/events`

`/api/packets` is the event ring: 200 formatted lines, right for "what just
happened" and useless for "show me every message of the afternoon". The snoop
ring is a second, larger ring (`SNOOP_CAP = 5000` rows) whose entries are
**fields, not prose**, because the page has to sort by source, name the channel
a frame was addressed to, and show plaintext only where a channel actually
opened the frame.

```sh
curl -s 'localhost:8080/api/snoop?n=20' | jq '.data.events[0]'
curl -s 'localhost:8080/api/snoop?protocol=meshcore&decoded=1&since=400' \
     | jq '.data | {cursor, truncated, count, retained, heard}'
```

One row, as the receiver built it:

| Field | Meaning |
| --- | --- |
| `seq`, `ts` | the snoop cursor (1-based, its own — *not* `LogEvent::seq`) and the unix second |
| `protocol`, `slot` | which airframe parsed it and **which slot in the plan heard it** — the source the page leads with |
| `kind` | the semantic bucket: Meshtastic `text` \| `position` \| `nodeinfo` \| `routing` \| `telemetry` \| `traceroute` \| `waypoint` \| `admin` \| `packet`; MeshCore `text` \| `advert` \| `frame`. What the port/frame *is*, not whether a channel opened it — a `POSITION_APP` is `position` whether or not a key decrypted it. It is a **bucket**, so MeshCore's two kinds of text — a `GRP_TXT` broadcast and a `TXT_MSG` direct message — are both `text` and only `packet` separates them |
| `packet` | firmware's exact type label: a Meshtastic `PortNum` enum name (`TEXT_MESSAGE_APP`, `POSITION_APP`, `TELEMETRY_APP`, …) or a MeshCore `Frame::type_name()` (`GRP_TXT`, `ADVERT`, …). Absent when the frame could not be decoded far enough to know |
| `preview` | one line of human-readable content, and never binary: the text of a text port, coordinates for a position, a name for a nodeinfo, `acknowledgement`/`error: …` for routing, or an explicit `TELEMETRY_APP · 24 B — payload not decoded by this daemon`. A MeshCore **TRACE** always gets one: the trace tag, the levels the header path carries, the hop list the originator aimed (each byte named only where an identity resolves it) and **`ends here`** when that list runs out at this repeater — the destination arm of `Mesh::onTraceRecv`, which for a repeater has no reply, so the record is what it owes. Absent when there is nothing honest to say |
| `decoded` | an armed channel opened it (plaintext follows); an advert is deliberately *not* `decoded` — its payload was read, not decrypted. A decoded non-text port (position, telemetry) still has `decoded: true` because a key opened the frame, but no `text` |
| `dup` | a repeat hearing of something already seen; kept, because a hearing is a fact |
| `channel`, `channel_hash` | the configured name when the frame decrypted, and the hash that is on air. A Meshtastic row has `channel_hash` as soon as the header parsed and `channel` only once the PSK worked |
| `from`, `to`, `id`, `portnum` | Meshtastic addressing, when the header parsed |
| `name` | MeshCore advert's claimed name, or a Meshtastic `NODEINFO_APP` long name. A claim — the signature is not verified here |
| `path`, `hops`, `route` | MeshCore flood path as hex, its count, and the route flags. On a Meshtastic row `hops` is the header's remaining `hop_limit` |
| `hop_start` | Meshtastic only: the hop limit the frame began with. `hops` counts down and this does not, so `hop_start − hops` is how many relays it has crossed — the same pair `/api/nodes` derives `hops` from |
| `mc_dest_hash`, `mc_src_hash` | MeshCore **unicast** only — `REQ`, `RESPONSE`, `TXT_MSG`, `PATH` — whose payload begins `dest_hash(1) ‖ src_hash(1)` in the clear, ahead of the MAC and encrypted data (`Mesh::onRecvPacket`, `mc:src/Mesh.cpp:130-137`; MeshCore's own logger prints the same pair as `[src -> dest]`, `mc:src/Dispatcher.cpp:231-233`). They are **hashes, not node ids**: a node's is the leading byte(s) of its public key, so a peer can only be named against an identity this daemon holds, and a repeater with no pairing holds none. Absent for every other frame type — a group text's first byte is a *channel* hash, and reading it as a destination would invent a peer on every frame |
| `mc_framing` | gap 13's cleartext header for the payload types whose first bytes are **not** a channel or an address: `{"type":"ack","crc":…}`, `{"type":"multipart","remaining":…,"inner":…}`, `{"type":"control","sub":…,"wants_release":…}`, `{"type":"group_data","channel_hash":…,"sealed_len":…}`, `{"type":"too_short","needs":…}`, and for a trace `{"type":"trace","trace_tag":…,"auth_code":…,"path_sz":…,"entry_bytes":…,"targets":…,"levels":…,"terminates":true}`. `targets` counts the hop entries the **originator** listed at the end of the payload, `levels` counts the SNR bytes in the header path, and **`terminates: true` means the hop list has run out at this hop** — this repeater is the trace's destination. Every field is public air, which is why it is served |
| `text` | the real plaintext, only where the payload *is* text (a text port, or a MeshCore group text whose MAC verified). Never a lossy rendering of a binary payload |
| `rssi`, `snr` | the chip's own measurement, **absent** when `GetPacketStatus` failed — a failed read is never stored as 0 dBm |
| `tried_default` | `true` when no armed key opened the frame **and** the airframe's published default key did not either (see *The published default keys*). Absent/false otherwise, so a row that was simply never eligible does not read as a refusal |

Filters are the same on the REST read and the stream, and the server applies
them inside the ring walk, not in the browser:

| Param | Values | Notes |
| --- | --- | --- |
| `since` | cursor | everything after it, oldest first; `truncated` says if the ring already evicted part of that span |
| `n` | 1…5000 | default 200, clamped to the ring |
| `protocol` | `meshtastic`/`mt`, `meshcore`/`mc` | both spellings are accepted — the config and the CLI disagree and both are typed by hand |
| `kind` | `text`, `position`, `nodeinfo`, `routing`, `telemetry`, `traceroute`, `waypoint`, `admin`, `packet`, `advert`, `frame` | the semantic bucket above |
| `packet` | `TEXT_MESSAGE_APP`, `POSITION_APP`, `GRP_TXT`, … | exact match after the value is trimmed; **case-sensitive** (`TEXT_MESSAGE_APP` ≠ `text_message_app`) |
| `decoded` | `1`/`true`/`yes` | only frames a channel opened |

The response also carries `retained` (rows in the ring now), `capacity` and
`heard` (rows ever issued), so a client can tell a quiet afternoon from a ring
that wrapped. There is no filter that would decrypt more, because there is no
key in this process the operator did not put there.

`GET /api/snoop/events` is the same ring as a websocket, with the same contract
as `/api/events` — `hello` (including the filter it accepted and the ring's
`capacity`/`retained`/`heard`, so a client knows what it is looking at before it
asks for anything), `backlog`, `truncated`, `lag`, then **one row per frame** — a
bare `SnoopEntry` (whose own `kind` is the semantic bucket above and whose
`packet` is firmware's label). There is no `kind:"event"` wrapper on a live row,
which is why a row is recognised by carrying `seq` and `protocol` and not by a
control kind the reader hopes no frame ever takes. The ordering problem is
identical: **subscribe before reading the backlog**, follow by cursor, and say
`lag` rather than letting a slow client draw a gap as silence. The dashboard's
retention control (including "all") is a *display* setting in `localStorage`;
the ring is what bounds memory, and `retained` is what the daemon will admit to
holding.

### The packet viewer — `GET /api/snoop/packet/<seq>`

The row says *what arrived*; this says *what it is*. `seq` is the snoop cursor,
and `latest` is accepted in its place so an operator (or a curl) can open the
frame that just landed without reading a number first.

```sh
curl -s localhost:8080/api/snoop/packet/latest | jq '.data.summary'
curl -s localhost:8080/api/snoop/packet/412 | jq '.data.content'
```

It is a reader of the same ring `GET /api/snoop` reads, and of nothing else: not
the radio, not the keyring. **It never decrypts.** A frame the scan loop opened
comes back with its content; a frame it could not comes back with the reason the
scan loop already knew — which key was tried and what hash the air carried — and
no amount of asking this endpoint again changes that.

The reply is the snoop row verbatim (`seq`, `ts`, `slot`, `protocol`, `kind`,
`packet`, `preview`, `decoded`, `dup`, `rssi`, `snr`, `channel`, `channel_hash`,
`from`/`to`/`id`, `portnum`, `mc_dest_hash`/`mc_src_hash`, `text` where the payload
is really text, `len`, `raw_hex`, `plain_hex`, `tried_default`)
plus one `view` object:

| `view` field | meaning |
| --- | --- |
| `summary` | one line that reads as English: `Meshtastic position update from 433A9874 to the broadcast address on default #1 (hash 0x08), 6 relay(s) in`, `MeshCore advert (an identity announcement), 1 relay(s) in (0xb4) — a repeat hearing of a frame already seen` |
| `reason` | **present only when nothing opened the frame**, and every branch names the key that was tried and the hash the air carried — "encrypted" alone sends an operator hunting for a setting they already changed. `tried_default` says whether the published default key was tried too |
| `address` | the header: `from`, `to`, `broadcast`, `hop_start`/`hop_limit`, `relays_in` on Meshtastic; `hops`, `path[]`, `route` on MeshCore, plus `mc_dest_hash`/`mc_src_hash` and a `unicast_note` on the four unicast types. The header is public air, so an unreadable frame still gets its full addressing |
| `port` | Meshtastic only: `{number, name, known, carries}` — `3` becomes `POSITION_APP` with a cited note about what that port carries, from `rustmesh_meshtastic::ports`; an unknown port stays `number: 67, known: false` with no invented name |
| `content` | what it carries, as a tagged object: `kind: "text"` + the string, `"position"` + `{lat, lon, altitude_m, precision_bits, location_source, time}`, `"nodeinfo"` + the claimed `nodeinfo` (`long_name`, `short_name`, `hw_model` and `role` each as `{raw, name}`), `"routing"` (an `error_reason`, a route request/reply, or `{kind: "ack"}` — an empty `Routing` *is* firmware's success ack), `"route_discovery"` + `{route[], snr_towards[], route_back[], snr_back[]}` with node ids as `!aabbccdd`, `"waypoint"`, `"advert"` + the claimed `name`/`node_id`, or `"undecoded"` + a length when the port parsed but this build names no decoder for it. **Absent, not empty**, when nothing opened the frame |
| `content`'s route SNRs | `snr_towards` / `snr_back` are **dB**, index-aligned with the node list beside them, and a `null` at a position is firmware's `INT8_MIN` sentinel — that hop's level was never measured (`insertUnknownHops` pads it, `fw:src/modules/TraceRouteModule.cpp:398-404`) — not a reading of 0 dB and not a gap in our decode. `snr_note` carries the same sentence in the reply. On the wire these are `repeated int32` at quarter-dB scale (`mesh.pb.h:2603-2607`), which is a different shape from the `route` arrays beside them; reading them as `fixed32` returned an empty list on every real frame, because a two-hop SNR run is 11 bytes |
| `request` | **only when the opened `Data` asked for something** — `want_response` set, or a `request_id`/`reply_id` present. `want_response`, `request_id`, `reply_id`, `in_message_dest`, `in_message_source`, `bitfield` and a `note` saying what firmware does with them (`setReplyTo`: `to` = the requester, `request_id` = the request's id) and that **this daemon relays packets but does not originate a new traceroute request** (audit gaps 24/26). The in-message `dest`/`source` are the `Data`'s own fields and are *not* the header's `to`/`from`, which `address` carries; firmware builds a reply from the header's `from`, not from `source`. `bitfield` bit 2 (`is_automation`) is self-reported and the note says so. A plain text packet has no `request` key at all — proto3 never writes a false `want_response`, so absence is the normal case and an empty block would read as a second answer. Only ever present on a frame a key opened: these fields live in the encrypted payload, not the header |
| `path[]`, `path_note` | MeshCore flood path, one hex byte per relay — `"0xb4"`. They are shown **as bytes**: a byte is a relaying node's public-key prefix (fact 29), so it resolves to a node only against an identity this daemon has seen, and that resolution is `/api/nodes`'s `relays[].candidates[]`, not this endpoint's guess. `path_note` says so in the reply. **A `TRACE` is the exception, and it is the whole frame**: its header path holds one **quarter-dB SNR per relay already crossed**, not a hash (`mc:src/Mesh.cpp:61` — "append SNR (Not hash!)"), so a trace's `path[]` reads `"+11.00 dB"` and its `structure[]` names the array `snr_levels`, never `flood_path`. Naming those bytes as relays would invent nodes that were never on the path; the hop list the originator aimed sits at the **end of the payload**, and `mc_framing` counts it |
| `structure[]` | the field tree — Meshtastic's is the protobuf wire tree recursed and named where firmware names a field (`mesh.proto.Position`, `latitude_i`), MeshCore's is the frame's own layout (`structure_note` says it is not protobuf). Numbers stay numbers where nothing names them |
| `caveats[]` | what this reply cannot claim: an advert's id and name are claims because the Ed25519 signature is not verified here (fact 19); plaintext is what *one* key produced |

An evicted `seq` answers **404** with `code: "aged_out"` and the oldest cursor still
held, because the honest answer to "show me frame 12" after the ring wrapped is that
frame 12 is gone, not an empty dialog.

The three things a caller must not do with this: present `content.name` as a verified
identity, show `structure` *instead of* `content` (the operator asked for the
interpretation, and the tree is the fallback), or read an absent `content` as an
empty one — `reason` is the answer, and it is a sentence.

## LoRa PHY failures — `GET /api/phy/failures`

The overview's **CRC/header failures** card opens this bounded diagnostic ring.
It is deliberately separate from `/api/snoop`: a CRC/header error is a hearing,
not a decoded packet, and its bytes must not enter the decrypted feed or the
MQTT uplink. The ring holds 500 records per process and is not persisted.

```sh
curl -s 'localhost:8080/api/phy/failures?n=20' | jq '.data.events[0]'
curl -s 'localhost:8080/api/phy/failures?kind=header' | jq '.data.events[] | {slot,kind,raw_hex}'
```

Rows are newest first. `n` is clamped to the ring; `kind` is `crc` or `header`
(an unknown kind is a 400, not a silent empty history). The envelope also
carries `cursor`, `count`, `retained`, `capacity` and `heard`, so an empty ring
is distinguishable from one whose older records have been evicted.

Each row carries the slot, protocol, IRQ word, buffer-status `len`/`offset`, and
RSSI/SNR when `GetPacketStatus` supplied them. `raw_hex` is every byte actually
read from the FIFO. `header_hex` and `payload_hex` are present only when the
protocol framer accepted the damaged bytes; they are **not plaintext**. For
Meshtastic, a complete 16-byte radio header yields best-effort `from`/`to`/`id`,
hop and channel fields. For MeshCore, a parseable frame can yield its type,
flood path and unicast hashes; those hashes are not node ids. A short frame,
a failed FIFO read, an unknown protocol, or a frame the framer rejects remains
a valid row with `raw_hex` and explicit `caveats` rather than a browser-side
parse or a blank dialog. `from_known`/`to_known` and `from_name`/`to_name` only
say that an address matched a current neighbour row; an announced name remains
a claim, not a verified identity.

The envelope also carries **`sources`** — the tally behind "which node fails
the most": one entry per header `from` across the whole retained ring (the
`kind` filter applies), most-failed first with recency breaking ties, each with
`count`, the `crc`/`header` split, `last_seq`, and the same neighbour-match
`known`/`name` claim rules the rows use. `unsourced` counts the failures that
carry no readable sender — MeshCore frames have no sender at all, and a short
damaged header or a failed FIFO read leaves nothing to read — so the tally can
never silently pass itself off for the whole picture, and `sources_note`
repeats that rule. The overview card's top-source line, the viewer's **Most
failed sources** panel and the Metrics page's source strip all read this one
field; nothing re-derives it in a browser.

The scan loop uses the same buffer-status gate as its existing diagnostic dump.
It does **not** read a header-error FIFO unconditionally: the SX1262 can still
hold the previous frame there (fact 18). When the chip reports no bytes, the
row says `No FIFO bytes were captured` and there is nothing to decode.

`stats.crc_err` remains the total PHY-failure counter for compatibility with
the existing frame identity. `stats.hdr_err` is the header-only subset, and
`/api/metrics` adds `series[].hdr` and `summary.hdr`; the existing `crc` field
is the total, so `crc - hdr` is the CRC/combined trend. The dashboard's
**LoRa CRC/header failures** chart shows that split when the daemon supplies
it and falls back to the total when it does not.

## Noise floor and air condition — `GET /api/noise[?window_s=300]`

Three questions the operator asked that are *not* packet RSSI: what does this
radio see as the background, how far apart are the packets, and how busy is the
channel. `/api/status`'s `signal` block answers "how loud were the frames that
arrived"; this answers "how loud is the air". Both live on the same 4 dB /
−124 dBm histogram grid so a page can plot them on one axis without inventing a
second scale.

```sh
curl -s localhost:8080/api/noise | jq '.data.slots[] | {slot, source: .noise.source, floor: .noise.floor_dbm, margin: .noise.margin_db, busy: .usage.busy_pct, channel_util: .usage.channel_util_pct, tx_util: .usage.tx_util_pct}'
curl -s 'localhost:8080/api/noise?window_s=900' | jq '.data | {window_s, scan_mode}'
```

`window_s` defaults to 300 and is clamped to `1..=900`; the reply's own `window_s`
says what was used, so asking for an hour gets a quarter of one with the truth
printed rather than an error or a fiction. One row per slot in plan order —
`slot`, `protocol`, `freq_hz`, then three blocks, because the three are measured
differently and a single `source` field for all of them would be a lie.

**`noise` — the floor.** `source` is the field that makes the rest readable:
`rssi_inst` is a `GetRssiInst` (`0x15`) read of the idle air, the only one of the
three blocks that is a direct measurement; `heard_frames` is a distribution derived
from frames that arrived, and is therefore an **upper bound** on the floor;
`unavailable` is neither, and there is no number. The scan loop takes at most one
read per second, only while that slot sits in RX with no frame pending — never
inside a dwell's buffer read, because the loop owns the radio and an endpoint that
went and measured on demand would be taking it. `floor_dbm` is the **median** of
the window's samples, so one frame's level cannot drag the floor; `now_dbm` is the
most recent (an instantaneous read has a "now", a distribution does not, so
`heard_frames` answers no `now_dbm`). `min_dbm`/`max_dbm`/`samples`/`hist` are the
distribution, all 16 buckets present with `n: 0` so a chart has an x-axis, and
`last_sample_epoch` says when the block last spoke.

`thermal_floor_dbm` is arithmetic (`−174 dBm/Hz + 10·log10(bw_hz)`) and
`margin_db` is `floor − thermal` to a tenth, so both are labelled arithmetic in the
caveats: the thermal floor **excludes the receiver's noise figure**, which makes
`margin_db` an upper bound on how much of the floor is this radio and its
environment — and no noise figure is published anywhere in this daemon because none
is measured. Measured on the bench: −84 dBm on MT SF11/250 and −98 dBm on
MC SF7/62.5 kHz, ~36 dB and ~28 dB above the arithmetic floor, noise figure plus
environment, with nothing here separating the two (AGENTS fact 43).

An implausible read is **no sample**. Fact 43 measured that opcode 0x15 answers raw
`0xff` (−127 dBm) the moment the chip leaves RX, so `rustmesh_sx1262::rssi_inst_plausible`
(−125…−20 dBm) decides, and a rejected read is counted and named in the caveats
("32 of 462 `GetRssiInst` reads this run were rejected") rather than averaged in.
That is also the difference between "this clone does not implement 0x15" and "the
floor is 0 dBm": the first is `source: "unavailable"` plus a rejected count, the
second would be a number nobody should have to disprove. The CAD plan on the bench
shows the case that matters — `meshcore-us` answered a floor of **−93 dBm** from 40
idle reads in a 300 s window in which it heard **zero frames**: a number on that row
can only have come from the background, which is precisely why the operator asked
for `GetRssiInst` and not for packet RSSI.

**`cadence` — the gaps.** `frames` counts every hearing the PHY reported in the
window (CRC failures included, so it matches `MetricBucket::frames`);
`last_gap_ms`/`median_gap_ms`/`mean_gap_ms`/`max_gap_ms` are the intervals between
them; `gap_hist` is the distribution in fixed labels (`<1 s`, `1-2 s`, `2-5 s`, …),
zeros included. Both caveats are mandatory, and they are why this block is not just
a rate: gaps are measured only while *this slot was listening*, so they are the
interval between frames **we heard**, not between frames that were on the air; and
under a `dwell` plan that listening is time-sliced, so the distribution is partly
our own scan cycle. Under `scan = "cad"` the caveat says what fraction of the window
the slot was probed instead, which is what lets those gaps be read as close to the
true inter-arrival time.

**`usage` — how busy, and the Meshtastic-style window occupancy.** `basis`
says which of two measurements answered. `heard_frames` is
`occupied_ms / listened_ms` — the airtime of frames that actually completed in RX
over the time this slot watched; `cad` is the fraction of CAD probes that found a
preamble, with `cad_probes`/`cad_busy` as denominator and numerator, and both
absent under a dwell plan because a dwell scan issues no probes. They are separate
measurements printed as separate fields, never one number's numerator dressed up
as the other's. `busy_pct` is a **lower bound** under `dwell` — a frame that starts
while another slot is being dwelt on is never counted — and under `cad` it means
"how often the air was carrying something when we looked", where a detection is a
preamble, not a completed frame.

`channel_util_pct` is the same question Meshtastic's `channel_utilization`
answers, computed per slot: `(heard-frame airtime + this radio's own TX airtime) /
the requested window`, where `tx_ms` is the transmit half and `tx_util_pct` is
only that half. **The arithmetic is the same under both bases**, so a CAD run and
a dwell run can be compared on it — what the probes measured stays in `busy_pct`,
`cad_probes` and `cad_busy`. Probes alone do not measure the airtime numerator:
`channel_util_pct` and `tx_util_pct` are absent when the ring has no RX watch,
heard airtime, or TX airtime. A measured CAD row is a **lower bound**, including
the zero-probe fallback, because the plan samples the air rather than listening
continuously. For a dwell row, `lower_bound` is true when more than
`USAGE_EDGE_SLACK_MS` (one 1 s bucket) was unaccounted for. `false` only suppresses
that bookkeeping marker within the tolerance; it is **not** a claim of complete
coverage, and `null` means the utilization itself is unmeasured. The per-second
ring can lose a few hundred ms at a window's edges, which is why the tolerance
exists. A one-slot caveat says that unwatched time is still unmeasured; it does
not blame another slot or claim that only a boundary frame was missed. `tx_util_pct`
is Meshtastic's `airUtilTX` arithmetic over the requested window; Meshtastic
itself uses one hour. Neither is a regulatory occupancy measurement, and no field
here claims to be one. "0 %" and "we did not look" are different answers: an
absent utilization is never rendered as a measured zero.

## Survey run — `GET /api/scan`

A survey run (`scan` mode) walks a set of frequency/SF/bandwidth combinations
instead of the slot plan; the mode is opt-in by how the daemon was started,
and `[survey]` holds its parameter set. This endpoint answers the table the
survey loop has built. The loop owns the radio here too, so nothing samples
on demand: a row is what the survey loop noticed on its own cycle.

```sh
curl -s localhost:8080/api/scan | jq '.data | {mode, phase, targets, quiet_hz, can_start, until}'
curl -s localhost:8080/api/scan | jq '.data.rows[]'
```

| key | meaning |
| --- | --- |
| `started` | unix seconds the survey began; `null` until the loop reports it |
| `phase` | `idle` before the loop starts the survey, `scanning` after |
| `targets` | how many (frequency, SF, bandwidth) combinations this run cycles through |
| `quiet_hz` | the baseline frequency the run rests on between targets |
| `rows[]` | one row per (frequency, SF, bandwidth, airframe) combination visited, in first-visit order |
| `mode` | `run` \| `monitor` \| `survey`, stated by the daemon — a page must not infer it from which fields are set, because a survey that has heard nothing and an idle run answer with almost the same table |
| `can_start` | whether a scan can start from this run as it stands (the grid lives in the config file, so a run whose file has no `[survey]` answers `false`) |
| `resumes` | for a scan run: the mode it returns to when its window closes; `null` otherwise |
| `until` | for a scan run given a window: the unix second it ends; `null` when the run was started by hand with no `--seconds` |
| `note` | the honesty caveat, repeated in every answer |

A row counts what the loop did with one combination:

| field | meaning |
| --- | --- |
| `visits` | every cycle the combination was sampled, hit or not |
| `hits` | detections — something was on the air when we looked |
| `decoded`, `crc_err`, `hdr_err`, `timeouts` | the decode attempt's verdict, one counter each; a hit that failed its CRC is still a hit |
| `first_hit`, `last_hit` | epoch-ms of the first and newest detection |
| `last_rssi_dbm` | the newest hit's **arm** level — one `GetRssiInst` read taken on entry to the listen, with no AGC settle, so it is the noise floor the arm happened on, not the level of whatever caused it; `null` when that hit carried no measurement — never 0. The frame's own level is measured but only reaches the `rx-survey` log line (fact 46) |

**Zero hits is not an empty frequency.** Detection is probabilistic and the
run visits each combination once per cycle, so `hits: 0` means exactly and
only "each combination is visited once per cycle; zero CAD detections means only that this run found none, never that the band is empty". The same `note`
travels in every answer, and a page is expected to carry it beside the table —
an operator reading the survey as a spectrum map would be reading a sampling
artefact as a fact about the air.

**A `detected` row is graded against this run's own false-arm floor.** CAD
answers "is the air free" by correlating a chirp against the receiver's own
noise, so every (SF, bandwidth) shape has a hit rate with nothing transmitting —
and the survey already measures it, on the baseline frequency, in the same rows
it uses for everything else. `GET /api/scan` answers it per preset:

| field | meaning |
| --- | --- |
| `floor_pct` | the false-arm rate this run measured at that SF and bandwidth, percent; **absent until a baseline cycle at that shape completes**. A measured `0.0` means "no arms in `floor_visits` visits", which is not the same as no floor — see the bound below |
| `floor_visits` | how many baseline visits it was measured over, so a thin floor reads as thin |
| `above_floor` | whether the row's hit **count** clears that floor; `null` when the floor is unknown, which is a different answer from `false` and must not render as one |

The verdict is a statement about two **counts**, not a comparison of two
percentages, and both counts are thin. The case that forced the first half: a
preset with 3 hits in 13 visits against a 5.6 % floor — a 23 % rate, and a rate
comparison calls that evidence, but 13 visits predict 0.7 arms and cannot tell
0.7 from 3. The case that forced the second: a baseline that had not false-armed
yet, 0 arms in 18 visits, a floor of 0 % and therefore a threshold of 0, so a
single hit anywhere "cleared" it. Zero observations bound a rate at ~3/n, not at
0 (the rule of three), so the floor enters as its **upper bound** —
`(floor_hits + 3) / floor_visits` — and a row clears only when
`hits > expected + 3√expected` against that. A short run does not get to claim
what a long run would, in either direction.

Measured on this bench (fact 46): **4.3–5.6 % at SF7/62.5k and 17–22 % at
SF9/125k**, per visit, with nothing transmitting — which is why the operator's
`0 decoded of 1 hits · 36 visits` and `0 of 26 · 203 visits` are both inside
their floors. The floor is a property of the receiver, not of the band: a
different antenna, front end or environment moves it, so the API quotes the
run's own measurement rather than a constant. Only `heard` — a frame that
decoded — is evidence of traffic.

The reason a floor is needed at all is that `GetRssiInst` on this bench sits on
a **−74 dBm plateau from ~898 to ~926 MHz** that survives the FEM RX enable being
driven low, i.e. it is not coming in through the antenna (`docs/low-level-radio.md`
§13, fact 46). Inside the US band there is no quiet control frequency to compare
against, which is exactly why the comparison has to be made by the run itself.

A coarse row that keeps detecting earns a **refinement tier**: the loop walks
a fine lattice around it — offsets in `bw/4` steps out to ±`step/2`, which
always contains the midpoint between two coarse points — and those points
record their own rows. The measured reason (fact 44): a coarse point half a
bandwidth off-center detects all day and demodulates nothing — the first
trial sat on 906.75/907.0 with the MT air live at 906.875, the exact
midpoint, and decoded zero. The probe measured that off-center air at a 21 %
hit rate with detPeak `sf + 13`, while `sf + 16` — chosen on quiet air
alone — was graded indistinguishable from the floor there (bg_19), so the
survey probes at `sf + 13` and its false alarms are what the baseline rows
price. The energy map re-runs **every cycle** as the second candidate
source (a narrow-band air the coarse probe cannot see still gets refined),
and the sync rotation moves only on detecting arms that produced no frame
artifacts at all — an arm that latched partial decodes is the frequency
skirt, and rotating on it would hand the fine tier a wrong sync word. Rows
persist in `[state]` and a restarted run restores them: a survey
accumulates across bounded runs rather than starting over every
`--seconds`.

### Starting and stopping a scan — `POST /api/scan/start`, `POST /api/scan/stop`

A scan is a **mode switch**, not a radio command, and the endpoints say so in what
they cost: the scan loop parks the request, leaves through its normal exit path
(state flushed, the MQTT publisher's retained `online:false reason:"clean"`
before DISCONNECT), and the process `exec`s itself into `survey <file> --seconds
<window> --resume <mode>` **in the same PID**, so a supervisor sees one continuous
process and systemd's `Restart=` never fires. When the window closes the same
mechanism hands the radio back: `run` (or `monitor`, if that is what was
interrupted). `--resume` is accepted only on `survey` and `spectrum`, and `run --resume` is
refused at startup rather than silently ignored — a flag that does nothing is a
bug waiting to be read as a feature.

```sh
curl -s -X POST localhost:8080/api/scan/start -H 'content-type: application/json' \
  -d '{"minutes": 20}' | jq '.data | {queued, minutes, resumes, written, moved}'
curl -s -X POST localhost:8080/api/scan/stop -d '{}' | jq '.data'
rmesh ctl scan-start --minutes 20    # the same parked request over the socket
rmesh ctl scan-stop
```

The body is optional; `minutes` is clamped to 1-1440 (default 20), because that is
the unit a human picks a scan by and a mistyped number must not park a repeater
for a week — a longer survey is a CLI run with `--seconds`.

**The grid lives in the file, so `start` may write the file.** `[survey]` is a
config table and a run's grid comes from its file; a run started from a file with
no `[survey]` therefore has nothing to walk (`can_start: false`, and
`code: no_survey` from the socket). The HTTP route fixes that the way `/slots`
does: it materialises the grid into the file through `config_api::write_toml` —
the one write path, which owns the `.bak` at `0600` and the file mode — and
answers `written`, `backup`, `diff` and `moved`. Two rules it holds to:

- **Only keys that moved are rewritten**, and only the keys the request named.
  Posting `{}` against a file that already walks a grid writes nothing and does
  not claim to have. A key whose text is unchanged keeps the file's own spelling,
  so `band = [906_000_000, …]` survives its underscores.
- **The candidate goes through `Config::validate` before it becomes the file.** A
  grid outside the synthesizer (the reason `[survey].validate()` exists) is a 400
  that carries the text and the diff, and leaves both the file and the running
  loop untouched.

`rmesh ctl scan-start` deliberately does **not** write: a CLI flag silently
editing the operator's config is a different kind of tool. It refuses with the
same `no_survey` sentence and points at the dashboard.

Three things the answer warns about, because each one surprises someone:

- **`switching: true` means "not yet".** `/api/scan` keeps answering `mode: run`
  for the rest of the dwell the loop takes to leave. The page waits for `mode` to
  move *away from the mode the request was made in*, not for it to match the
  awaited mode.
- **A file with no `[web] listen` serves no dashboard during the scan.** The
  route appends that to its `note` when it can see it is true: `This file has no
  [web] listen, so the scan run serves no dashboard: the page drops and returns
  when {resumes} resumes.` — the resumed mode interpolated —
  onto the scan-start note it follows (`scanning for {mins} min — relaying off,
  back to {resumes} after`).
- **A signal ends the process; it does not pause the scan.** `docker stop`,
  `systemctl stop` and Ctrl-C park the cooperative stop (fact 41), and a scan that
  was asked to stop by a signal prints `not resuming 'run'` and exits instead of
  re-execing into a repeater the supervisor just asked to terminate. A window that
  closes on its own, or a `stop` from the API, is what resumes relaying.

While a scan runs, TX stays refused exactly as in a hand-started survey run:
`POST /api/send` answers `409 code=survey`, the relay queue is disabled, and the
only rows the page shows are the ones the loop measured.


## Metrics — `GET /api/metrics?minutes=`

The engine's counters, bucketed per minute, for as long as the ring is
(`METRIC_CAP = 720` minutes ≈ 12 h; the default window is 60). Every bucket is
a **delta of a since-start counter that `/api/status` also serves**, sampled
when something happens — so a chart and `ctl status` cannot disagree about a
total, and there is no second probe that could measure the same thing
differently.

```sh
curl -s 'localhost:8080/api/metrics?minutes=180' | jq '.data | {window, summary}'
curl -s 'localhost:8080/api/metrics' | jq '.data.series[-1]'
curl -s 'localhost:8080/api/metrics?minutes=60' | jq '.data.buckets[-1].slots'
```

One identity holds across the whole document, and a stacked chart depends on
it: **`frames == mt + mc + crc`**. The per-slot counters count every hearing the
PHY reported, so the frames that never parsed are the third term — not part of
either airframe's share. `mt` is `rx − mc_raw` for exactly that reason: an
earlier draft of it put total RX in that field, and a MeshCore frame then
appeared twice in the same column.

| Field | Meaning |
| --- | --- |
| `window` | `minutes` (buckets returned), `from`/`to`, `retained_minutes` (what the ring holds) and `capacity_minutes` — a young run and a quiet hour look different here |
| `series[]` | the buckets: `minute` (unix minutes), `frames`, `mt`, `mc`, `crc` (total PHY failures), `hdr` (header-only subset), `decoded`, `tx`, `relayed`, `dup`, `drop`, `errors`, `duty_ms`, `neighbours`, and `slots[]` (`{name, rx, tx, noise_dbm, median_gap_ms, busy_pct, channel_util_pct, channel_util_lower_bound, tx_util_pct, …}`) |
| `summary` | the same fields summed over the window, plus `peak_frames_per_minute` and `active_minutes` |
| `slots` | the per-slot rows `/api/status` serves, each with its passive RSSI/SNR histogram |
| `totals` | the since-start counters, so an hour of chart sits next to the whole run |
| `condition` | how far back the per-slot `noise_dbm` / `median_gap_ms` / `busy_pct` / `channel_util_pct` / `tx_util_pct` columns reach (`oldest_epoch`) and what each can and cannot claim — see below |
| `duty`, `slot_order` | TX airtime used/budget, and the plan order the per-slot series is stored in (a renamed or reordered plan cannot shuffle a stack between refreshes) |

Each bucket's `slots[]` row carries the condition columns beside `rx`/`tx`,
from the same rings `GET /api/noise` reads (below). They are the same numbers, not
a second measurement, and they do **not** reach as far back as the buckets do: the
condition rings hold ~15 minutes of per-second rows against this endpoint's 12
hours of minutes, so a minute older than `condition.oldest_epoch` answers `null`.
That is the daemon saying it does not know, which is why the columns are `null` and
not `0` — a chart that drew 0 dBm, 0 % busy or 0 % channel utilization for the
first eleven hours of a twelve-hour window would be inventing a quiet, clean
channel out of a ring that had not started yet. `channel_util_pct` is the
Meshtastic-style window occupancy (heard airtime + our TX airtime / the minute) and `tx_util_pct` its transmit half, the same sum under either
scan basis. Probes alone do not measure it. `channel_util_lower_bound` is `null`
when utilization is unmeasured, true for a measured CAD minute (including a
zero-probe fallback), and true for a dwell minute with more than the one-bucket
edge tolerance unaccounted for. `false` only suppresses that bookkeeping marker;
it does not prove complete coverage.

`decoded` is the one event-driven counter (there is no engine counter for
decrypts, so it is incremented where the decrypt happens) and `neighbours` is a
gauge — the value at the end of the minute, never a delta. Two limits travel
with the numbers:

* The sample is taken when something happens, so movement spread over several
  quiet minutes lands in the minute it was finally observed. A run that hears
  nothing for ten minutes and then one frame shows it at the end of the gap —
  which is when we learned about it, and the only thing a passive reader can
  claim.
* History is **not persisted**. The counters are since-start; subtracting one
  process's totals from another's would print a plausible-looking fiction, so a
  fresh run starts a fresh series.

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
  router owns `/events`, `/snoop`, `/metrics`, `/nodes`, `/map`, `/tx`, `/slots`,
  `/channels`, `/config`.
* A path under `/api/` never returns HTML: unknown `/api/*` is a JSON 404.
* Cache: hashed `/assets/*` files are `public, max-age=31536000, immutable`;
  `index.html` and the fixed-name public files are always `no-cache`, so an
  update is never invisible to a browser holding a stale shell.
* Security headers on every HTML/static response: `Content-Security-Policy`
  with `script-src 'self'` (no inline script), `connect-src 'self'` for the
  websocket, `frame-ancestors 'none'`, `X-Content-Type-Options: nosniff`,
  `Referrer-Policy: origin-when-cross-origin`, and `X-Frame-Options: DENY` on
  the shell. The referrer policy is deliberately **not** `no-referrer`: that
  value breaks the map, because OpenStreetMap's tile CDN refuses a request with
  no `Referer` and answers it with a 200-status "Access blocked" placeholder
  PNG, so the browser reports no error at all. `origin-when-cross-origin` sends
  a foreign host the bare origin (`http://host:port/`) — never a path, never a
  query, so the `?auth=` a websocket handshake puts on a URL cannot leave the machine.
  `style-src` is the one place with `'unsafe-inline'`, because React writes
  `style=` attributes — and an attribute cannot execute. `img-src` is the one
  directive with a **foreign** origin: `https://tile.openstreetmap.org`, for the
  basemap on `/map` and nothing else, which makes the single external dependency of
  the whole dashboard a line of CSP anyone can read (`docs/osm-tile-usage.md`).
* `GET /` and `/openapi.json` stay public (no credential): the contract contains no
  secrets and the dashboard needs to render its own auth gate.

The SPA reads only this API — `/api/*`, the `/api/events` websocket and the
`/api/snoop/events` websocket — and
never touches the radio, never opens the companion socket, never reads the
config file. Secrets stay behind the `/api/config` redaction; the editor is a
paste-a-candidate-TOML box, never a round-trip of the redacted file. The one
key path is write-only: `/channels` can set or generate a channel key and no
page or endpoint can read one back. The one credential lives where its lifetime
belongs: the admin password in `sessionStorage` (`rustrepeater.auth`, so a closed tab
forgets it and a shared browser profile holds no login for a radio that can put a
carrier on the air). It used to have a twin in `localStorage` (`rustrepeater.token`);
that key is gone, and a browser still holding one from an older build simply has
nothing to offer — the page reads only `rustrepeater.auth` and sends only an
`Authorization: Basic` header, plus `?auth=` on the websocket handshake, because a
handshake cannot set a header and the daemon honours a query credential only
on a request that asks to upgrade. Same origin only. The gate has one trigger:
**the daemon refused the credential this page sent** — not "nothing is stored",
which put a second sign-in in front of a browser that was already answering for
itself (see *Authentication*). A refusal records that fact without erasing what
the browser holds — the gate says what is held (`held: admin password`) and only
the explicit *Logout* action drops it, so a
mistyped password cannot silently throw away the credential that used to work. A refusal
of a credential the page has since replaced (a request still in flight when the
operator corrects a password) is a dead request and does not re-lock the page.

### Air activity, snoop and metrics

The overview (`/`) carries an **air activity** row with two pulse marks: one for
a frame heard, one for a frame this radio put on air. Both are first-class,
because a repeater whose RX pulses and whose TX only increments a number is a
box that hides the half of its job that can interfere with someone else. The
marks are driven by the same `/api/events` stream as the event page — RX kinds
fill the first, `tx`/`mc-adv` (the on-air receipts) fill the second, and
`tx-err`/`tx-refused` count as failures beside it, never as a transmit. One
shared trail of the last 24 frames sits to the right (a tall solid mark was
heard, a short outlined one is ours), and `prefers-reduced-motion` turns the
flash into a static dot with the same counts next to it.

Both marks are graded by what *this page has watched happen*. The event provider
publishes `liveFrom` — the highest `seq` it read out of the daemon's ring, whether
from the REST seed, the websocket's `backlog` frame or a resync after `lag` — and
a pulse, a count or a trail mark only includes events above it. That distinction
is the whole design: a page opened half an hour into a run is handed the backlog,
the tail `[state]` restored included, and if that counted as traffic the lamps are
lit before anything has happened on the air. A mark goes dark two seconds after the
frame that lit it, because this bench's air delivers a frame every ~8.5 s at the
median — a lamp lit longer than the gap between frames can never be *seen* to go
out, and that is the only thing on the row which says the radio is still
answering. The counts are therefore "frames this page has seen"; the run's real
totals are the cards above them and the series on `/metrics`.

### Following the live lists

`/events` and `/snoop` keep the newest row in view while the reader is at the
edge rows arrive at — the bottom of the oldest-first console, the top of the
newest-first feed — and stop the moment they scroll away from it. A parked view is
also held still: rows added *above* it are compensated in the scroll offset, so
reading one row while the air is busy does not make it drift. Scrolling back to the
edge resumes on its own, and so does the **Follow live** button, which carries the
number of rows that appeared meanwhile. Nothing in this hides an event: the console
used to have a "freeze" control that kept its own snapshot of the buffer, which is
a second truth about what the daemon logged, and this keeps only the daemon's.

`/snoop` is the live message list: every frame the receiver heard, newest first,
each row naming its **slot** and its channel (hash always, name once a key
opened it), with plaintext only where decryption succeeded and an explicit
"encrypted — no armed channel for hash 0x…" where it did not. It reads
`/api/snoop/events` over the websocket and re-reads `/api/snoop` on a `lag`
frame, so a browser that fell behind says so instead of showing a gap as
quiet. Retention, including an "all" option, is a display choice held in
`localStorage` (`rustrepeater.snoop.limit`); the ring in the daemon is what
bounds memory, and the page prints what the daemon says it holds rather than
what the browser kept. A row opens the **packet viewer** — the same dialog `/nodes`
uses, from the same route — so *heard it → what is it* is one click, and the dialog
says in words why a frame it could not open could not be opened.

`/metrics` is the per-minute view of the counters, with the window picker
(15 min – 12 h) and the charts described under *Metrics* above. It draws only
what `/api/metrics` answers: no client-side extrapolation, no per-minute rate
derived from a gauge, and both of the endpoint's honest limits printed on the
page — because a chart with no caveat on it is a claim. Below the charts is the
**channel-condition panel** (`NoisePanel`), which reads `GET /api/noise` and prints
the floor, the cadence and the usage per slot; the overview carries the same payload
as the compact `NoiseBrief` line beside the activity row. Each block renders its
own `source`/`basis` in words (`idle RX read`, `bound from heard frames`, `no
measurement`) and a value the daemon did not measure renders as *not measured* with
the daemon's own sentence — never as 0 dBm, never as a zero-length bar.

### Neighbours (`/nodes`)

The table is the answer to "what is reachable from here", and the ordering is the
part the operator owns: a picker chooses the key (last heard, direct hear, RSSI,
SNR, times heard, name) and a checkbox pulls nodes we heard **ourselves** —
`hops: 0` on their last frame — to the top regardless of it. The page's subtitle
prints the order in words, so a screenshot says how it was sorted; it used to
claim "strongest link first" while the rows were newest-first, which is the kind
of copy that makes an operator distrust the numbers. Each row still prints its own
hop count and, when the direct hear is older than the last hear, how long ago we
had it direct: a node that moved out of range reads `1 hop · direct 2 h ago`, and
that is a different statement from one never heard without a repeater. Sorting and
the checkbox are held in `localStorage` (`rustrepeater.nodes.sort`,
`rustrepeater.nodes.direct`) because "show me the nodes I can actually reach" is a
preference, not per-run state.

Every row is also a door: it opens the **packet viewer** (`PacketViewerDialog`) for
the last frame heard from that node, and the dialog's own footer offers the two
other frames the row knows about — the one its **name** arrived in and the one its
**position** arrived in — when those cursors are still in the ring. The link is the
daemon's, not the page's: an evicted cursor answers `null` and the button is not
rendered, so the page cannot offer a packet that no longer exists. Below the table
is the **relay table**: one row per path byte seen in front of something, per
airframe, with its hear count, the last frame's RSSI/SNR (that relay's, not the
origin's) and the named nodes it can be, best guess first, each labelled with how
the byte matched. The caption prints `unnamed_matches` as its own sentence, because
"three more nodes match this byte and none of them has ever announced a name" is an
answer and not a gap in the data.

### The map (`/map`)

Leaflet over OpenStreetMap's raster tiles — the one place in the dashboard that
fetches an asset from anywhere but this daemon, and the CSP names exactly one
foreign host for it (`img-src … https://tile.openstreetmap.org`), and the page says
in its own footer that the tiles are OSM's and under their terms
(`docs/osm-tile-usage.md`). It is Leaflet rather than a charting library because
Leaflet draws markers in **SVG by default** (`circleMarker`), which is what this
project's design rules allow, and it does not request images to do it.

* **No position, no marker.** A node whose rows carry no coordinates is *listed*
  under the map with how its position would have arrived (`pos_via`), never drawn at
  `0, 0`: firmware's all-zero `Position` means "no fix", and a dot in the Gulf of
  Guinea is a statement about a node that said nothing. The daemon refuses
  out-of-range coordinates for the same reason, at the boundary where it converts
  each airframe's units.
* **A position is a claim**, so the panel labels every coordinate *stated*, names
  the message it arrived in and prints when **we** heard it — the age is ours, not
  the sender's fix time, and a node that moved does not move until it publishes
  again.
* **Tiles are a toggle** (`rustrepeater.map.tiles`). With them off the same markers
  sit on a plain grid, so a host with no route to the internet gets the nodes and not
  an empty box; when tiles were asked for and did not load, the page says the tiles
  failed rather than implying there are no nodes.
* **The view belongs to the operator.** The map fits itself to the first answer that
  has points and then keeps its hands off the viewport — a map that re-centres on
  every poll cannot be looked at — and `Fit to nodes` does it again on request.
  Markers are click-through to the same node panel `/nodes` shows, and from there to
  the packet viewer.

### The identity summary (overview)

The overview's **Configured identity** row (`ui/src/components/IdentitySummary.tsx`)
is read-only and has three halves — MeshCore adverts, Meshtastic nodeinfo and the
fixed position — because the operator's question is one question: what does this
radio broadcast, and when does it say it next. Editing lives on `/identities`; an
answer that omits the node, the timer or the carrying slot cannot tell a silent
radio from one that was never configured to speak.

* **Two views, and the card says which one it is showing.** What is on air *now* is
  `GET /api/status`'s `identity` block; the interval, carrying slot and channel the
  run armed with come from `GET /api/config/effective`'s `mc_advertise` /
  `nodeinfo` / `position`. The plain keys are the **armed** run; `*_file` is the
  file on disk, which is why the identity editor reads the file half and the
  overview does not invent one from the other.
* **`enabled: true` next to `armed: false` gets a reason**, not a tint: a monitor run
  refuses every transmit, and a fabric radio only carries a schedule whose slot
  belongs to that radio. Either way the card says the schedule shown will not fire.
* **Enable collects a name when the file has none.** MeshCore drops a nameless advert
  and `Config::validate` refuses the file, so the button becomes "Enable adverts…"
  and opens a one-field form rather than letting the operator learn the rule from a
  400. It prefills `[device] name` and says in the same breath that this is a
  starting value, not a value the `[mc_advertise]` block holds — the two airs have
  nothing to say to each other, and prefilling one from the other would put a value
  on air the operator never connected to this table. MeshCore's name rule is checked
  in the browser too, so a banned character is fixed before a round-trip.
* **Every null is given a sentence.** A dash in a table of numbers reads as a zero,
  and `role` on a MeshCore half is a real absence (adverts carry a type, not a role),
  not a missing value. `public_key` is abbreviated in the middle with the whole value
  one click away — it is inside every frame this node sends, so the only reason to
  fold it is that 64 hex characters break a table cell.
* **Nothing on this card is treated as a secret**, because nothing on it is one: `key`
  is a filesystem path and `public_key` is on air. No value goes into a password
  field or into `localStorage`.
* Every write ends in one outcome notice (`WriteOutcome.tsx`) that states
  `changed`, the `warnings`, and the paths of the file and its `.bak` — a sentence
  per fact, so nothing is carried by the tint of the box. A write that parked the
  reload adds one live line rather than a paragraph: **`Applying…`** while the
  daemon is down and **`Live`** when it answers again (`useDaemonRestart` polls
  `GET /api/status`; it never posts `/api/restart`, because the write already
  parked one and a second request is a second radio gap). The title is the
  same two words on every page — **`Config updated`** / **`No changes`** — because
  a card that renames itself per table is the daemon's vocabulary, not the
  operator's.

### The slot editor (`/slots`)

The `/slots` page is the one piece of the dashboard that *edits*: it holds the
scan plan as drafts and writes them through one call.

* **Drafts.** Each slot is held as a structured draft (name, protocol,
  `freq_hz`, `bw_khz`, `sf`, `cr`, preamble, `sync_word`, `ldro`, `dwell_ms`,
  `radio`, `duty_pct`, `role`, `identities`) — exactly the keys a slot block
  carries. An absent optional key stays absent, which is how a sync word that
  follows the protocol (a MeshCore slot never hears with Meshtastic's `0x24B4`)
  and a dwell that follows the slot's own airtime survive an edit. Drafts live
  in browser `localStorage` (`rustrepeater.slots`) between visits, so a page
  reload never throws away an in-progress plan. A draft from storage is badged
  and marked unapplied; a reload re-reads the file on disk.
* **Identity assignment.** The slot owns which identities it carries, in
  `identities` (`[]` = none). `GET /api/config/slots` serves
  `identity_options` (`mc_advertise` on MeshCore; `nodeinfo` and `position` on
  Meshtastic); the picker filters by the slot's protocol. One identity kind is
  carried by **at most one slot** — the scheduler has one timer per kind — so
  toggling it on a second slot **moves** it off the first, and a duplicate in a
  written file is refused. A legacy file's old `[mc_advertise] slot = …` binding
  is still resolved and shown, but the first write of the plan makes the slot
  lists authoritative. Removing a slot drops its identities with it — the
  identity is dormant, never a `Not applied` refusal. The identity page has no
  slot picker and writes no `slot`; it shows `carried by slot X` read-only.
* **Role.** The advanced section holds a `Rebroadcast role` picker over
  `role_choices` from `GET /api/config` — the daemon's own list, not a copy of
  three strings kept here. Its empty option says what it means
  (`plan default — client`), and a file spelling the daemon accepts but the picker
  does not list canonically (`Router-Late`) is matched through the same rule
  `Role::parse` uses, so the operator's value shows as selected rather than being
  quietly dropped: a control that fell back to the plan default would delete the
  key on the next apply. A MeshCore slot gets no picker at all and a line saying
  why, because there is no role for MeshCore air — and if the file already carries
  one, that line names it and says the page leaves it in the file.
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
  the text the operator has to fix.
* **Apply — the same call, now a write.** The route writes the `.bak` and the file
  through `config_api::write_toml`, the same single write path
  `POST /api/config/apply` and the channel editor use, and answers
  `written`, `backup`, `changed` and `restart_required`. A plan that did not move
  answers `changed: false, restart_required: false` and writes nothing, so
  pressing Apply twice is safe. `POST /api/config/apply` remains the writer for
  arbitrary pasted TOML; the slot plan no longer needs it. The UI shows the diff
  before the write and drops the draft afterwards, because the file on disk is now
  the draft. A write that moved the file parks the run's own reload, so the box
  shows `Applying changes…` and then `Applied`; a plan that did not move answers `No changes`
  and costs no radio gap. The running loop never retunes mid-dwell — that is what
  `restart_required` and `matches_running` still answer while the new process is
  on its way.
* **Start from.** The page opens with one button per `GET
  /api/config/slots`'s `starters` — `Meshtastic LongFast`, `MeshCore US
  standard`, `Meshtastic + MeshCore` — already resolved for *this* file, with `keeps 1
  extra` shown when a section like `[mc_advertise]` forced another airframe in.
  A click replaces the drafts with those slots and does **not** write. Apply was
  never gated on Preview: the route validates and refuses, so a first-time
  operator is not blocked behind a second click.

The page shows what the file says next to each slot while the draft matches it
(preamble, sync word, LDRO, dwell, role, window, coverage) — and nothing at all once
the drafts drift, because stale numbers on screen are worse than none. The resolved
role is the one value that is shown even when it did not come from a draft: a slot
that names none says `client · plan`, so "the plan's default" is visibly an
inheritance and not a per-air choice the operator made. The same resolved value is
on the overview's policy card (one row, naming the airs that differ), in each slot
chip there, and under the air it belongs to in `/metrics`; a MeshCore slot says
`none — MeshCore has no roles` in all four places rather than leaving a blank.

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
  operator can compare it with the net's own hash, and one line saying whether the
  run is reloading onto it.
* **Generate** asks the daemon to mint the key. That is destructive for a
  channel already in use — peers on the old key stop decoding — so it confirms
  first and says so in the notice.
* **Rename…** carries no key material. For Meshtastic it says the on-air hash
  moves (name ⊕ key) and names old → new; for MeshCore it says the hash is
  unchanged.
* **Remove** is a confirm that names the consequence in words: the default
  egress moves to the next row — after a Meshtastic `[channel]` remove, the
  built-in `LongFast` row when `[relay] default_channel` is on — or sends wait
  for a row when the table empties. Every action ends in the same outcome
  notice, refetches effective + config, and states `tx_default_changed` when it
  fired.

A `loopback` run is refused with `403 not_loopback` for a network browser; the
page repeats the remedy (an SSH forward, or `[web] key_edits = "any"` on a
network you have accepted), because the alternative is an operator concluding
the button is broken.

`cd ui && npm ci && npm run build` rebuilds the bundle; `cd ui && npm run dev`
serves Vite on 5173 with `/api` proxied to the running daemon (see `ui/README.md`).

## What is deliberately not here

* No live radio control: no tuning, no dwell changes, no CAD sweep. The loop
  owns the chip; a config change is a restart — and a config write parks that
  restart itself (see *Write, and it applies itself*).
* No endpoint measures on demand. `/api/noise` answers what the loop noticed
  while it was watching its slots, and the survey run (`GET /api/scan`) is a
  mode the *loop* runs and reports after the fact — never something a request
  can trigger mid-run.
* No JWT, no sessions, and no accounts. A single-tenant local daemon has no
  session to issue, so the plan's JWT is the documented deviation. What shipped
  instead is one shared credential: the admin password (HTTP Basic, user `admin`
  or empty). It is not required, and a listener that holds none answers every
  request and ignores any credential offered to it — refusing one there would
  claim an authentication the daemon never performed. It used to be two
  credentials, the second a bearer token; that was removed rather than
  reconciled, because two credentials meant two ways to be turned away and one
  login field to offer them in, and a scripted client uses the same password with
  `curl -u`. A session token would buy nothing here either: it is the
  same shared secret with an expiry timer attached, still travelling over a
  cleartext LAN. What the browser-facing half needed was not a better challenge
  but **no** challenge (see *Authentication*), because the page owns the sign-in
  surface.
* No endpoint reads a key. One writes one (`POST /api/config/channels`) and it
  is never served back in any encoding; the read side is a hash, a length and
  whether the value decodes. The same route renames and removes a channel, and
  a Meshtastic rename states that it moves the on-air hash (name ⊕ key) rather
  than doing it silently.
* No secret editor beyond a channel key and the admin password. The MeshCore
  identity seed is minted by the daemon (`[mc_advertise]`), and the node id *is*
  the public-key prefix
  (facts 23/29) — a text field for it would be a way to silently orphan every
  peer's view of who is talking. The two identity routes therefore accept a
  **path** to that seed, and `[web] key_edits` deliberately does not gate them:
  the gate exists to stop a secret crossing a cleartext link, and no secret is in
  those bodies. The credential gate on `/api/*` still covers them — the password,
  which is all this listener holds. Where a secret *is* written (`channels`,
  `mqtt`, `password`) the route is write-only: it never serves the value back, in
  any encoding, and scrubs its own diff.
* No deleting an identity table over HTTP, and no editing one's schedule in place.
  `disable` is the honest action (`enabled = false`, name and interval and key
  path kept, `[state]`'s counters left alone); removing the block would orphan the
  schedule state beside it, and replacing a whole file is what
  `POST /api/config/apply` is for.
