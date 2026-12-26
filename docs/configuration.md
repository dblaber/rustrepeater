# Configuring rustrepeater

One TOML file per run. The examples in
[`crates/rr-daemon/examples/`](../crates/rr-daemon/examples/) are the starting
points and every one of them is parsed **and** validated by a test
(`every_example_config_loads`), so none of them is stale:

| Example | Shape |
|---|---|
| `config.toml` | one radio, Meshtastic LongFast — the minimal shape |
| `config.scan.toml` | two slots: Meshtastic + MeshCore |
| `config.combined.toml` | the one-radio deployment: MT relay + `[mc_relay]` + `[mc_advertise]` on one plan |
| `config.cad-scan.toml` | CAD-probe scanner instead of time-sliced dwells |
| `config.wake.toml` | wake-slot cadence: one probed slot, the other in continuous RX |
| `config.survey.toml` | passive survey grid (`survey` mode) |
| `config.spectrum.toml` | RX-only swept-RSSI/CAD analyzer (`spectrum` mode) |
| `config.web.toml` | dashboard-first local run |
| `config.mqtt.toml` / `config.mqtt-split.toml` | one bus, and one broker per protocol |
| `config.fabric.toml` / `config.sim-fabric.toml` | two radios; the second runs on simulated chips |
| `config.spidev.toml` | SBC SPI hat (**never run on hardware**) |
| `config.replay.toml` | offline replay of a capture |

Check a config before trusting a radio to it — it loads, validates and lists the
radios it names without touching them:

```sh
cargo run -p rr-daemon -- devices config/my-bench.toml
cargo run -p rr-daemon -- devices config/my-bench.toml --probe   # and reset each to check it answers
cargo run -p rr-daemon -- passwd config/my-bench.toml            # hash an admin password into [web]
```

## What the repository never contains

`config/` holds only a `.gitkeep`. A real config — a channel PSK, an admin
password hash, an `[mqtt] password` — is gitignored, as are the identity keypairs
(`*.key`). Nothing needs one to build or run:

```sh
cp container/config.example.toml config/my-bench.toml    # or examples/config.*.toml
```

Two things the daemon writes are yours to keep, and neither is recoverable:
the MeshCore/Meshtastic identity keys (that key **is** the node — losing it makes
you a different node to every peer) and the `[state]` file beside the config.
Every path the file names — an identity key, `[state] path`, `[capture] path` —
may start with `~`, which is expanded when the file is read.

## The tables

| Table | What it is |
|---|---|
| `[device]` | node name and `node_id` (stamps `relay_node` on forwarded packets) |
| `[radio]` + `[radio.usb]`/`[radio.spi]`/`[radio.sim]` | which board, and which one |
| `[[radios]]` + `[bridge]` | more than one radio in one process — [`fabric.md`](fabric.md) |
| `[slot]` + `[[slots]]` | the scan plan: what airs this radio visits, in order |
| `[duty]` | per-slot time-on-air budget |
| `[relay]` | Meshtastic rebroadcast policy: role, timeouts, scanner, LBT, opt-in unicast ACK |
| `[retry]` | opt-in flood retries and MeshCore overhear stand-ins (`off` by default) |
| `[channel]` | the Meshtastic channel used by TX (name + PSK) |
| `[[mc_channels]]` | MeshCore group channels to decrypt and send on |
| `[mc_relay]` | MeshCore flood forwarding — **on by default** (dormant until a MeshCore identity resolves the stamp) |
| `[mc_advertise]` `[nodeinfo]` `[position]` `[[identities]]` | the scheduled identity broadcasts |
| `[server]` | the companion socket on `127.0.0.1` |
| `[state]` | seen-cache + event-log tail, flushed atomically |
| `[neighbours]` | the node store's retention |
| `[capture]` | append every heard air frame to a file, in replay format |
| `[web]` | the API and dashboard, and the one credential |
| `[mqtt]` | the bus publisher — [`mqtt.md`](mqtt.md) |
| `[survey]` | the passive scan grid |
| `[spectrum]` | the RX-only swept-RSSI/CAD analyzer — [`spectrum-analyzer.md`](spectrum-analyzer.md) |

## Slots: the scan plan

