# mc-node-watch — read a MeshCore node's raw receive stream

    ./mcws_watch.py 900 7d          # watch for 15 min, flag flood paths carrying 0x7d

Attaches to a MeshCore node's Wi-Fi/USB **companion bridge** over WebSocket
(`MC_HOST`/`MC_PORT`, and `MC_HOST` has no default: it is the address of *your*
witness node) and prints one line per frame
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
| `0x88` | every CRC-valid receive: `[0x88][snr: int8, quarter-dB][rssi: int8 dBm][entire MeshCore air frame — header + flood path + payload]` — the layout MeshCore's companion codec calls `LogRxData` |
| `0x83` | `MsgWaiting`: the node has queued decoded messages for its companion and asks an app to drain them (SyncNextMessage, request 10). One byte, no payload. This tool never drains, but every push is evidence the node decoded something chat-shaped |
| `0x11` | the bridge's decoded chat record: `[0x11][record id][5 bytes][u32 LE timestamp]["<sender>: <text>"]` — originals only; a copy gets an `0x88` and no chat record, which is itself the tell that `0x88` is pre-dedup |
| `0x80` | an advert the node stored: starts with the advertised **public key**, so `p[1:4]` is that node's id |

The two bytes after `0x88` are a **real measurement**, not an id: `snr` as a
signed quarter-dB int8 and `rssi` as a signed dBm int8 (`meshmonitor`'s
`meshcoreCompanionCodec` calls this `LogRxData`). The earlier version read them
as a record id plus an unidentified byte because three checks lied in its favour:
a copy "heard across the room" gave `-1 dBm` as dBm and `-458 dBm` as MeshCore's
`-rssi/2` byte, both absurd enough to dismiss. Spot checks settle it: our own
advert arrives at SNR `+12.0 dB` with RSSI `0x00` (not measured — the same
convention the daemon had to adopt), the repeaters' copies of it at SNR `+12.75`
/ RSSI `-25 dBm`, and a far client's text at SNR `-6.75` / RSSI `-28 dBm`. What
killed the "id" theory: the same `0x2e` appeared for three different frames from
one distant client — a signal level repeats, an id does not.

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
`rustmesh-meshcore`'s list and the length against the frame it claims to be. A `path`
that decodes as ASCII text is a mis-parse, not a repeater.

Also visible in the raw dump: one WebSocket message can carry several records, so
walking a dump as `88 <id> <u16 len> <body>` only works per record, not per
buffer. Treat the buffer as bytes and search, as the snippet above does.
