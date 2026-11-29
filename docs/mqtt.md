# rustrepeater MQTT telemetry

A second reader of the same views the dashboard reads, writing to a broker instead
of a browser: `<root>/status` (retained, with a Last Will), `<root>/rx`, `<root>/tx`
and `<root>/metrics`. Off unless `[mqtt] enabled` names a broker.

Three rules, all of them ones this project already lives by.

* **The scan loop owns the radio.** The publisher thread never touches the chip and
  is never handed frames by the loop: it *polls* the snoop ring, the event ring, the
  counters and the identity view — the same `server::Shared` that `rr-cli ctl` and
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
topic_root = "rustrepeater"        # first level of every topic this run publishes
# client_id = "rustrepeater-bench" # default: rustrepeater-<radio>
# username = "rustrepeater"
# password_env = "RR_MQTT_PASSWORD"
qos = 0                            # 0 (fire and forget) or 1 (PUBACK)
keepalive_s = 30
status_interval_s = 30             # how often the retained status is refreshed
metrics_interval_s = 60            # 0 turns the metrics topic off
plaintext = false                  # decoded text stays in the daemon
```

`cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.mqtt.toml` is
the template run; `mosquitto_sub -h 127.0.0.1 -t 'rustrepeater/#' -v` is how you
watch it. A run that is configured to publish prints one line, before it dials — it
names the topics and the promises, not a completed handshake (a broker that refuses
then says so once per episode, see *Connecting*):

```
mqtt: publishing to 127.0.0.1:1883 as "rustrepeater-primary" — rustrepeater/status (retained), rustrepeater/rx, rustrepeater/tx, rustrepeater/metrics · qos 0 · plaintext off (decoded text stays in the daemon)
```

and a config that cannot publish is refused rather than half-tried — and a refusal
still leaves `/api/status`'s `mqtt` row naming the broker, client id and topic root
the file asked for, because a row that says "this run wants a bus" next to an empty
broker reads as "no broker was configured" to anyone looking for the key to fix
(`docs/web-api.md`). A malformed `url` stops the run at config load, in
`Config::validate`; an unset `password_env` is
answered by `mqtt::start`, on the calling thread and before the thread exists, as
`mqtt publisher disabled: …`. Either way it is a message the operator sees, not a
publisher that silently never connects. A run with `[mqtt] enabled = false` prints
nothing at all.

`Config::validate` refuses, rather than repairing (the one row below that is
`mqtt::start`'s says so):

| config | refusal, and why |
| --- | --- |
| `enabled = true`, no `url` | `[mqtt] enabled but url is empty: name the broker (url = "mqtt://127.0.0.1:1883") or set enabled = false`. No host is ever defaulted in: a publisher that quietly connected somewhere else would put this run's traffic on a stranger's broker |
| `url = "mqtts://…"` (or `ssl`/`tls`/`mqtt+tls`) | this build has no TLS, and it will not **downgrade** one. Point it at a local plaintext listener — mosquitto on loopback, or stunnel in front of the broker |
| `url` with `user:pass@` in it | credentials belong in `username` / `password` / `password_env`. A URL gets quoted in error lines, in the run log and in bug reports, so every refusal quotes it with the userinfo replaced by `***` (`config::url_for_log`) |
| `url` with a path | the topic prefix is `topic_root`, not a URL path |
| `qos = 2` | the codec *decodes* QoS 2 and nothing here implements the four-way handshake. Publishing at 1 while reporting 2 would put a weaker guarantee on the bus than the one configured |
| `topic_root` empty, containing `+`/`#`, starting with `$`, or containing whitespace | a *published* topic may not contain a wildcard (those are subscription filters — the broker drops the message rather than the config), and `$SYS/…` is the broker's own namespace |
| `status_interval_s = 0` | that topic is retained, so it has to be refreshed on a timer. `metrics_interval_s = 0` is fine: that one is not retained |
| `password_env` naming an unset (or empty) variable | refused by `mqtt::start` at startup, not by `validate` — deliberately: `validate` runs on every candidate the API is handed, and a posted candidate is not this process's environment, so judging a variable name against it would refuse a file that is fine on the machine that boots it. Either way it is an error, not a silent downgrade to an anonymous connect — that failure would look like a wrong password, the last thing to suspect |