A slot is one air: frequency, SF, BW, CR, and optionally preamble, sync word,
dwell, role and radio. The plan is round-robined by the scan loop. Three keys are
derived when you leave them out, because the bench learned what hard-coding them
costs:

* **`preamble`** — Meshtastic 16; MeshCore 32 at SF≤8 and 16 above, following
  MeshCore's own `preambleLengthForSF`.
* **`sync_word`** — follows `protocol`: `0x24B4` for Meshtastic, `0x1424` for
  MeshCore. `Config::validate` **refuses** a slot whose sync word cannot receive
  its own airframe: the SX1262 filters RX on register `0x0740`, so a MeshCore
  slot left on Meshtastic's sync word reports not even a preamble and reads as a
  quiet net, in both directions.
* **`dwell_ms`** — `airtime(128 B) + 250 ms`, floored at 500 ms (2250 ms at
  SF11/250, 1047 ms at SF7/62.5k). A flat dwell was blind for the SF11 slot.

`ldro = "auto"` follows the SF (on when symbols reach 16 ms), which is what
RadioLib and MeshCore do.

`[relay] rx_timeout_s` (default 10 s, `0` = infinite) bounds each RX window; the
loop re-arms standby-first, because `SetRx` from RX is ignored by this chip.

At startup the daemon prints a **coverage table** for the plan: per slot the
modelled 128 B airtime, the effective dwell, the `dwell − airtime` window a frame
must start in, and `window / cycle` (`cycle = Σdwell + ~15 ms/switch`). That is
the cost of time-slicing one radio, and a slot whose window is zero is blind
and is WARNed. Coverage is frame-size dependent, so read the table as a
lower bound at the size it states.

## Channels

```toml
[channel]                    # the Meshtastic channel TX uses
name = "mychan"              # the name XOR-hashes into the header with the PSK
psk_b64 = "<b64-psk>"
use_aead = false             # the cipher is per channel, not per run

[[mc_channels]]              # MeshCore group channels to open, and to send on
name = "mychan"
secret_b64 = "<b64-secret>"
```

Both airframes' **published default keys** are armed for RX as well
(`[relay] default_channel`, default true): Meshtastic's `DEFAULTPSK` and the
unnamed default, MeshCore's `Public` group secret and hashtag channels derived as
`sha256("#name")[0..16]`. A *published* key may be tried against a hash no
operator row covers; an operator-supplied key never is. The unnamed Meshtastic
default (`02`) is RX-only; the one TX exception on that airframe is a built-in
`LongFast` row, and MeshCore's `Public` (`0x11`) is addressable, so a MeshCore
send works with no `[[mc_channels]]` row at all. `[relay] default_channel = false`
removes the whole behaviour.

## Meshtastic rebroadcast: `[relay] role`

`role` picks the rebroadcast window, from firmware's `DeviceConfig` roles:

| Role | Window | Second copy of a packet we already queued |
|---|---|---|
| `client` (default) | late: `2·CW_MAX·slotTime + random(0, 2^CWsize)·slotTime` | **cancels** the pending relay — another node already sent it |
| `client_mute` | none: hears, records, never queues | — |
| `router` | early: `random(0, 2·CWsize)·slotTime` | keeps it |
| `router_late` | late | keeps it, pushed to the end of the late window |

`CWsize` comes from the SNR the frame arrived with (`map(trunc(snr), -20, 10, 3, 8)`);
a frame with no measured SNR takes the unweighted path. At SF11/250 the late
window is ~0.7 s at worst SNR and up to ~12 s at +10 dB, so a repeater that wants
the early window sets `role = "router"`. A fixed `backoff_ms = N` pins the delay
(a lab escape hatch, and it also pins bridge shifts).

The receive mechanism moved default on 2026-12-22: `[relay] scan = "cad"`
(CAD probes per slot, sized to fit the shortest preamble on air — the shape
the reference firmware yayrf uses) is now the default, and `[relay] scan =
"dwell"` is the explicit opt-in for the older time-sliced RX. A single-slot
plan is unaffected either way: one air needs no switching. Two scanner
settings stay opt-in: `[relay] lbt = true` puts one CAD on the egress slot
before a queued relay, deferring it 120/240/360/480 ms while the air is busy
and forcing it after `lbt_force_ms` of continuous busy, and `[relay]
wake_slot` names one slot as the probed wake slot so the other stays in
continuous RX. A running deployment's transmit and wake behaviour never moves
silently; the receive mechanism did, and `POST /api/config/relay` — or the
Scan row on /config — is how an existing deployment says "dwell" without a
hand edit.

