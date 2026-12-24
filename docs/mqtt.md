# rustrepeater MQTT telemetry

A second reader of the same views the dashboard reads, writing to a broker instead
of a browser: `<root>/status` (retained, with a Last Will), `<root>/rx` (the
MeshCore session's JSON rows), `<root>/tx` and `<root>/metrics`. Off unless
`[mqtt] enabled` names a broker. The bus is **per airframe**: one `[mqtt]` table,
two publisher sessions, two topic trees — Meshtastic's is firmware's contract
(a binary `ServiceEnvelope` under `msh/<region>/2/e/…`, what a stock Meshtastic
client or meshmonitor subscribes to), MeshCore's is this project's own JSON rows
under its own root, because the MeshCore reference tree ships no MQTT to follow.
Each airframe may also name **its own broker** — `[mqtt.meshtastic] url` /
`[mqtt.meshcore] url` override `[mqtt] url` for that protocol's session alone
(see *Two brokers*).

Three rules, all of them ones this project already lives by.

* **The scan loop owns the radio.** The publisher thread never touches the chip and
  is never handed frames by the loop: it *polls* the snoop ring, the event ring, the
  counters and the identity view — the same `server::Shared` that `rmesh ctl` and
  `/api/status` read. So a broker that is down, slow or firewalled costs the relay
  nothing: not a frame, not a dwell. The worst it can do is fall behind, and falling
  behind means a bounded ring wrapped, which the publisher reports on the bus as a
  `gap` row rather than passing off as a quiet minute.
* **It needs no web listener.** Polling rather than attaching to the API's fan-out is
  deliberate: `Shared` exists whether or not `[web] listen` or `[server] port` are
  set, so `[mqtt]` works on a headless relay with no HTTP port at all. (It is also
  the only way it *can* work: `Shared::attach_live` is a one-owner cell already
  claimed by `web::start`, and a run with no API has no fan-out to attach to.)
* **Secrets never go on the bus.** `[mqtt]` holds one secret — `password`, or the
  variable named by `password_env` — and it goes into the CONNECT packet and nowhere
  else: never a topic, a payload, a log line or an error string. Decrypted text is
  published only when `[mqtt] plaintext = true`, and the identity key's *path* is
  replaced by a boolean. See *What never goes on the bus*.

## Enabling it

```toml
[mqtt]
enabled = true
url = "mqtt://127.0.0.1:1883"      # or tcp://host:port, or a bare host:port
# username = "rustrepeater"
# password = "…"                    # stored in the file (written 0600); set it on the config screen
# password_env = "MY_BROKER_PASSWORD"  # the variable wins while it is set
qos = 0                            # 0 (fire and forget) or 1 (PUBACK)
keepalive_s = 30
status_interval_s = 30             # how often the retained status is refreshed
metrics_interval_s = 60            # 0 turns the metrics topic off
plaintext = false                  # decoded text stays in the daemon (MeshCore rows only)

[mqtt.meshtastic.air]              # firmware's contract: `msh` by default,
topic_root = "msh"                 # + a region level from the plan (msh/US/…)
# client_id = "rustrepeater-bench-mt"
[mqtt.meshtastic]
encryption = true                  # heard frames go up as the ciphertext they arrived with
# gateway_id = "!aabbccdd"         # who heard it; default [device] node_id
# url = "mqtt://gateway.lan:1883"  # this protocol's own broker (see *Two brokers*)
# qos = 1                          # and its own connection: what it states wins
# keepalive_s = 60
# status_interval_s = 120
# metrics_interval_s = 0           # this protocol's metrics topic off, the other's on
# password_env = "MY_MT_BROKER_PASSWORD"  # shadows [mqtt]'s pair for this session

[mqtt.meshcore.air]                # this project's own JSON rows, own tree:
topic_root = "rustrepeater/meshcore"
# client_id = "rustrepeater-bench-mc"
[mqtt.meshcore]
# url = "mqtt://127.0.0.1:1884"    # this protocol's own broker (see *Two brokers*)
# qos = 1
# keepalive_s = 60
# status_interval_s = 120
# metrics_interval_s = 0
# password_env = "MY_MC_BROKER_PASSWORD"  # shadows [mqtt]'s pair for this session
```

**Every key except `plaintext` may be per protocol**, and each protocol's session
uses only what its own table states, falling back to `[mqtt]` for what it does
not. `plaintext` is the exception because it is about what a MeshCore row
contains, not how a socket is dialed; `enabled` is the other, because it starts
both sessions. An existing one-broker file needs no edit: `[mqtt]`'s `url`,
`username`, credential and four tunables stay honoured exactly as they were, as
the defaults both protocols inherit.

There is no `format` key. The bus shape follows the airframe: Meshtastic always
publishes firmware's binary `ServiceEnvelope` — the same topic levels, the same
encrypted-as-heard payload — so `meshtastic --mqtt-address …` and MeshMonitor
attach to a rustrepeater gateway and work; MeshCore always publishes this
project's own JSON rows under its own root, because the MeshCore reference tree
ships no MQTT to follow. Both sessions publish their own `status`, `tx` and
`metrics` rows as JSON, because no firmware consumer cares about a duty budget
and a dashboard cannot read a `ServiceEnvelope`. A session is only spawned for
an air the plan actually scans: an air with no slot has no hearings to publish,
and a second connection to the same broker for nothing is a second thing that
can fail.

`cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.mqtt.toml` is
the template run; `mosquitto_sub -h 127.0.0.1 -t '#' -v` is how you watch it (the
two roots differ — `msh/…` and `rustrepeater/meshcore/…`). A run that is
configured to publish prints **one line per session**, before it dials — each
names the topics and the promises, not a completed handshake (a broker that
refuses then says so once per episode, see *Connecting*):

```
mqtt[meshtastic]: publishing to 127.0.0.1:1883 as "rustrepeater-primary-mt" — msh/US/2/e/<channel>/!24680bdf as binary ServiceEnvelope, msh/US/status (retained), msh/US/tx, msh/US/metrics · qos 0 · as heard — every frame this daemon decoded goes up as the ciphertext it arrived with; one it could not open publishes nothing, as firmware does
mqtt[meshcore]: publishing to 127.0.0.1:1883 as "rustrepeater-primary-mc" — rustrepeater/meshcore/rx, rustrepeater/meshcore/status (retained), rustrepeater/meshcore/tx, rustrepeater/meshcore/metrics · qos 0 · plaintext off (decoded text stays in the daemon)
```

One more line exists, printed only when it is true. A Meshtastic session with no
gateway node id says the louder thing — that it will put **no heard frames** on
the bus (see *Who is `gateway_id`*), rather than leaving a broker that looks
idle:

```
mqtt[meshtastic] mqtt: firmware shape and no gateway node id — this run publishes its status, its transmits and its counters, and no heard frames. Set [mqtt.meshtastic] gateway_id or [device] node_id.
```

A config that cannot publish is refused rather than half-tried — and a refusal
still leaves `/api/status`'s `mqtt` rows (both of them) naming the broker, client
id and topic root the file asked for, because a row that says "this run wants a
bus" next to an empty broker reads as "no broker was configured" to anyone
looking for the key to fix (`docs/web-api.md`). A malformed `url` — the table's
or an airframe's — stops the run at config load, in `Config::validate`. The
password is resolved by `mqtt::start`, on the calling thread and before the
thread exists, **per airframe**, and the credential chain **never refuses**
(operator instruction, 2026-12-20: the password is a config field, not an env
requirement). A `password_env` whose variable is **not set** (or is set to the
empty string) falls through to the chain's stored `password`, and that says so
once on stderr:

```
mqtt[meshtastic]: password_env "RR_MQTT_PASSWORD" is not in the environment — using the file's stored [mqtt] password; export RR_MQTT_PASSWORD to switch back
```

— and with neither, the session simply **carries no password**: the run starts
and connects anonymously, and a broker that requires a credential says so on
that airframe's bus row (`last_error`) while the other session is unaffected. A
missing credential is therefore the broker's refusal, not the daemon's — it
surfaces where the operator looks for it. A run with `[mqtt] enabled = false`
prints nothing at all.

`Config::validate` refuses, rather than repairing (the two rows below that are
`mqtt::start`'s say so):

| config | refusal, and why |
| --- | --- |
| `enabled = true`, no `url` anywhere | `[mqtt] is enabled but has no broker URL: set the shared url, a protocol's own [mqtt.meshtastic] url / [mqtt.meshcore] url, or set enabled = false`. No host is ever defaulted in: a publisher that quietly connected somewhere else would put this run's traffic on a stranger's broker |
| `url = "mqtts://…"` (or `ssl`/`tls`/`mqtt+tls`) | this build has no TLS, and it will not **downgrade** one. Point it at a local plaintext listener — mosquitto on loopback, or stunnel in front of the broker |
| `url` with `user:pass@` in it | credentials belong in `username` / `password` / `password_env`. A URL gets quoted in error lines, in the run log and in bug reports, so every refusal quotes it with the userinfo replaced by `***` (`config::url_for_log`) |
| `url` with a path | the topic prefix is `topic_root`, not a URL path |
| `qos = 2` | the codec *decodes* QoS 2 and nothing here implements the four-way handshake. Publishing at 1 while reporting 2 would put a weaker guarantee on the bus than the one configured. Same refusal for a protocol's own `qos` |
| `topic_root` empty, containing `+`/`#`, starting with `$`, or containing whitespace | a *published* topic may not contain a wildcard (those are subscription filters — the broker drops the message rather than the config), and `$SYS/…` is the broker's own namespace |
| `status_interval_s = 0` | that topic is retained, so it has to be refreshed on a timer. `metrics_interval_s = 0` is fine: that one is not retained |
| `password_env` naming an unset variable | the run **falls through to a stored `password`** and says so once (the line above); with none stored, the session simply carries no credential — it starts and connects anonymously, and a broker that requires one says so on that airframe's bus row. The env name is an optional override, not a requirement (operator instruction, 2026-12-20): a variable set to the **empty** string falls through the same way. The chain never refuses. `POST /api/config/mqtt` still removes a dead name in the same write as a new password — a name pointing at nothing beside a fresh credential is a stale chain whichever broker it pointed at (`docs/web-api.md`) |
| a top-level `topic_root`, `client_id`, `encryption`, `gateway_id` or `format` | the bus is per airframe: those keys live in `[mqtt.meshtastic]` / `[mqtt.meshcore]` now. `deny_unknown_fields` refuses them at load rather than silently ignoring a key an operator just moved |
| `encryption` or `gateway_id` under `[mqtt.meshcore]` | the JSON rows have no firmware contract: no encryption switch, and no `2/e/` topic for a gateway id to hang on |
| `gateway_id` that is not a node number | it is the last level of every `2/e/` topic and the `gateway_id` a client reads as a node, so it has to be a node number: `!aabbccdd`, `0xaabbccdd`, `aabbccdd` or `42`. `!notanode` would list a node no client can resolve |

## Two brokers

One `[mqtt] url` serves both sessions — the normal deployment, and the shape most
files keep. But **a broker is a protocol**: each airframe is its own MQTT
connection, so a protocol may name its own address, its own credential and its
own `qos`, keepalive and cadences, and then its session dials that with those
while the other protocol keeps the shared ones:

```toml
[mqtt]
enabled = true
url = "mqtt://gateway.lan:1883"     # the shared broker: Meshtastic's, unless it names its own

[mqtt.meshcore]
url = "mqtt://mc-broker.lan:1884"   # MeshCore's session dials this one instead
password_env = "RR_MQTT_MC_PASSWORD"
qos = 1                             # … at its own QoS, on its own timers
status_interval_s = 120
metrics_interval_s = 0
```

The precedence rule is **shadowing, per chain**, and it answers "which broker
does MeshCore dial, and how" with one answer per key:

* `url`, `username`, `qos`, `keepalive_s`, `status_interval_s` and
  `metrics_interval_s` fall back to `[mqtt]`'s **field by field**: a slice that
  names no url inherits the shared one, a slice that names no QoS inherits the
  table's. The four connection tunables are resolved by `qos_for`,
  `keepalive_s_for`, `status_interval_s_for` and `metrics_interval_s_for` —
  the same helpers `Session::new` uses, so `/api/config/effective`'s
  `mqtt_effective` cannot disagree with the socket that gets dialed.
* the credential **shadows the whole chain**: a slice holding a `password` or a
  `password_env` resolves from those two keys alone — the table's pair does not
  leak into a session the operator gave its own credential. A slice with
  neither key inherits `[mqtt]`'s chain exactly.
* `enabled = true` needs a broker **somewhere**, not everywhere: a file naming
  only `[mqtt.meshcore] url` is valid, the MeshCore session publishes, and the
  Meshtastic session answers its own bus row saying it has no broker url.
  A slice url is held to the table's rules — same parser, same refusals, and a
  refusal names the key it read (`[mqtt.meshcore] url …`).
* `plaintext` stays table-wide (MeshCore rows are the only ones that carry
  decoded text), and so do the two topic roots and client ids, which live in
  each protocol's `[mqtt.<air>.air]` sub-table as before.
  Two sessions on two brokers are still two sessions: two client ids, two Last
  Wills, two retained `status` topics, each on the broker that holds it.

A refusal on one side is that side's row: `mqtt::start` resolves the broker, the
password, the QoS and the keepalive **per airframe**, so an unreachable or
malformed broker for one protocol is a `last_error` on that protocol's bus row
and a line on stderr — the other session still starts and still publishes. The
startup banner prints each session's **own** address, and the fallback notice
names the chain that was resolved:

```
mqtt[meshcore]: password_env "RR_MQTT_MC_PASSWORD" is not in the environment — using the file's stored [mqtt.meshcore] password; export RR_MQTT_MC_PASSWORD to switch back
```

`POST /api/config/mqtt` writes the per-protocol keys
(`"meshcore": {"url": …, "password": …, "qos": 1, "metrics_interval_s": 0}`),
gates a slice `password` by `[web] key_edits` exactly like the table's, and
removes a dead slice `password_env` in the same write as the password that
outranks it. A slice `password_env` naming an unset variable is **written, not
refused** (operator instruction, 2026-12-20): the slice simply carries no
credential until a password is stored or the variable is exported. **The top
level of the body keeps `enabled` and `plaintext`** and
refuses the eight moved keys by name, naming the object each one lives in — the
file still honours them as inherited defaults, so the route is the only place
that rule can be taught. The dashboard follows the same shape: one card per
protocol with its broker URL, an Advanced row of the four tunables and its own
password field, and no third place to type an address.

`crates/rr-daemon/examples/config.mqtt-split.toml` is the two-broker template.

## CoreScope (`meshcoretomqtt`)

A third session, opt-in and off by default, for CoreScope (the MeshCore
packet analyzer): it publishes the wire format CoreScope's Go ingestor
reads, in parallel with — never instead of — the `rustrepeater/meshcore/*`
JSON feed the existing collectors consume. Nothing about the two existing
sessions changes when it is enabled.

```toml
[mqtt.meshcore.corescope]
enabled = true
region = "EWR"              # 3–8 uppercase chars; pick one and keep it stable
observer_id = "rr-directional"   # stable across restarts; 64-hex pubkey preferred
# origin = "rr-directional"  # display name; defaults to observer_id
# status_interval_s = 60     # non-retained liveness status cadence
# client_id = "…"            # default: rustrepeater-<radio>-corescope-<token>
```

It dials the **MeshCore** broker (`[mqtt.meshcore] url`, else `[mqtt] url`)
with the MeshCore credential chain, QoS and keepalive, but with its own
client id, so the broker never drops one session for the other's
identifier. It is gated on its own `enabled`, not on `[mqtt] enabled`: a
run may publish only the CoreScope feed. `Config::validate` refuses a
region that is not 3–8 uppercase characters, an `observer_id` that is not
one topic level of 1–128 characters, a zero `status_interval_s`, or an
enabled table with no MeshCore broker URL. The `/config` MeshCore section
carries a **CoreScope (meshcoretomqtt)** disclosure with its own Save
(`{"meshcore": {"corescope": {...}}}` through `POST /api/config/mqtt`):
it writes only the sub-table and applies itself, like every other config
write. It shows the file's values and the resolved topic preview — there
is no live row for this session yet, so it does not claim the socket is
up.

| topic | retained | one message is |
| --- | --- | --- |
| `meshcore/<REGION>/<OBSERVER_ID>/packet` | no | one heard MeshCore frame, as hex |
| `meshcore/<REGION>/<OBSERVER_ID>/status` | no | the observer's liveness and stats |

```json
{"raw":"15014daabb","timestamp":"2026-01-01T00:00:00Z","snr":-5.25,"rssi":-93,"origin":"rr-directional"}
```

`raw` is the complete frame byte slice exactly as the radio delivered it —
header byte, transport code, path hashes and payload — hex-encoded and
otherwise untouched: encrypted payloads stay encrypted (CoreScope
decrypts with its own channel-key config). `timestamp` is RFC 3339 UTC
(epoch integers are not accepted); `snr`/`rssi` are present only when the
chip measured them. Every hearing is published once per hearing,
duplicates included — CoreScope dedupes transmissions by content hash and
stores per-observer observations, so pre-deduping here would discard the
multi-hearing evidence it exists to collect. The snoop ring retains the
MeshCore frame bytes for this publisher (`SnoopEntry::raw`, still
`skip_serializing`, so the JSON feed is unchanged).

```json
{"origin":"rr-directional","model":"rustrepeater","firmware":"0.1.1",
 "radio":"primary","role":"repeater","status":"online",
 "timestamp":"2026-01-01T00:00:00Z",
 "stats":{"uptime_secs":81648,"noise_floor":-95,"tx_air_secs":12,
          "recv_errors":3,"packets_sent":100,"packets_recv":15535}}
```

The status is **non-retained** and re-published every `status_interval_s`
(default 60 s): a fresh one is what marks the observer alive, while a
retained one only refreshes metadata. Stats are only what this daemon
measures — MeshCore slot packet and airtime counts, `packets_recv` as
every MeshCore frame the PHY reported, `recv_errors` as the total
PHY-failure counter, and a `noise_floor` only when a MeshCore slot's
idle-air `GetRssiInst` median exists. `rx_air_secs` and `battery_mv` are
omitted rather than invented: the condition rings hold only a window, not
a cumulative total, and there is no battery sensor. The `neighbors`
report is not published: CoreScope only uses entries with
`status == "responded"`, and this daemon tracks hearings, not neighbour
responses — publishing heard nodes as `responded` would be a claim it
cannot support.

The constraints are structural, not a list of promises: topics are built
only as `meshcore/<REGION>/<OBSERVER_ID>/{packet,status}`, so nothing
lands under `msh/`, `rustrepeater/` or `meshcore/client/…`; the payload
is built only from the retained raw bytes, the measured levels and the
counters above, so no channel key, plaintext or decoded text can ride
along. `crates/rr-daemon/examples/config.corescope.toml` is the template.

## The firmware frame shape (the Meshtastic session)

Meshtastic's own MQTT client — the one in firmware, and the one `meshtastic --mqtt-address`,
MeshMonitor and every `paho` subscriber in the wild are written against — puts a heard
packet on the bus as a **binary protobuf** on a topic whose last two levels are the
channel and the gateway's node id. This section is that contract, and every line of it
is read out of `references/firmware/src/mqtt/MQTT.cpp` at the pinned SHA, not inferred
from a broker capture.

```
<root>/2/e/<channel-id>/<gateway-node-id>
msh/US/NY/2/e/dmb/!24680bdf
```

| level | where it comes from | firmware |
| --- | --- | --- |
| `<root>` | `[mqtt.meshtastic.air] topic_root` (`msh` by default), plus a region level — `msh/<region>` — when the root is the default and the plan's first Meshtastic air matches a preset row or `[mqtt] region` names one | `MQTT.cpp:407` builds `cryptTopic = root + "/2/e/"`, `MQTT.cpp:389-391` the region rewrite |
| `2/e/` | fixed | the same literal; `2` is the protobuf-portable-service format version and `e` the encrypted variant |
| `<channel-id>` | the armed channel's **name**, or the preset's own name recovered from a published-key hash; a hearing with neither is not uplinked | `channels.getGlobalId(chIndex)`, or `"PKI"` for a PKC packet |
| `<gateway-node-id>` | who heard it — see *Who is `gateway_id`* | `nodeDB->getNodeId()`, i.e. this gateway's own id, not the sender's |

`retained` is `false`, as it is in firmware: a held frame would be replayed to every new
subscriber as if it had just been heard.

The payload is `meshtastic.ServiceEnvelope`, hand-encoded in
`crates/rustmesh-meshtastic/src/envelope.rs` (no protobuf dependency):

| message | field | number | wire | ours |
| --- | --- | --- | --- | --- |
| `ServiceEnvelope` | `packet` | 1 | length-delimited | always |
| | `channel_id` | 2 | string | always |
| | `gateway_id` | 3 | string | always |
| `MeshPacket` | `from`, `to` | 1, 2 | `fixed32` | as heard |
| | `channel` | 3 | `uint32` | **absent** — see deviation 1 |
| | `decoded` / `encrypted` | 4 / 5 | oneof-ish | exactly one |
| | `id` | 6 | `fixed32` | as heard |
| | `rx_time` | 7 | `fixed32` | when measured |
| | `rx_snr` | 8 | `float` (4 bytes) | when measured |
| | `hop_limit`, `hop_start` | 9, 15 | `uint32` | when read |
| | `rx_rssi` | 12 | `int32` (ten-byte varint when negative) | when measured |
| `Data` | `portnum` | 1 | `enum` | `decoded` branch |
| | `payload` | 2 | bytes | `decoded` branch |

### The encryption switch, which is not a "publish more" switch

`[mqtt.meshtastic] encryption` is firmware's `Encryption Enabled` + `Send encrypted
packets to mqtt` pair, and it chooses **which variant goes up**:

| `encryption` | what goes up | firmware |
| --- | --- | --- |
| `true` (default) | `packet.encrypted` — the AES-CTR payload **verbatim as heard**, not decrypted, not re-encrypted | `mp_encrypted` |
| `false` | `packet.decoded` — `portnum` plus the opened payload | `mp_decoded`, after `coerceNodeInfoUserId` |

And in **both** settings, a frame this daemon could not decrypt publishes **nothing**.
`Router.cpp:1651` publishes a heard packet only when `decodedState == DECODE_SUCCESS`,
and `MQTT.cpp:800` returns early with "nothing, pkt not decrypted". So the default is
the *narrower* of the two intuitions about "encrypted": it forwards the ciphertext of a
frame whose PSK this radio holds, and stays silent about a frame it cannot open. That is
what the operator's client expects — an MQTT bridge that uplinked undecryptable frames
would fill a client's `2/e/` subscription with envelopes its own PSK cannot open either.

### One envelope per MeshPacket id, not one per hearing

A radio hears the same broadcast several times: the sender's first copy, then relayed
copies with fewer hops left. Firmware's gateway dedups on `(from, id)` **before** it
decodes or uplinks (`PacketHistory::wasSeenRecently`, `find(sender, id)`), so it puts
**one** envelope on `2/e/` per packet id, however many copies it heard. `id == 0` is
exempt (`PacketHistory` treats it as not floodable), so this session exempts it too.
The history is a bounded FIFO (`UPLINK_DEDUP_CAP` = 8192 ids). Without it, every hearing
became another bus row and meshmonitor showed a single gateway repeating one telemetry frame
five times under one mesh packet id. A packet id older than the cap has long since left
the snoop ring too.

### Deviations, and why

1. **`packet.channel` (the index) is absent.** Firmware's value is a position in *its
   own* `channels[]` array. A gateway holding one key cannot know the sender's array, and
   a made-up index is a fact about a device we are not. Consumers select on
   `channel_id`, which is the string in the topic anyway. A decoder reads it as `0`.
2. **The channel level is a channel name, or no uplink.** `topic_safe` refuses anything
   MQTT itself refuses or splits — empty, whitespace, `#`, `+`, `/`, NUL. Firmware's
   `channels.getGlobalId(chIndex)` is the channel's configured **name**, and a hash is
   not a channel a Meshtastic client subscribes to. We use the name of the row whose key
   opened the frame; a hearing opened by firmware's **published** default key recovers
   the preset's own name from the header hash (`presets::channel_name_for_hash`; `0x08`
   → `LongFast`). A hearing we cannot name — a renamed channel opened by the published
   key, an unparsed header, our own built-in `default #1` label — is counted
   `no_channel_name` and **not** published under `0xhh`. That fallback is what produced
   the "invalid channel" meshmonitor listed beside every stock gateway's `LongFast`.
3. **MeshCore frames never reach this tree.** There is no `ServiceEnvelope` for
   them; they are the MeshCore session's JSON rows, under its own root, and a
   session only uplinks its own airframe's hearings.
4. **`status`, `tx`, `metrics` and the `gap` row stay this project's JSON** in either
   format. They are not mesh traffic, and a firmware consumer has no schema for a duty
   budget. `tx` is still, as ever, only on-air receipts (fact 39).
5. **Unmeasured fields are absent, never `0`.** A failed `GetPacketStatus` read leaves
   `rx_snr`/`rx_rssi` out rather than writing a 0 dBm that a dashboard would plot.
   Proto3 suppresses the difference on the wire; the rule matters for why a row was skipped.
6. **No PKI path.** Firmware also uplinks `2/e/PKI/+` for a PKC-encrypted packet. This
   build does not do PKC decryption, so it has no `pki_encrypted` rows to write, and it
   does not subscribe to `2/e/` at all (the bridge is a publisher).
7. **No nodeinfo coercion.** Firmware rewrites a `NODEINFO_APP` payload's `user` field
   before uplinking (`coerceNodeInfoUserId`) to work around a firmware-side encoding
   quirk. We uplink the packet we decoded, byte-identical to the air frame.

### A frame that cannot go up is counted

Six reasons a frame stays in the Meshtastic session, each with a name, each
incrementing a counter that is published in the `bus` block of that session's
`<root>/metrics` row and answered by `GET /api/status`:

| `skipped` key | the frame |
| --- | --- |
| `meshcore` | not Meshtastic air — the MeshCore session publishes it as its own JSON row instead |
| `no_gateway_id` | nothing to put in the topic's last level and `gateway_id` |
| `no_channel_name` | the hearing is decoded but this daemon cannot name its channel (renamed channel opened by the published key, unparsed header, our own `default #1` label) — a hash is not a channel level |
| `no_ciphertext` | `encryption = true` and no raw payload was kept for the row |
| `not_decrypted` | the hearing never opened, under **either** `encryption` setting — firmware uploads only a decoded hearing |
| `ring_wrap` | the packet history buffer wrapped before these frames were published; earlier frames were not published. The MeshCore session publishes its `gap` row on `<root>/rx`; the Meshtastic session counts it instead, because `<root>/2/e/…` is not a topic firmware publishes a gap on and putting a JSON row there would be our own shape leaking into the contract that exists to be interchangeable |

Without this the only symptom of a mis-armed channel is a broker that receives nothing,
which is indistinguishable from a quiet band (fact 21).

### Who is `gateway_id`

The gateway level is a node id every client on the broker will list, so it is resolved,
in order:

1. `[mqtt.meshtastic] gateway_id` — `!aabbccdd`, `0xaabbccdd`, `aabbccdd` or `42` all
   normalise to `!aabbccdd`;

2. `[device] node_id`, which is what firmware's `nodeDB` would answer;
3. the node number that an **existing** `[nodeinfo]` key file implies
   (`nodeinfo::existing_node_num`, read-only — it never creates a key, because a
   telemetry thread that generates identity on first read is how a repeater ends up with
   three node ids);
4. nothing. The run publishes `status`, `tx` and `metrics`, says so at startup, and
   `BusView.note` says it afterwards. Inventing an id would put a node on every app's
   node list that does not exist and cannot be reached.

## The topic tree

Each session owns one tree, and within a tree the frame feed is the only row whose
shape differs between airframes — the Meshtastic session's frames are binary
`ServiceEnvelope`s on `2/e/`, the MeshCore session's are JSON rows on `rx`. The
`status`, `tx` and `metrics` rows are this daemon's own account of itself in both
trees: not mesh traffic, and a Meshtastic consumer has no schema for a duty budget.

| topic | retained | one message is |
| --- | --- | --- |
| `<root>/status` | **yes** | the session's whole account of itself, refreshed every `status_interval_s` and rewritten by the broker's Last Will if this process dies |
| `<root>/rx` | no | **MeshCore session only** — one frame the PHY reported, decoded or not. The Meshtastic session's frames are on `<root>/2/e/<channel>/<gateway>` instead, as binary protobuf |
| `<root>/tx` | no | one transmit this radio put on the air |
| `<root>/metrics` | no | the counter and gauge snapshot, every `metrics_interval_s`, plus the `bus` block that names the frames this session could not uplink |

In a `[[radios]]` fabric every radio runs both sessions and the radio name goes
into every tree and every client id (`MqttAir::root_for`,
`MqttAir::client_id_for`): `msh/US/<radio>/status`,
`rustrepeater/meshcore/<radio>/rx`. That is not tidiness. Two radios under one root
would fight over the **same retained `status` topic** — each one's `offline`
erasing the other's `online` — and MQTT-3.1.4-2 makes two connections that share a
client identifier disconnect each other in a loop. The two airframes get distinct
ids for the same reason one radio does: `rustrepeater-<radio>-mt` and
`rustrepeater-<radio>-mc`, because two connections that share an identifier
disconnect each other in a loop. The **default** id also carries a short
per-run token (`rustrepeater-<radio>-mt-<token>`), so two boxes that never set
a `client_id` do not derive the same name on one broker either; an explicit
`client_id` is used exactly as written. Whether this run is one of *N* publishers comes
from `Config::fabric`, not from whether the bridge is enabled: a fabric with
`[bridge] enabled = false` still runs 2N sessions on one broker, and they cannot
share an id.

Every JSON example below is the **field set** of a real capture — mosquitto 2.0.22 on
loopback, `url = "127.0.0.1:18841"` (the bare `host:port` form), the two roots as
the example config names them, one `backend = "sim"` radio named `bench` on a
two-slot plan, both identity broadcasts armed. Each session carries its own
`airframe` and `client_id` now, so the two trees' rows can be told apart even
when both land on one broker. The numbers are re-labelled to fit an example; the
keys are the capture's, including which ones are absent.

`radio_link` (the transport's own state — `up`/`lost`, why, and what the loop is
doing about it; AGENTS fact 48) postdates that capture: it is in the example
because the field set is maintained, not because the broker carried it that day.
`state` is `"up"` or `"lost"`, `last_error` is kept **through** a successful
reconnect, and a run whose adapter was unplugged still answers this topic — a
subscriber must be able to tell "the daemon is up and the air is gone" from
"the air is gone".

## `<root>/status` — the retained record

A subscriber may sit on this value for hours, so every number in it is **cumulative
or absolute**: `next_epoch` is a Unix second, never a countdown, exactly as
`/api/status` does it, so what was true when we wrote it stays true while it is
held.

```json
{"online":true,"ts":1764400000,"radio":"primary","airframe":"meshcore",
 "client_id":"rustrepeater-primary-mc",
 "monitor":false,"survey":false,"uptime_s":3721,
 "radio_link":{"state":"up","since_epoch":1764400000,"reconnect_attempts":0},
 "rx":412,"mc_raw":18,"mc_dup":9,"mc_fwd":3,"dup":77,"skip":0,"relayed":26,
 "tx_err":0,"crc_err":31,"hdr_err":4,"budget_drops":0,"slot_switches":1860,
 "neighbours":13,"snoop_retained":5000,
 "duty":{"used_ms":184220,"budget_ms":3600000},
 "slots":[{"name":"longfast-us","protocol":"meshtastic","freq_hz":906875000,
           "sf":11,"bw_khz":250,"sync_word":9396,"rx":394,"tx":26,"tx_ms":9120,
           "role":"client","role_source":"relay"}],
 "identity":{"meshcore":{"armed":true,"node_id":"3f9ac2","name":"repeater-01","short_name":null,
               "interval_s":900,"sent":4,"next_epoch":1764400900,
               "slot":"meshcore-us","slot_source":"plan","role":null,
               "channel":null,"channel_hash":null,"key_configured":true,
               "public_key":null},
             "meshtastic":null}}
```

* `neighbours` is a **gauge** — the count at the instant this was written, not a
  rate. It is the same caveat `/api/metrics` prints, and the reason a retained
  document can only hold absolutes.
* `slots[].sync_word` is here for the same reason it is on the banner: a slot armed
  with a foreign sync word reports `rx = 0` with no error at all (AGENTS fact 30),
  and a dashboard reading a broker has no banner to look at.
* `identity` is `server::IdentitySide`, the view `/api/status` answers, with two
  changes: a side that is not enabled is `null` here (over HTTP it is a row with
  `enabled: false` — a page has room for the row, a retained document does not), and
  `key` becomes `key_configured`. The path stays on this machine. `slot_source`
  answers `slot` or `plan` — the table's own `slot`, or the plan's default egress — and
  is **absent on a side that never armed a scheduler**, because a slot read off a table
  that will not transmit is a config fact, not a schedule. `role` is a Meshtastic
  `DeviceConfig.Role` *number*, answered armed or not, and `null` on the MeshCore side
  because adverts carry a device type, not a role. `node_id`, `channel_hash` and
  `public_key` need the key, so they are absent when `armed` is false.
* The offline records are deliberately **minimal** — `online`, `ts`, `radio`,
  `client_id`, `reason`, `note`. A counter frozen at an arbitrary point of the run
  would be read as current hours later, so nothing that moves is in them. Both
  shapes are `mqtt::offline_status`, and both say which of the two wrote the value:

  | `reason` | who wrote it |
  | --- | --- |
  | `connection-lost` | the **broker**, from the Last Will carried in CONNECT: this socket ended without DISCONNECT |
  | `clean` | the daemon itself, immediately before DISCONNECT — and sending DISCONNECT is what stops the broker publishing the Will on top of it |

  `online: true` is never written there — that is the full document above.

## `<root>/rx` — every frame the PHY reported (MeshCore session)

One message per row of the snoop ring, which is where "which slot heard it" and
"was it readable" are *fields* rather than prose:

```json
{"seq":1207,"ts":1764400004,"protocol":"meshtastic","slot":"longfast-us",
 "kind":"text","decoded":true,"dup":false,"tried_default":false,"len":38,
 "channel":"dmb","channel_hash":120,"from":"40893fb6","to":"ffffffff",
 "id":"14f3429d","portnum":1,"text":"cad scan alpha","rssi":-55,"snr":12.5}
```

* `kind` is `text` | `advert` | `frame` — what the frame carried, independent of
  whether a key opened it. A `gap` row is the publisher's own, not a frame's.
* `decoded`, `dup` and `tried_default` are the three answers an operator acts on:
  readable, already seen, and "no armed key opened it *and* neither did the
  published default" (which is only ever true when the default is armed).
* `rssi`/`snr` are what the chip measured. A failed `GetPacketStatus` read leaves
  them absent — never `0` dBm.
* `text` is present only when a key opened the frame **and** `[mqtt] plaintext =
  true`. `preview` and a Meshtastic `NODEINFO_APP` `name` are decoded from the
  same opened bytes and follow the same rule; a MeshCore advert's `name` is
  public air and stays. Everything else in the row is already on the air in the
  clear for anyone with an antenna; the decrypted content is the part an armed
  key bought, and a broker anything can subscribe to `#` on is a different trust
  domain from this machine's RAM. That is why the flag exists and why it is off.
* `seq` is the **snoop** cursor. It is not the event ring's `seq` and the two feeds'
  numbers must not be compared.
* A MeshCore row carries what a flood copy is read by instead of `portnum`: `name`
  (an advert's claimed name — claimed, this daemon does not verify the signature),
  `path` (the flood path as hex), `hops` and `route`. The example above is a
  Meshtastic text; those keys are absent, not empty, when the frame had no such
  thing, which is why a MeshCore advert row has no `to` at all.
* When the ring wraps before the publisher reads it, one `gap` row goes out on the
  same topic (`"protocol":"daemon","kind":"gap"`, with a `note`), because a
  subscriber counting frames cannot otherwise tell a hole from a quiet minute. The
  cursor advances over rows the filtered walk did not return, so a gap is announced
  once and the feed resumes instead of stalling. Two shape wrinkles in that row, and
  both are the code's: its `slot` field carries the **radio** name (a gap belongs to
  a publisher, not to a slot), and it carries `"text": null` explicitly where a real
  row omits the key. A consumer that switches on `kind == "gap"` should not expect
  either field to mean what the normal row's does.

## `<root>/tx` — on-air receipts, and nothing else

```json
{"seq":1211,"ts":1764400009,"kind":"tx","radio":"primary",
 "line":"  tx mt ch=\"dmb\" hash=78 id=14F3429D \"hi\" len=33 airtime=277ms mode=0x20 irq=0x0001",
 "chip":{"mode":"0x20","irq":"0x0001"}}
```

`line` is verbatim from the daemon's event ring — the same text `rmesh ctl packets`
and the console show — so a bus subscriber and a person reading the page have one
account of the transmit.

The filter is `mqtt::is_on_air`, and it is the whole point of this topic:

| kind | on the bus? |
| --- | --- |
| `tx`, `mc-adv`, `nodeinfo` | **yes** — the three kinds the engine pushes *after* a burst: any frame that went out (a relay, a companion `ctl send`), and the two scheduled identity broadcasts |
| `tx-err`, `tx-refused`, `mc-adv-err`, `nodeinfo-err` | no. A feed that counted them as transmits would claim traffic that never left the chip. Failures are `tx_err` in `status`/`metrics` and the console's own line |
| `tx-mt`, `tx-mc`, `bridge` | no. These are the **decision and drop** lines: `relay queued slot=…`, `bridge -> slot …`, `bridge drop -> slot … (duty budget …)`, `mc fwd skip: …`. The live loop emits them as `tx-mt`/`tx-mc`; `bridge` is the kind an offline `replay` pushes for the same decisions. Counting any of them would count a transmit for every frame this radio chose *not* to send |

The dashboard's air row applies the same list (`isTx` in
`ui/src/components/AirActivity.tsx`), so the page and the broker answer "what left
this radio" with one definition. A test pins it both ways by scraping the engine's
`push_tx("<kind>", …)` calls in their `Ok` arms.