## The topic tree

| topic | retained | one message is |
| --- | --- | --- |
| `<root>/status` | **yes** | the run's whole account of itself, refreshed every `status_interval_s` and rewritten by the broker's Last Will if this process dies |
| `<root>/rx` | no | one frame the PHY reported, decoded or not |
| `<root>/tx` | no | one transmit this radio put on the air |
| `<root>/metrics` | no | the counter and gauge snapshot, every `metrics_interval_s` |

In a `[[radios]]` fabric every radio runs its own publisher and the radio name goes
into both the topics and the client id (`Mqtt::root_for`, `Mqtt::client_id_for`):
`rustrepeater/<radio>/rx`, `rustrepeater/<radio>/status`. That is not tidiness. Two
radios under one root would fight over the **same retained `status` topic** — each
one's `offline` erasing the other's `online` — and MQTT-3.1.4-2 makes two
connections that share a client identifier disconnect each other in a loop. Whether
this run is one of *N* publishers comes from `Config::fabric`, not from whether the
bridge is enabled: a fabric with `[bridge] enabled = false` still runs N publishers
on one broker, and they cannot share an id.

Every JSON example below is the **field set** of a real capture — mosquitto 2.0.22 on
loopback, `url = "127.0.0.1:18841"` (the bare `host:port` form), `topic_root =
"rr-test"`, one `backend = "sim"` radio named `bench` on a two-slot plan, both identity
broadcasts armed. The numbers are re-labelled to fit a `rustrepeater`-rooted example;
the keys are the capture's, including which ones are absent.

## `<root>/status` — the retained record

A subscriber may sit on this value for hours, so every number in it is **cumulative
or absolute**: `next_epoch` is a Unix second, never a countdown, exactly as
`/api/status` does it, so what was true when we wrote it stays true while it is
held.

```json
{"online":true,"ts":1764400000,"radio":"primary","client_id":"rustrepeater-primary",
 "monitor":false,"uptime_s":3721,
 "rx":412,"mc_raw":18,"mc_dup":9,"mc_fwd":3,"dup":77,"skip":0,"relayed":26,
 "tx_err":0,"crc_err":31,"budget_drops":0,"slot_switches":1860,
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

## `<root>/rx` — every frame the PHY reported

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
  true`. Everything else in the row is already on the air in the clear for anyone
  with an antenna; the decrypted text is the part an armed key bought, and a broker
  anything can subscribe to `#` on is a different trust domain from this machine's
  RAM. That is why the flag exists and why it is off.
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

`line` is verbatim from the daemon's event ring — the same text `rr-cli ctl packets`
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

Every `metrics_interval_s` (default 60; `0` turns the topic off):