### Answering what is addressed to us

Three Meshtastic answers exist, and they are gated differently:

| Answer | Key | Default |
|---|---|---|
| a `nodeinfo` reply to a `want_response` `NODEINFO_APP` | none — needs `[device] node_id` | on |
| a traceroute reply (our id + SNR appended) | none | on |
| `Routing{NONE}` / `Routing{NO_RESPONSE}` for any other unicast | `[relay] unicast_ack` | **off** |

```toml
[relay]
unicast_ack = true   # ACK/NAK every unicast to us, as firmware's ReliableRouter does
```

With it on, a unicast to our node number gets `Routing{error_reason: NONE}` when
it asked for an ACK (`want_ack`), a 0-hop ACK when it was an **answer** to us that
we heard directly, and `Routing{error_reason: NO_RESPONSE}` when it asked for an
answer (`want_response`) that no module here handles. It never answers a broadcast
or a frame aimed at someone else, and a nodeinfo request we do answer is not
NAKed on top. One packet heard three times earns three answers, which is
firmware's own behaviour — it deliberately skips ACK suppression "in case the our
first ack gets lost" (`ReliableRouter.cpp:110-112`). Off, the run behaves exactly
as before this key existed.

## MeshCore forwarding: `[mc_relay]`

```toml
[mc_relay]
# enabled is three-state and the key is usually absent: relaying is ON by
# default. `true` arms it, `false` turns it off, and a slot's own `relay`
# key overrides the table in either direction.
max_hops = 64             # optional tightening; 64 = firmware's own path-capacity
                          # ceiling, so a deep mesh is relayed like every other
                          # repeater. Lower it to stop repeating earlier — but a
                          # value below your deepest path makes this node deaf.
adverts = true            # forward other nodes' ADVERT floods — the default,
                          # because that is what every other repeater on the air
                          # does and an advert is the only thing that teaches a
                          # distant client a node's name and path. `false` saves
                          # ~0.76 s of air per advert and leaves a hole.
same_slot = true          # forward back out the air it was heard on — the
                          # default, and the shape every MeshCore repeater has
path_hash = "auto"        # the stamp; "auto" (or the key absent) takes it
                          # from the MeshCore identity
path_hash_size = 3        # bytes per flood-path entry in floods this node
                          # originates (adverts, /tx texts) — the originator's
                          # choice, 1..=3. Relays behind us preserve it;
                          # relaying other nodes' floods keeps their size.
```

**On by default**, because a MeshCore repeater is a single-radio device that
repeats what it hears, and a fresh deployment should be a repeater out of the
box. What keeps the default from being a storm is unchanged: the copy carries
our `path_hash`, a frame that already carries it is refused, and the ingress
frame's packet hash is recorded the instant we hear it, so our own copy comes
back as a duplicate instead of a second transmit. `same_slot` defaults to
`true` — the single-radio shape; a plan with more than one MeshCore slot pays
one extra transmit per relayed frame (the ingress slot joins the egress list),
so set it to `false` to forward only to the *other* slots.

**The stamp is what the default waits for.** Relaying arms when a stamp
resolves: explicit `path_hash` bytes, or `"auto"` — or the key absent — with a
MeshCore identity armed. A box with no identity yet starts **dormant**: the run
starts, hears and decodes, repeats nothing, and the startup banner says so.
That is deliberate — refusing a fresh box would be chicken-and-egg with the
/identities wizard that creates the key after the first start, and that write's
own restart is what arms the relay. An explicit `enabled = true` still demands
a resolvable stamp and answers a refusal that names the fix, because explicit
means explicit; `enabled = false` is off, full stop, and a slot can still opt
in with its own `relay = true`.