`chip` is the fact-32 receipt copied out of the line as text, not parsed numbers:
`0x0001` means TxDone and `0x0000` means nothing latched in the window, and those are
the driver's words, not ours to reinterpret on a bus where nobody can see the
register. It is **absent, never `"0x0000"`**, when the line carries neither field —
every on-air path writes one today, so an absent one means a path that read no
register, and printing a value there would be a fact about a register nobody read.

This topic has its own `gap` row as well, in this topic's shape: `kind: "gap"` with
the cursor and a `line` saying the event ring wrapped. The cursor moves over **every**
event, published or not — the feed is filtered, the walk is not — so a subscriber that
missed a burst of transmits is told so instead of finding a hole.

## `<root>/metrics` — counters and gauges

Every `metrics_interval_s` (default 60; `0` turns the topic off). The `bus` block
names this session's shape and what it could not uplink:

```json
{"ts":1764400060,"radio":"primary","uptime_s":3781,
 "counters":{"rx":415,"mc_raw":18,"mc_dup":9,"mc_fwd":3,"dup":77,"skip":0,
             "relayed":26,"tx_err":0,"crc_err":31,"hdr_err":4,"budget_drops":0,
             "slot_switches":1890,"bridge_offer":0,"bridge_tx":0,"bridge_drop":0},
 "gauge":{"neighbours":13,"snoop_retained":5000,"events_retained":200,
          "duty_used_ms":184220,"duty_budget_ms":3600000},
 "slots":[{"name":"longfast-us","rx":397,"tx":26,"tx_ms":9120,
           "duty_used_ms":120110,"duty_budget_ms":2400000}],
 "identity":{"meshcore":{"sent":4,"next_epoch":1764400900},
             "meshtastic":{"sent":0,"next_epoch":null}}}
```

