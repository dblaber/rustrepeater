# mc-node-watch — read a MeshCore node's raw receive stream

    ./mcws_watch.py 900 7d          # watch for 15 min, flag flood paths carrying 0x7d

Attaches to a MeshCore node's Wi-Fi/USB **companion bridge** over WebSocket
(`MC_HOST`/`MC_PORT`, default `10.0.1.162:8765`) and prints one line per frame
that node's radio receives — **including the flood path**, i.e. before the node's
own `wasSeen()` dedup hides repeats from its app.

## Why this exists

Every question about MeshCore *relaying* on this bench ends at the same wall: we
can prove our copy left the antenna (`on air slot … prio=Relay`, AGENTS fact 31's
`mc tx-witness` when a peer stamps on top of us) but the interesting case — our
copy of *someone else's* text — has no witness on our side:

- a repeater that heard the original drops our copy at the packet-hash gate and
  never stamps it, so it never appears in our log as anything but `mc dup`
  (facts 20, 31);
- the phone app's "heard N repeats" badge is fed by MeshFDK/MeshCoreApp, neither
  of which is vendored, so it is not observable from here;
- a node never repeats its own frames, so we cannot both send and watch.

A second MeshCore node on the LAN, read through its companion bridge, is the
instrument: it reports frames it receives *with their flood path*, so a record
whose path carries our stamp (`0x7d`, our public-key prefix, fact 29) is direct,
app-independent proof that this bench's forward landed on air.

## Record layout (reverse-engineered, 2026-11-25)

The bridge pushes binary WebSocket messages; each is one record:

| first byte | meaning |
| --- | --- |
| `0x88` | every CRC-valid receive: `[0x88][record id][one measurement byte, not yet identified][entire MeshCore air frame — header + flood path + payload]` |
| `0x11` | the bridge's decoded chat record: `[0x11][record id][5 bytes][u32 LE timestamp]["<sender>: <text>"]` — originals only; a copy gets an `0x88` and no chat record, which is itself the tell that `0x88` is pre-dedup |
| `0x80` | an advert the node stored: starts with the advertised **public key**, so `p[1:4]` is that node's id |

The **record id** is what pairs a raw record with the chat record for the same
frame (verified: both carried `0x2f` for one text). The byte after it is a
per-frame measurement we have not identified: read as signed dBm it reports
`-1 dBm` for a copy heard across a room, and read as MeshCore's `-rssi/2` byte it
reports `-458 dBm`, so the tool prints it as raw `b2=` and reports **no RSSI**.
An invented signal level is worse than none — the daemon had the same bug and it
misled diagnosis here for a session.

The `0x88` frame offset (`p[3:]`) is *verified*, not assumed: `len(record) - 3`
equals the air-frame length of frames whose length we know independently — our
own 53-byte group text, our 121-byte advert, the captured 134/135-byte advert +
stamped copy pair (fact 20). The chat record's timestamp is verified the same
way: it decodes to the second our daemon transmitted that text.


## What it is not

Read-only: it attaches, answers WebSocket pings and prints. It sends the node no
commands. That matters — the TCP port (`5000`) and every command framing tried
(`APP_START`, `05`, `16 03`, `56 n`, JSON) make this node's bridge answer
nothing, and opening the ESP32's serial port is worse than useless: DTR/RTS is
EN/IO0 on a USB-Serial-JTAG ESP32-S3 and it **reboots the node** (fact 24). So
this node is a passive witness, never a transmitter.

Set `MC_RAW=dump.bin` to also append every record as `[u32 len][bytes]`, which
is how the layout above was derived and how any future claim about it should be
backed up.

## Proof it hears us, and the one way it lies

The instrument was validated by accident, which is the best kind: a
`tx-test crates/rr-daemon/examples/config.local.mc-advertise.toml` puts a
Meshtastic-shaped frame on the air at the *MeshCore* slot's settings (910.525 MHz,
SF7/62.5, sync `0x1424`), and seconds later this watcher printed

```
RX  t0x3f hops=3 path=ffff2b1a0df0dc2d31716352002b7275737472657065617465722d6c6f6f706261636b2d74657374 len=42
```

The raw record contains `ff ff ff ff 2b 1a 0d f0 dc 2d 31 71 63 52 00 2b` followed
by the literal ASCII `rustrepeater-loopback-test` — our own node id, our own
tx-test payload, 42 bytes, at that node. So it does receive what this radio
transmits on the MeshCore preset, which is what makes "no `path=7d`" a measurement
and not a blind spot.

The same event is the caveat: that frame is not MeshCore at all. A Meshtastic
airframe at MeshCore air settings is demodulated and *reparsed* as MeshCore, so
MeshCore read `0xFC` as payload type `0x3F` (loop test) and our destination,
source and plaintext payload as a 3-entry flood path. So a `path=` worth believing
has to be plausible as well as present: check the type byte against
`rr-meshcore`'s list and the length against the frame it claims to be. A `path`
that decodes as ASCII text is a mis-parse, not a repeater.

Also visible in the raw dump: one WebSocket message can carry several records, so
walking a dump as `88 <id> <u16 len> <body>` only works per record, not per
buffer. Treat the buffer as bytes and search, as the snippet above does.