**Write `path_hash = "auto"` unless you have a reason not to.** The stamp is not
a free label: `Mesh::routeRecvPacket` appends `Identity::copyHashTo`, which copies
the public key's first bytes, so a repeater's path byte **is** its node id and a
peer resolves the entry with `Identity::isHashMatch`. `auto` takes those bytes
from the advertising identity, so stamp and node id agree. Hand-picked bytes are
still forwarded and still counted (dedup ignores the path) but name nobody, so no
app can attribute the repeat to us — this bench ran `0xA7…` for weeks while its
neighbours' repeats showed up in the operator's app and its own never did. The
engine warns when hand-written bytes disagree with the identity. A stamp's width
is the *ingress* frame's hash size — shipped MeshCore builds originate 1-byte
hashes, so a relayed copy usually carries just the leading byte — and
`path_hash_size` (default 3) only changes what our own originations declare:
their relays then stamp three bytes each.

## Identities and scheduled broadcasts

`[mc_advertise]` (signed MeshCore advert), `[nodeinfo]` (signed Meshtastic
`NODEINFO_APP`) and `[position]` (a fixed position broadcast) make the radio a
named node instead of an anonymous relay. All three are off until you arm them,
each takes a key **path** and never a key, and each persists its schedule in
`[state]` so a restart cannot re-send inside the interval or repeat a packet id
peers dedup on.

| Table | Default interval | Floor | Ceiling |
|---|---|---|---|
| `[mc_advertise]` | 47 h (MeshCore's repeater default) | 60 s | 30 days |
| `[nodeinfo]` | 3 h | 3600 s | 30 days |
| `[position]` | 12 h | 1 s, raised to 21 960 s when stationary | 30 days |

The dashboard's pickers offer nothing faster than 3 h; a file may say less, and
the route accepts it — the served `interval_min_s` and `interval_route_min_s` are
different numbers on purpose. `GET /api/config/effective` serves each table's
range, so an editor cannot offer a value the route refuses.

Rules that are not ours to negotiate:

* An advert's **timestamp** decides whether anyone acts on it, not the interval:
  a node keeps the newest advert per node and drops a re-advert that is not
  strictly newer, so `last_ts` is persisted and each advert is stamped
  `max(now, last+1)`.
* A **stationary** position is raised to firmware's 21 960 s rather than refused,
  and `precision_bits` above 15 is refused on a publicly-decryptable channel.
* `[mc_relay] path_hash = "auto"` derives from the advertising identity, so
  disabling the last MeshCore advert is refused while the relay needs it.
* Identity assignment is owned by the **slot**: `[[slots]] identities = […]`,
  one entity per slot. A declared `[[identities]]` row is additive — it never
  shadows a built-in table — and an identity no slot carries is dormant, not
  invalid.
* `monitor` refuses to broadcast even when the tables are enabled: its contract
  is `tx = 0`.

`[[identities]]` rows let one radio carry several names on one airframe; the
first entity of a kind is the identity this radio originates as. Editing them from
a browser is `/identities`, including generating the key.

## The rest

```toml
[duty]
window_s = 3600
budget_pct = 30

[server]                  # newline-JSON companion socket on 127.0.0.1
port = 7789

[state]                   # seen-cache + event-log tail, flushed atomically
path = "/var/lib/rustrepeater/state.json"

[capture]                 # every heard air frame, in `replay` script format
path = "~/rr-capture.hexl"

[web]
listen = "127.0.0.1:8080"
# admin_password_hash = "…"   # or admin_password_env / admin_password. One credential.
# key_edits = "loopback"      # "any" lets channel keys be written from a non-loopback peer
```

`listen` is the bind address, not the address you browse. Use `127.0.0.1:8080`
for a local-only dashboard. On a Raspberry Pi or another LAN host, use
`0.0.0.0:8080` and browse `http://<pi-ip>:8080`; keep the admin credential and
use HTTPS or a trusted network. With Docker, the container bind and the host's
published port are separate: `RR_WEB_BIND=0.0.0.0` exposes the host port.

`[web]`, the API and the dashboard are [`web-api.md`](web-api.md); `[mqtt]` is
[`mqtt.md`](mqtt.md); `[bridge]` and `[[radios]]` are [`fabric.md`](fabric.md);
the `survey` mode that walks `[survey]` is [`daemon.md`](daemon.md) and its grid
is served by `GET /api/scan` in [`web-api.md`](web-api.md).