* `counters` are the engine's **since-start** totals, not deltas. A dashboard that
  wants per-minute rates subtracts two samples, and a daemon restart resets them —
  the same identity `/api/metrics` documents: `rx` counts every hearing the PHY
  reported, so a PHY failure is its own term (`crc_err`, with `hdr_err` the
  header-only subset) and MeshCore frames also
  appear in `mc_raw`.
* `gauge` is the value at the instant of the sample. `neighbours` in particular is
  never a delta.
* `gauge.snoop_retained` and `gauge.events_retained` are the **depths of the two
  rings** at that instant (`Shared::snoop_retained()` and
  `Shared::events_retained()`): rows held, capped at `SNOOP_CAP` and `LOG_CAP`,
  not cursors. The snoop ring's monotonic cursor is what `GET /api/snoop?since=`
  and the snoop websocket use, and it is deliberately not on the bus — a counter
  that only ever increases tells a subscriber nothing it can difference against a
  value it held across a daemon restart.
* `identity` here is only `sent` and `next_epoch`, for **both** sides always — unlike
  `status`, this document does not null a side that is off, because a counter series
  that changes shape between samples is worse to chart than two zeros. A topic any
  host on the LAN can subscribe to is not where a node's name or key path belongs; the
  named view is `status`'s, and `/api/status`'s.