```json
{"ts":1764400060,"radio":"primary","uptime_s":3781,
 "counters":{"rx":415,"mc_raw":18,"mc_dup":9,"mc_fwd":3,"dup":77,"skip":0,
             "relayed":26,"tx_err":0,"crc_err":31,"budget_drops":0,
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
  reported, so a CRC failure is its own term (`crc_err`) and MeshCore frames also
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
* The identity key's **path**. `/api/status` answers it, because a token-gated
  loopback reader is the one fixing a permissions problem on that file; a broker on
  another host is not. `status` answers `key_configured` instead.
* Decrypted message text, unless `[mqtt] plaintext = true`.
* The `[web] token`. This module never reads it, and no payload, topic or error
  string carries a credential of any kind. `username` travels in CONNECT and nowhere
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
  `rr-cli ctl shutdown` that lands mid-backoff is served within a fifth of a second.
  Each failed episode prints **one** line, on the console and in the event ring
  (`rr-cli ctl packets` shows the publisher is gone without a broker that has been
  dead since yesterday producing a line every second). The rings keep rolling and the
  relay keeps relaying while the bus is down. Those lines are kind `mqtt`, which is
  not an on-air receipt — the publisher reporting on itself never reaches
  `<root>/tx`.
* A connection that dies **within five seconds of CONNECT** gets a hint appended:
  that is almost always MQTT-3.1.4-2 — another run already connected under this
  `client_id` — and "broker closed the connection" alone sends an operator to check
  the network instead of the config.
* **The publisher also reports its own state into `Shared`**, which is what
  `GET /api/status`'s `mqtt` block answers: `configured`, `connected`, the broker and
  client id, the `topic_root` including the level a fabric inserts, `qos`,
  `plaintext`, `publishes`, and a `note` or `last_error` explaining a bus that is
  silent. It is **pushed by this thread** at the changes it actually observes — the
  CONNACK, a failed connect, the clean DISCONNECT — because nothing else can tell a
  refused CONNACK from a firewalled port, and `[mqtt]` in the config file answers a
  different question (what the file asks for) than the one an operator with an empty
  dashboard is asking (`docs/web-api.md`, *What the bus reports about itself*). Two
  details worth keeping: `publishes` lives in a `Shared` atomic rather than the row,
  so it is still true while the row is being replaced mid-reconnect, and `last_error`
  is kept **through** a successful reconnect, so a broker that flapped overnight is
  still visible in the morning. No credential is representable in this view:
  `broker` is a host and port the file carries, `client_id` is on every CONNECT, and
  the error strings name return codes.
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
  `mqtt::GOODBYE_GRACE` = 2800 ms) — `rr-cli ctl shutdown` is usually the caller's last
  act, and a process that exits first leaves a *clean* run recorded as
  `connection-lost`. When the wait runs out the run says so out loud (`publisher for
  radio … did not finish within 2800 ms — the broker's Last Will is what subscribers
  will hold for this run`) instead of letting a stalled broker hold the exit open in
  silence.

## Broker behaviour, measured against mosquitto 2.0.22

* **Read the retained status with `mosquitto_sub -W 1 -v -t 'rustrepeater/status'`**
  (exits on a timer) **or `-C 1`** (exits on the first message) — measured against this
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
  this broker, stopped with `rr-cli ctl shutdown`: while it runs, the retained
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
mosquitto_sub -h 127.0.0.1 -p 1883 -v -t 'rustrepeater/#'      # everything
mosquitto_sub -h 127.0.0.1 -p 1883 -W 1 -v -t 'rustrepeater/status'   # retained only
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.mqtt.toml
cargo run -p rr-cli -- ctl send "mqtt smoke"                   # one tx row, with chip
```

`1883` is the MQTT default and the number every example uses; **nothing on the
verification host listens there.** The captures behind the examples above came from a
broker started for the purpose on `127.0.0.1:18841` (`mosquitto -p 18841 -v`), which is
also why that run's `url` is the bare `host:port` form. A `mosquitto_sub`
against `1883` on this host answers `Error: Connection refused` — that is an absent
broker, not a broken publisher.

A `backend = "sim"` run is an honest smoke test of this publisher, exactly as it is
of the HTTP API: `rr-sim` emits no RF, so whatever arrives on the bus is what the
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
| `tls_is_refused_rather_than_downgraded`, `the_url_forms_the_publisher_accepts`, `credentials_in_the_url_are_refused_not_stripped`, `a_named_password_env_that_is_unset_is_an_error`, `an_off_publisher_has_no_business_connecting` | the `[mqtt]` refusals, including that a disabled publisher never spawns |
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
measured on hardware either: every capture is from `rr-sim`, which emits no RF.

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