## What never goes on the bus

* The broker **password**, in any form — not a topic, a payload, a log line, or an
  error string. A refused CONNECT is reported as the broker's return code in words
  (`ack.code.explain()`), which names no credentials.
* The identity key's **path**. `/api/status` answers it, because a credential-gated
  loopback reader is the one fixing a permissions problem on that file; a broker on
  another host is not. `status` answers `key_configured` instead.
* Decrypted message text or previews, unless `[mqtt] plaintext = true` (which only
  ever answers for the MeshCore session's JSON rows — firmware's envelope has no
  field for decoded text, and the Meshtastic session carries ciphertext as heard
  or the opened payload its `encryption` switch chooses).
* The web credential — the admin password, in any of its three
  forms (`admin_password_hash`, `admin_password_env`, `admin_password`). This module
  never reads it, and no payload, topic or error string carries a credential of any
  kind. (The bearer token that used to be listed beside it is removed; the rule was
  never "these two names", it was "no credential at all".) `username` here is the
  **broker's** user: it travels in CONNECT and nowhere
  else.
* Any transmit that did not happen (see the `tx` table above).

## Connecting, reconnecting, stopping

One connection is `mqtt::session`: TCP connect → CONNECT (clean session, always) →
CONNACK → the retained `online` record → the tick loop → the retained `offline`
record → DISCONNECT.

* **Clean session, always.** Our QoS 1 publishes are point-in-time telemetry; a
  broker that redelivered yesterday's `rx` rows after a restart would put a stale
  account of the air on the bus.
* **Both cursors start at the rings' newest row.** Republishing the last few thousand
  hearings as though they had just happened would be a second, wrong account of the
  air. History is `/api/snoop`'s job, on request.
* **The Last Will rides in the CONNECT packet**, retained, on the same topic and in
  the same shape as the clean-stop record — a subscriber must not have to work out
  which of the two wrote the value it is holding. It is the only offline evidence a
  `kill -9` leaves, which is why nothing else may overwrite it (see the gotcha below).
* **Reconnect backs off** 1 s → 2 → 4 … capped at 120 s, and the sleep is sliced so a
  `rmesh ctl shutdown` that lands mid-backoff is served within a fifth of a second.
  Each failed episode prints **one** line, on the console and in the event ring
  (`rmesh ctl packets` shows the publisher is gone without a broker that has been
  dead since yesterday producing a line every second). The rings keep rolling and the
  relay keeps relaying while the bus is down. Those lines are kind `mqtt`, which is
  not an on-air receipt — the publisher reporting on itself never reaches
  `<root>/tx`.
* A connection that dies **within five seconds of CONNECT** gets a hint appended:
  that is almost always MQTT-3.1.4-2 — another run already connected under this
  `client_id` — and "broker closed the connection" alone sends an operator to check
  the network instead of the config.
* **Each session reports its own state into `Shared`**, which is what
  `GET /api/status`'s `mqtt` rows answer — one per airframe, because one table
  with two sessions cannot answer for both: `configured`, `connected`, the broker
  and client id, the `topic_root` including the level a fabric inserts, `qos`,
  `plaintext` (the MeshCore row only), `publishes`, and a `note` or `last_error`
  explaining a bus that is silent. It is **pushed by that session's thread** at the
  changes it actually observes — the CONNACK, a failed connect, the clean
  DISCONNECT — because nothing else can tell a refused CONNACK from a firewalled
  port, and `[mqtt]` in the config file answers a different question (what the
  file asks for) than the one an operator with an empty dashboard is asking
  (`docs/web-api.md`, *What the bus reports about itself*). Two details worth
  keeping: `publishes` lives in a `Shared` atomic per airframe rather than the
  row, so it is still true while the row is being replaced mid-reconnect, and
  `last_error` is kept **through** a successful reconnect, so a broker that
  flapped overnight is still visible in the morning. No credential is
  representable in this view: `broker` is a host and port the file carries,
  `client_id` is on every CONNECT, and the error strings name return codes.
* **The loop is a poller, not an event consumer**: a 200 ms tick drains inbound
  packets (250 ms read timeout), sends PINGREQ every **half** keepalive while the
  session is up — half, so one lost PINGRESP does not end the session — then the new
  `rx` rows, the new `tx` rows, and whatever of `status`/`metrics` is due.
  `keepalive_s = 0` sends no PINGREQ at all (and asks the broker to expect none).
  `PAGE` is 256 rows per ring per tick — a fairness bound on one write burst, not a
  memory guard, because the rings are bounded already.
* **This client subscribes to nothing.** Inbound is therefore CONNACK, PINGRESP and
  PUBACK. A QoS 1 `PUBLISH` the broker pushes anyway is answered with a PUBACK —
  §2.4.2, and an unacknowledged one is retransmitted forever — and then reported on
  the console, because "someone configured a subscription and we did not forward it"
  should be discoverable. A broker `DISCONNECT` (packet type 14, which §3.14 says a
  server must not send) ends the session rather than being logged.
* **QoS 1 has a pipeline cap** (`MAX_INFLIGHT` = 100). At the cap the publisher
  drains for 2 s; if nothing has been acknowledged it fails the session and
  reconnects, because a broker taking bytes and never answering is not a licence to
  grow RAM.
* **A clean stop says goodbye before DISCONNECT**, so the broker does not publish the
  Will on top of our own statement of what just happened, and pushes
  `publisher: disconnected cleanly` into the event ring.
* **The run waits for that goodbye before it exits** (`Publisher::finish`, bounded by
  `mqtt::GOODBYE_GRACE` = 2800 ms) — `rmesh ctl shutdown` is usually the caller's last
  act, and a process that exits first leaves a *clean* run recorded as
  `connection-lost`. When the wait runs out the run says so out loud (`publisher for
  radio … did not finish within 2800 ms — the broker's Last Will is what subscribers
  will hold for this run`) instead of letting a stalled broker hold the exit open in
  silence.

## Broker behaviour, measured against mosquitto 2.0.22

* **Read the retained status with `mosquitto_sub -W 1 -v -t '<root>/status'`** (or
  `-C 1`, which exits on the first message) — for the two trees,
  `rustrepeater/meshcore/status` and `msh/US/status` (or whatever roots the file
  names). Measured against this
  host's broker: both print the retained document and leave it intact afterwards.
  **There is no `-1` in mosquitto_client 2.0.22**: `Error: Unknown option '-1'`, and
  that is the flag AGENTS.md fact 40 gives, so a command copied from there fails before
  it reads anything. `-C <count>` is also the option that stops a read hanging when the
  topic has never been retained.
* **What fact 40 blamed the reader for does not reproduce here, and the doc keeps the
  rule anyway.** The recorded symptom was that a cleanly-disconnecting `mosquitto_sub`
  published *its own* empty will to its subscription set and so cleared the daemon's
  retained `online:false` until the daemon re-published. On this broker's verbose log
  every one of the 44 subscriber CONNECTs says **"No will message specified"**, and the
  retained will was still there after two timed reads — so mosquitto_sub 2.0.22 is not
  the thing that overwrote it. Treat that mechanism as unconfirmed (it may have been
  another client, or `-c`); what is confirmed is the ordering the next bullet states.
* **The goodbye was measured, not assumed.** One `backend = "sim"` publisher against
  this broker, stopped with `rmesh ctl shutdown`: while it runs, the retained
  `<root>/status` is the live document (`online:true`, `uptime_s`); after it exits the
  retained document is
  `{"online":false,"reason":"clean","note":"the daemon published this before it stopped, and cleared its own will",…}`.
  `kill -9` the same run and the retained document is `reason:"connection-lost"` with
  no counters. That pair is the whole point of `Publisher::finish`: the exit path is
  what decides which of the two a subscriber finds. The order itself is also pinned
  offline, against a stub broker, by
  `mqtt::tests::a_clean_stop_publishes_the_goodbye_before_it_disconnects`.
* **A signal is a cooperative stop too, and a second one is not.** SIGTERM and
  SIGINT (`docker stop`, `systemctl stop`, Ctrl-C) set the same `engine::Stop` the
  socket verb does, so they also write `online:false, reason:"clean"` and DISCONNECT
  — measured 305 ms from the signal to the process being gone, which is what makes
  `docker stop` and `systemctl stop` leave an honest trail. A *second* signal, or
  `kill -9`, ends the process where it stands and the broker's Will appears instead,
  with `reason:"connection-lost"`. That difference is the whole value of the retained
  topic: it says how the run ended, and it is wrong only when the run was killed
  rather than asked.

## Verifying it

```sh
mosquitto_sub -h 127.0.0.1 -p 1883 -v -t '#'                   # everything, both trees
mosquitto_sub -h 127.0.0.1 -p 1883 -W 1 -v -t 'rustrepeater/meshcore/status'   # retained, one tree
mosquitto_sub -h 127.0.0.1 -p 1883 -W 1 -v -t 'msh/+/status'                   # the other tree
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.mqtt.toml
cargo run -p rustmesh-cli -- ctl send "mqtt smoke"                   # one tx row, with chip
```

`1883` is the MQTT default and the number every example uses; **nothing on the
verification host listens there.** The captures behind the examples above came from a
broker started for the purpose on `127.0.0.1:18841` (`mosquitto -p 18841 -v`), which is
also why that run's `url` is the bare `host:port` form. A `mosquitto_sub`
against `1883` on this host answers `Error: Connection refused` — that is an absent
broker, not a broken publisher.

A `backend = "sim"` run is an honest smoke test of this publisher, exactly as it is
of the HTTP API: `rustmesh-sim` emits no RF, so whatever arrives on the bus is what the
views knew, and `ctl send` still produces a real `tx` row.

The offline suite pins the parts that are easy to get wrong and impossible to see
from a broker:

| test | the rule |
| --- | --- |
| `the_private_part_of_a_heard_frame_stays_off_the_bus` | `rx_payload` drops `text` unless `[mqtt] plaintext` is set, and keeps the fields that were already on the air |
| `the_tx_feed_is_on_air_receipts_and_nothing_else` | `ON_AIR_KINDS` is exactly `tx`/`mc-adv`/`nodeinfo`, and the decision lines are not in it |
| `the_on_air_kinds_are_the_receipts_the_engine_pushes` | that list and `engine.rs`'s `push_tx("<kind>", …)` calls in their `Ok` arms agree, checked both ways |
| `the_tx_row_carries_the_chip_receipt_when_its_line_has_one` | `chip` is copied verbatim, and absent — never `"0x0000"` — when the line read no register |
| `the_offline_status_says_only_what_is_true_about_a_dead_process` | the will and the clean goodbye differ only in `reason` and `note`, and carry no frozen counter |
| `an_identity_side_on_the_bus_never_names_a_file` / `a_disabled_side_is_null_not_a_blank_row` | no key path on the bus, and an unconfigured side is `null` |
| `a_shared_bus_names_everything_per_radio` | `<root>/<radio>` and a distinct client id per radio |
| `tls_is_refused_rather_than_downgraded`, `the_url_forms_the_publisher_accepts`, `credentials_in_the_url_are_refused_not_stripped`, `a_named_password_env_that_is_unset_resolves_to_no_password`, `an_off_publisher_has_no_business_connecting` | the `[mqtt]` behaviour, including that a disabled publisher never spawns and that an unset `password_env` carries no credential rather than refusing |
| `the_environment_outranks_the_stored_password`, `a_stored_password_is_the_fallback_when_the_named_variable_is_unset`, `a_stored_password_resolves_without_an_env_name` | the credential precedence: the variable wins when set, a stored password is the fallback when it is not, and with neither the refusal names both fixes |
| `mqtt_proto`'s suite | every byte the codec writes, the remaining-length varint both ways, and the reserved-bit and length checks on the way in |

The Last Will and the retained-offline ordering in *Broker behaviour* come from
AGENTS.md fact 40, measured against mosquitto 2.0.22 by hand (`kill -9`, then a
retained read); the `-W 1` / `-C 1` reads in that section were measured here today, and
they show one part of fact 40's mechanism does not reproduce on this host. The shapes
above are a real broker's — a `backend = "sim"` daemon publishing to a hand-started
mosquitto on `127.0.0.1:18841`. **Nothing containerised has been run**: `docker-compose.yml`
ships no broker service (its two services are the radio and sim daemon profiles), so an
MQTT deployment brings its own broker and points `url` at it. As
`docs/containerization.md` says, the image has never been built on the verification host
— treat a containerised publisher as unverified, not as a passing test. Nothing here was
measured on hardware either: every capture is from `rustmesh-sim`, which emits no RF.

## What is deliberately not here

* **No TLS.** Not a disabled option — a refusal, so a `mqtts://` URL cannot quietly
  become cleartext on a link someone believed was encrypted. Terminate it in stunnel
  or a broker-side loopback listener.
* **No QoS 2, no `Receive Maximum`, no shared subscriptions, no retained `rx`.**
  `mqtt_proto.rs` is a hand-rolled MQTT 3.1.1 codec — std only, every byte it writes
  pinned by a test — and it implements the packets an outbound-only telemetry
  publisher actually sends. A client framework would buy an event loop, a session
  store and a plugin chain that nothing here uses, while hiding the one part we have
  to be exact about: the fixed header.
* **No command channel.** Nothing is subscribed, nothing is executed, and no inbound
  payload can change a running daemon. The write surfaces are the HTTP API and the
  config file, and both answer `restart_required`.
* **No history.** The rings are bounded and the cursors start at the newest row, so
  a subscriber that was offline while the broker was down does not get a replay. It
  gets `gap` rows and `/api/snoop`.
