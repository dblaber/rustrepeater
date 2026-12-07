# Protocol adherence audit — Meshtastic and MeshCore

Audited 2026-12-06 against the two official projects vendored under
`references/` (restored by `scripts/get-references.sh`):

| reference | HEAD | how cited |
|---|---|---|
| `references/firmware` (Meshtastic device firmware) | `f5842917a` (2026-11-21) | `fw:<path>:<line>` below |
| `references/meshcore` (MeshCore firmware) | `75b04ef06` (2026-11-14) | `mc:<path>:<line>` below |

Two read-only passes over the whole surface (Meshtastic codec + relay policy;
MeshCore codec + relay policy), and every claim below marked **[confirmed]**
was re-read against the cited file in this session before it was written down.
Line numbers are from these two checkouts.

Note on the MeshCore tree's shape: this checkout keeps the core in `src/`, not
`lib/core`/`lib/secure`. There is no `GroupChannelManager`, `Channel.h`,
`PresharedKeys.h` or `MeshTable` here — the equivalents are `src/MeshCore.h`,
`src/Mesh.cpp`, `src/Dispatcher.cpp`, `src/Packet.cpp`,
`src/helpers/SimpleMeshTables.h`, `src/helpers/BaseChatMesh.cpp`,
`src/helpers/AdvertDataHelpers.*`, `src/helpers/RoutingPolicy.h` and the
reference repeater at `examples/simple_repeater/MyMesh.cpp`. Cite those.

## Verdict

The **wire format is right in both protocols**. Header layouts, hop packing,
the AES-CTR nonce and counter size, PSK expansion, the channel hash, the AES-ECB
group cipher and MAC, the advert signature buffer, the flood-path stamp, the
role-derived rebroadcast delay, the slot/frequency arithmetic and every preset
row we can check — all byte-identical to firmware, several of them additionally
pinned against a live capture or MeshCore's own ed25519.

Every real gap is in one of three places:

1. **Frame-size ceilings are missing on the TX path.** This is the only finding
   that can emit something physically wrong on air, and both sides agree on it.
2. **Relay policy is thinner than firmware's.** We forward things every real
   node drops, and we drop things firmware forwards. Cost is airtime and
   reach, never correctness.
3. **Decode coverage** — frames we hear and can name but not frame (MeshCore
   `CONTROL`/`TRACE`/`PATH` hashes; Meshtastic AEAD channels we cannot open at
   all).

Nothing found contradicts a verified-hardware fact in AGENTS.md. Two of our own
code comments are wrong about upstream and are listed in
[Corrections to our own docs](#corrections-to-our-own-docs).

## Priority — effort, then order

Effort is one experienced session on this codebase, including the test that
grades it. "Grade" is what proves the fix, not a build.

### P0 — do first (malformed TX, and a cheap flood-amplification fix)

| # | Gap | Severity | Effort | Grade |
|---|---|---|---|---|
| 1 | No 255-byte frame ceiling on TX (both protocols) | **major** | **~1 h** | unit: `tx_frame` refuses 256 B with the length named; sim: a long `ctl send` is refused with the byte budget in the error, not truncated |
| 6 | MeshCore flood-type gate: we forward `CONTROL`/`MULTIPART`/`TRACE`/`RAW_CUSTOM`/reserved | **major** | **~30 min** | unit: `flood_is_forwardable(type)` — the four types upstream refuses are refused; the captured GRP_TXT/ADVERT copies still pass |
| 2 | `from == 0` accepted and relayed (Meshtastic) | **major** | **~30 min** | unit: verdict `Skip` for `from == 0` and for `from == 0xFFFFFFFF`; a snoop test that the neighbour table never gains a `00000000` row |

**1 — frame ceiling.** [confirmed] `tx_frame` writes
`set_payload_len(frame.len() as u8)` (`crates/rr-radio/src/lib.rs:455`) with no
length check anywhere on any TX path (`ctl send`, `POST /api/send`, advert,
nodeinfo, relay). Firmware caps a whole frame at `MAX_LORA_PAYLOAD_LEN` 255 and
the encrypted payload at `255 − 16 = 239`
(`fw:src/mesh/RadioInterface.h:21,74`, enforced at `fw:src/mesh/Router.cpp:1305,1337,1366`
and re-clamped at the radio `fw:src/mesh/RadioInterface.cpp:1598`). MeshCore's
ceiling is `MAX_PACKET_PAYLOAD` 184 with the payload the remainder of a
`MAX_TRANS_UNIT` 255 frame (`mc:src/MeshCore.h:20,23`, rejected at
`mc:src/Dispatcher.cpp:179-183,196`). A >255-byte frame wraps its length byte
mod 256: the chip transmits a truncated frame whose header describes a
different packet, and the duty budget was charged for the wrong airtime.
Fix belongs in `rr-radio::tx_frame` (one guard, every caller covered) plus a
caller-side refusal that names the byte budget instead of a wrapped TX.

**6 — flood-type gate.** [confirmed] `Mesh::onRecvPacket`'s `default:` arm is
"unknown payload type" with `routeRecvPacket` commented out
(`mc:src/Mesh.cpp:326-330`); `PAYLOAD_TYPE_MULTIPART` never sets `action`
(`mc:src/Mesh.cpp:300-325`); `PAYLOAD_TYPE_RAW_CUSTOM`'s forward is commented
out (`mc:src/Mesh.cpp:292-299`); zero-hop `CONTROL` frames are handled and
released, never forwarded (`mc:src/Mesh.cpp:70-76`); `sendFlood` refuses `TRACE`
outright (`mc:src/Mesh.cpp:638-641,665-668`). Our gate is `!f.is_flood()` and
nothing else (`crates/rr-daemon/src/engine.rs:3037-3038`), so we repeat all of it.
Forwarded types, read off the same function: `ACK`, `PATH`, `REQ`, `RESPONSE`,
`TXT_MSG`, `ANON_REQ`, `GRP_TXT`, `GRP_DATA`, `ADVERT` (and `ADVERT` only past a
signature check — see P1).

**2 — `from == 0`.** [confirmed] Firmware drops it at the RX edge with the
reason in the source: *"altered packet with `from == 0` can do Remote Node
Administration without permission"*
(`fw:src/mesh/RadioLibInterface.cpp:988-991`), and drops `from == NODENUM_BROADCAST`
(`fw:src/mesh/Router.cpp:1744-1748`). Our `rebroadcast_verdict`
(`crates/rr-meshtastic/src/lib.rs:99-106`) checks `id == 0`, `from == self`,
broadcast and `hop_limit == 0`, but not `from == 0`, so such a frame is decoded,
given a neighbour row, and relayed.

### P1 — next (one honest RX pass, then the two security-shaped gates)

Do 4 and 5 together: they are the same code region (the header struct and the
relay rewrite) and the same grading run.

| # | Gap | Severity | Effort | Grade |
|---|---|---|---|---|
| 4 | `want_ack`/`via_mqtt` flag bits dropped, then re-transmitted as 0 | **major** | **~1.5 h** (with 5) | unit: decode/encode round-trip for all four flag fields; sim: a frame heard with bit 4 set is repeated with bit 4 still set |
| 5 | `next_hop` ignored as a relay gate and zeroed on the copy; `relay_node` stale when `[device] node_id` is unset; `relay_node` stamped on legacy `hop_start == 0` frames | **major** | in the 1.5 h above | unit: a directed relay request for another node's last byte is declined; a legacy frame is relayed without a stamp |
| 3 | MeshCore advert forwarded without verifying its Ed25519 signature | **major** | **~1 h** | unit + live: a bit-flipped copy of a captured real advert is *not* forwarded, the genuine one is |
| 7 | `packet_hash` omits `path_len` for `TRACE` | **major** | **~20 min** | unit: the outbound and return leg of one trace hash differently |
| 8 | MeshCore RX validation: `path_mode == 3` accepted, payload > 184 accepted, payload version > 1 not gated | **major** | **~30 min** | unit: each of the three shapes is `Frame::parse` → `None`, with a fixture per case |
| 9 | Originator retransmits (`hop_start == hop_limit`) dropped as dupes instead of re-flooded | **major** | **~1.5 h** | sim: two copies of a retransmit arrive, and a relay leaves after the second even under `role = client` |

**3 — advert signature.** [confirmed] `Mesh::onRecvPacket` builds
`message = pub_key ‖ ts ‖ app_data`, verifies, and only then calls *both*
`onAdvertRecv` **and** `routeRecvPacket` (`mc:src/Mesh.cpp:263-283`). Our relay
gate is `pt == PT_ADVERT && !rl.adverts` (`crates/rr-daemon/src/engine.rs:3061`)
and `parse_advert` never verifies
(`crates/rr-meshcore/src/lib.rs:725-745`) even though `identity::verify` exists
and is already used on the TX side (`crates/rr-daemon/src/advertise.rs:219`).
Consequence: a forged advert of the right length is repeated by us to hop N;
every real node drops it, so we alone carry the lie. Cost is one
`ed25519_verify` per advert per hop — MeshCore itself does it before forwarding,
so the budget is already proven.

**4 — flag bits.** [confirmed] Firmware packs `PACKET_FLAGS_WANT_ACK_MASK`
`0x08` and `PACKET_FLAGS_VIA_MQTT_MASK` `0x10` into byte 12
(`fw:src/mesh/RadioInterface.h:27-28`, `fw:src/mesh/RadioInterface.cpp:1590-1591`)
and reads both back (`fw:src/mesh/RadioLibInterface.cpp:1011-1012`). Our
`RadioHeader` has neither field and `encode()` writes 0 there
(`crates/rr-meshtastic/src/lib.rs:63-64,76`), and the relay rewrites the whole
header (`crates/rr-daemon/src/engine.rs:2666-2672`), so **every frame we repeat
has bit 4 cleared** — a packet a gateway injected over MQTT arrives downstream
looking like a genuine RF hearing (`fw:src/mesh/NodeDB.cpp:4180-4200`) and
`config.lora.ignore_mqtt` can no longer drop it
(`fw:src/mesh/Router.cpp:1752`). `want_ack` on a broadcast is near-nothing
(firmware clears it before TX, `fw:src/mesh/Router.cpp:530-531`); `via_mqtt` is
the one that matters. A repeater must preserve both, never invent them.

**5 — `next_hop` / `relay_node`.** [confirmed] Firmware relays only when
`p->next_hop == NO_NEXT_HOP_PREFERENCE || p->next_hop == lastByte(ourNodeNum)`
(`fw:src/mesh/NextHopRouter.cpp:273`; both constants are 0,
`fw:src/mesh/MeshTypes.h:44`). We ignore it on the way in and hard-zero it on
the copy, so (a) we flood a unicast explicitly addressed to a *different*
node's last byte — pure duplicate air every real node suppresses — and (b) we
throw away a directed relay request the intended next hop was waiting for.
Separately: firmware stamps its own last byte on **every** send including
relays (`fw:src/mesh/FloodingRouter.cpp:22`,
`fw:src/mesh/NextHopRouter.cpp:116`), while we keep the previous relay's byte
when `[device] node_id` is unset (`engine.rs:2668`), which makes our transmit
look like somebody else's; and when `hop_start == 0` (pre-2.3 originator)
firmware treats both bytes as invalid
(`fw:src/mesh/RadioLibInterface.cpp:1013-1015`) where we stamp anyway.

**9 — originator retransmits.** [confirmed] Firmware: on a dupe, if
`p->hop_start > 0 && p->hop_start == p->hop_limit` it re-processes and
re-relays (or re-ACKs if it is the destination), and only *otherwise* calls
`perhapsCancelDupe` (`fw:src/mesh/FloodingRouter.cpp:44-58`; the NextHop variant
at `fw:src/mesh/NextHopRouter.cpp:160-175`; reliable-retry counts
`NUM_RELIABLE_RETX = 3`, `NUM_RELIABLE_UNICAST_ATTEMPTS = 5` at
`fw:src/mesh/NextHopRouter.h:113,115`). We route every repeat into the same
dupe branch and, with the default `role = client`, *cancel* the queued relay
(`crates/rr-daemon/src/engine.rs:2596-2630`). A broadcast text whose first copy
was lost is therefore never re-flooded by us, and the originator exhausts its
retries and shows `MAX_RETRANSMIT`. This is the most operator-visible of the
policy gaps.

### P2 — quality and coverage (no urgency; order is by operator value)

| # | Gap | Severity | Effort | Grade |
|---|---|---|---|---|
| 10 | Meshtastic AEAD (`use_aead`, AES-CCM) channels: no support, and the hash differentiation is unknown to us | **major** (for decode coverage) | **1–2 d** | vector: a ciphertext + tag produced by firmware's `encryptPacketCCM` decrypts; an AEAD channel's hash (`^0xAE`) arms and opens; a wrong tag is rejected with no CTR fallback |
| 11 | MeshCore transport codes (region scope) parsed and then ignored; our own TX is un-scoped | **major** | **~4 h** | unit: a scoped flood we cannot resolve is not forwarded; a `transport_codes` option round-trips into the TX frame |
| 12 | MeshCore: REQ/RESPONSE/TXT_MSG/PATH `dest_hash`/`src_hash` never printed | minor→high value | **~1.5 h** | unit: the two hash bytes of a captured unicast are named in the snoop row and viewer |
| 13 | MeshCore: `ACK` / `CONTROL` / `MULTIPART` / `TRACE` / `GRP_DATA` payload framing undecoded | minor | **~3 h** | per-type unit test on a hand-built fixture; unknown sub-types stay a number, not a guess |
| 14 | Hop-limit **upgrade** replacement | minor | **~2 h** | sim: a second copy heard with more hops left replaces the queued item |
| 15 | Queued relays never re-backed-off | minor | **~2 h** | sim: two queued relays leave on the re-rolled grid, not bunched |
| 16 | `portnum == 0` counted as a successful open | minor | **~15 min** | unit: `data_decode` → `None` for portnum 0 |
| 17 | `SeenCache` TTL expires a still-populated table; firmware has no expiry | minor | **~30 min** | unit: a `(from,id)` re-heard after `ttl_s` is still a dupe while the ring holds it |
| 18 | MeshCore dedup TTL 600 s vs upstream's timestamp-less 160-entry ring | minor | **~15 min** (config only) | unit: default TTL ⇒ no expiry, non-zero TTL still honoured |
| 19 | `relay_node = 0` on our own `[nodeinfo]` broadcast | minor | **~10 min** | unit: the header our own nodeinfo plans carries our last byte |
| 20 | socket TX invents `0xF00D1A2B` when `[device] node_id` is unset | minor | **~30 min** | unit: the send is refused with the reason, not sent as an unverifiable node |
| 21 | own-copy suppression is permanently `LOOP_DETECT_STRICT` | minor (deliberate) | **~1 h** if relaxed | doc + unit; upstream default is `MINIMAL` = 3 self-appearances for a 1-byte hash (`mc:examples/simple_repeater/MyMesh.cpp:396,911`) |
| 22 | advert-name comparison `>=` vs strictly newer | minor | **~5 min** | unit: an equal timestamp does not overwrite the row |
| 23 | multipart-ACK dedup key differs (upstream strips `payload[0]` first) | minor | **~1 h** | unit: a multipart ACK and its plain ACK share one hash |
| 24 | Meshtastic unicast to us is never ACKed | minor, **scope** | **~1 d** | see [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29) |
| 25 | `RegionInfo` cannot express `override_slot == -1`; `bw_khz = 62` truncation reaches `slot_time_ms`/airtime | minor | **~1 h** | unit: a `-1` region and a 62.5 kHz row derive the firmware values |
| 26 | Meshtastic: a `want_response` NODEINFO_APP addressed to us is never answered | missing feature | **~0.5 d** | see [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29) |
| 27 | Meshtastic: a relayed TRACEROUTE_APP frame is copied verbatim, never rewritten with our hop | **fidelity bug** | **~0.5 d** | sim: a trace through us arrives downstream with our node id + SNR in `route`/`route_back` |
| 28 | MeshCore: a direct-routed TRACE frame whose path runs through us is dropped by the flood-only gate | **fidelity bug** | **~2–3 h** | sim: a TRACE with our hash in its path is retransmitted with our SNR appended |
| 29 | MeshCore: a zero-hop CONTROL DISCOVER_REQ is never answered | missing feature | **~0.5 d** | unit + live: a DISCOVER_REQ for repeaters draws a DISCOVER_RESP carrying our public key and the request's tag |

### Totals

- P0: **~2 h** — three changes, all cheap, one of them the only on-air
  correctness bug in the audit.
- P1: **~4–5 h**.
- P2: **~2.5–3.5 d** if all of it; the AEAD item is over half of that and is
  the only P2 that adds a *new decode capability*. The two fidelity bugs
  (27, 28) are the ones a repeater operator would notice first: wrong behaviour
  in traffic we already relay, not missing features.

## Detail — Meshtastic

Gaps 1, 2, 4, 5, 9, 14, 15, 16, 19, 20, 24, 25, 26, 27 above. The remainder of
this section is the fine print that P0/P1 will need.

- **Dupe-cache key matches upstream exactly**: `(sender, id)`
  (`fw:src/mesh/PacketHistory.cpp:85-86,108`) ≡
  `crates/rr-core/src/dedup.rs:32-52`. What differs is only the TTL (gap 17):
  `PacketHistory` finds a live `(sender,id)` row with no timestamp test at
  default size; our `check_and_record_unix` adds `now.duration_since(e.at) <=
  ttl` to the same ring (`rr-core/src/dedup.rs:38`), default 600 s
  (`crates/rr-daemon/src/config.rs:2135`).
- **`to == 1` (`NODENUM_BROADCAST_NO_LORA`)**: firmware returns early
  (`fw:src/mesh/NextHopRouter.cpp:261-262`); our `is_broadcast()` is
  `0xFFFFFFFF` only, so the verdict is `Skip` anyway. Same outcome, different
  route — no change needed, worth a comment.
- **`hop_limit` decrement on relay is the correct default**: firmware's own
  first-hop path always decrements (`Router::shouldDecrementHopLimit`,
  `fw:src/mesh/Router.cpp:255-301`) ≡ `engine.rs:2667`.
- **We are addressable but never answer.** `POST /api/send` and `[nodeinfo]`
  give us a node number peers can DM; firmware ACKs `want_ack` only when
  `isToUs(p)` (`fw:src/mesh/ReliableRouter.cpp:123-152`), so silence *in
  transit* is exactly right and silence *addressed to us* is a client feature we
  do not have. Nothing in the tree encodes a `Routing` message today
  (`ports.rs` only decodes one). Priced as gaps 24, 26, 27 — see
  [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29).
- **AEAD, the detail** (gap 10). `ChannelSettings.use_aead` is field 8
  (`fw:src/mesh/generated/meshtastic/channel.pb.h:108,157`) and proto3-defaults
  to **off** (`channel.pb.h:140`), so a firmware-default network is CTR and our
  RX is correct for it. Where AEAD bites: `Channels::getHash` XORs **`0xAE`**
  into the channel hash "so AEAD and non-AEAD channels with the same PSK have
  different hashes" (`fw:src/mesh/Channels.cpp:52-58`) — [confirmed] — so an
  AEAD channel's frames carry a hash our `channel_hash` can never predict.
  Decryption is `aes_ccm_ad(psk, len, nonce, 12, …, aad = from‖to)` stripping
  `MESHTASTIC_AEAD_OVERHEAD` 12 with **no CTR fallback**
  (`fw:src/mesh/Router.cpp:1041-1052`, `fw:src/mesh/CryptoEngine.cpp:590-620`,
  `fw:src/mesh/RadioInterface.h:24`); the AEAD nonce is the same `initNonce`.
  Effort is one dependency (`aes-ccm`), a `use_aead` key flag, the `^0xAE`
  variant in the hash, and the tag-stripping open path. Without it, an AEAD
  channel is permanently reported as `encrypted`.

## Detail — MeshCore

Gaps 1, 3, 6, 7, 8, 11, 12, 13, 18, 21, 22, 23, 28, 29 above.

- **Gap 8 detail.** [confirmed] `Dispatcher::checkRecv` rejects `path_mode == 3`
  ("Reserved for future", `mc:src/Dispatcher.cpp:165-169`; `Packet.cpp:13-19`
  `isValidPathLen` returns false for `hash_size == 4`), rejects
  `path_byte_len > MAX_PATH_SIZE` (`:171-174`), rejects
  `payload_len > sizeof(pkt->payload)` i.e. > 184 (`:179-183`), and rejects
  `getPayloadVer() > PAYLOAD_VER_1` before any of that
  (`mc:src/Dispatcher.cpp:153-156`). Our `Frame::parse`
  (`crates/rr-meshcore/src/lib.rs:85-112`) does none of the four, so we display
  as valid a frame no node on the net accepts, and gap 6 means we may also
  re-transmit it.
- **Gap 11 detail.** [confirmed] `examples/simple_repeater/MyMesh.cpp:436-443`:
  a flood whose transport code resolves to no region is *not* forwarded —
  "unknown transport code, or wildcard not allowed for FLOOD packet" — and
  `:424` spells out the other half: *"un-scoped would be dropped at hop 0 by
  repeaters running `flood.max.unscoped=0`"*. We parse the codes and never look
  again (`crates/rr-meshcore/src/lib.rs:85-92`), preserve them verbatim on the
  copy (`:648-651`), and originate everything through `build_flood_frame` with
  none (`:170-177`), including the advert and the group text. Two separate
  fixes: a forward gate (needs a small known-code table), and an optional
  `transport_codes` for our own TX so a net that runs
  `flood.max.unscoped = 0` does not silently kill our adverts at hop 1.
- **Gap 12/13 framing, ready to implement.** `REQ`/`RESPONSE`/`TXT_MSG`/`PATH`
  payloads are `dest_hash(1) ‖ src_hash(1) ‖ mac(2) ‖ ciphertext` — the two hash
  bytes are in the clear and firmware's own logger prints `[src -> dest]` for
  exactly these types (`mc:src/Dispatcher.cpp:231-235`, framing at
  `mc:src/Mesh.cpp:139-142`). `ACK` is a 4-byte LE `ack_crc`
  (`mc:src/Mesh.cpp:120-131`). `MULTIPART` is
  `payload[0] = (remaining << 4) | inner_type` (`mc:src/Mesh.cpp:302-303`).
  `TRACE` is `tag(4 LE) ‖ auth_code(4 LE) ‖ flags(1)` where `flags & 0x03` is
  the path-hash *exponent* (`mc:src/Mesh.cpp:43-66,610-622`). `CONTROL` is a
  flags byte whose upper nibble is the sub-type, `0x8` DISCOVER_REQ / `0x9`
  DISCOVER_RESP (`mc:docs/payloads.md:303-324`, gate at
  `mc:src/Mesh.cpp:73`). `GRP_DATA` plaintext is
  `data_type(u16 LE) ‖ data_len(1) ‖ data` (`mc:src/Mesh.cpp:540-558`).
- **`AU_NARROW` coding rate** — the only Australian-narrow figure in this
  reference set is `mc:docs/radio_presets.md`: "Australia (Narrow) … 916.575 MHz
  / SF7 / BW62.5 / **CR7**", where our row ships CR8 from meshmonitor
  (`crates/rr-meshcore/src/presets.rs:171-183`), the conflict is stated in the
  row's own note and pinned by a test (`:723-728`). Keep or change is an
  operator call against real Australian air, not something this reference can
  settle. The other non-US rows (`AU_WIDE`, `AU_MID`, `AU_SA_WA`, `AU_QLD`,
  `EU_UK_*`, `CZ_NARROW`, `EU433_*`, `NZ_WIDE`, `PT433`, `VN_*`) have **no
  counterpart in `references/meshcore`** — that file says outright that presets
  live on the MeshCore App API server. They are unverifiable here and
  `presets.rs`'s notes already say so.

## Responding to requests (gaps 24, 26, 27, 28, 29)

A repeater that advertises an identity is *addressable*, and firmware's nodes
answer the requests that land on them. These are the things upstream does that
we don't, verified against the vendored trees. Two are **fidelity bugs in
traffic we already relay** (27, 28); two are missing reply features (26, 29);
one is the ACK half (24). They share one prerequisite: `data_decode` returns
`(portnum, payload)` and drops the `Data` bitfield
(`crates/rr-meshtastic/src/lib.rs:348`), so `want_response`/`want_ack` never
reach a decision. Decoding that bitfield is the first step of any of them.

### 26 — Meshtastic NodeInfo reply

[confirmed] A `want_response` NODEINFO_APP addressed to us is answered with our
own `User` protobuf: `NodeInfoModule::handleReceivedProtobuf` +
`allocReply` (`fw:src/modules/NodeInfoModule.cpp:35,88-120`) via the framework
dispatch (`fw:src/mesh/MeshModule.cpp:186,213-236`). Reply shaping is
`setReplyTo` (`MeshModule.cpp:264-283`): `to` = requester's `from`, same
channel, `hop_limit` from `getHopLimitForResponse`, `want_ack` mirrors the
request when `from != 0`, `request_id` = the request's id. Signed under any
non-COMPATIBLE policy (`Router.cpp:1245-1262` — NodeInfo is signed even when
unicast, because it is PKI-excluded and carries the key peers will use).
Replies are suppressed per sender for 12 h (`NodeInfoReplySuppressSeconds`,
`NodeInfoModule.cpp:35-46`). If no module answers, the framework sends a NAK —
one code for every failure, deliberately, so a remote cannot probe which PSKs
are good (`MeshModule.cpp:224-236`).

What we'd need: the bitfield decode (above), a gate (`to == our node id ∧
portnum == 4 ∧ want_response`, and only when `[device] node_id` is set — see
gaps 19/20), a reply built from the same `User` encoder `[nodeinfo]` already
uses, queued between dwells like the parked advert request, with the 12 h
per-sender suppression. ~0.5 d.

### 27 — Meshtastic traceroute relay rewrite

[confirmed] This is not a missing feature — it is wrong behaviour in a frame
we already relay. Every firmware repeater that hears a TRACEROUTE_APP frame
**rewrites its payload**: `FloodingRouter` calls
`processUpgradedPacket` on every such packet
(`fw:src/mesh/FloodingRouter.cpp:118-123`), which appends the relaying node's
id and its rx SNR to `route`/`route_back` — direction chosen by `request_id`
(`fw:src/modules/TraceRouteModule.cpp:133-154`: `request_id == 0` is a
request, append to `route`; non-zero is a response, append to `route_back`) —
pads unknown hops (`insertUnknownHops`, `:364-405`), re-encodes the
`RouteDiscovery` in place (`:152-154`), and the router then re-encrypts the
changed packet (`fw:src/mesh/Router.cpp:1652-1666`). A traceroute is never
signed — every hop rewrites it, so a first-hop signature cannot verify
(`Router.cpp:732-734`, `Router.cpp:1259`).

Our relay copies the ciphertext verbatim and rewrites the header only
(`crates/rr-daemon/src/engine.rs:3015-3022`), so **we are the one hop every
trace through us cannot see**: the app renders us as an unknown hop and the
route list comes up short. The fix needs the relay path to decrypt port-70
frames, append our id + measured SNR to the right array, re-encode, and
re-encrypt with the same CTR nonce (the nonce keys on `from`+`id`, which the
relay already preserves). ~0.5 d. Note the payload grows: the 255-byte ceiling
(P0 gap 1) must land first or the rewrite can overflow it.

### 28 — MeshCore TRACE relay

[confirmed] Same shape, worse. Firmware relays a direct-routed TRACE by
appending its own SNR (×4) to the trace's collected path and retransmitting
with a delay (`mc:src/Mesh.cpp:42-68`: hash-match our entry in the path,
`wasSeen` dedup, `ACTION_RETRANSMIT_DELAYED`). The destination's `onTraceRecv`
is an empty virtual on repeaters (`mc:src/Mesh.h:107` — only the companion
build overrides it, `examples/companion_radio/MyMesh.cpp:855`), so there is no
reply to generate, only the relay. `sendDirect` puts the SNR list *in the
payload* for TRACE (`mc:src/Mesh.cpp:698-706`) and `sendFlood` refuses TRACE
outright (`:638-641`).

Our MC gate is flood-only (`crates/rr-daemon/src/engine.rs:3038`), so **a
TRACE whose path runs through us is dropped and the trace dies at our door**.
The fix: in the MC relay path, a direct-routed TRACE with our hash in its path
gets our SNR appended to its payload path list and is retransmitted on the
same delay grid (contention already modelled for GRP_TXT forwards). ~2–3 h.

### 29 — MeshCore DISCOVER reply

[confirmed] Zero-hop CONTROL frames with the high bit set are released to
`onControlDataRecv` and never forwarded (`mc:src/Mesh.cpp:70-76`). The
reference repeater answers a DISCOVER_REQ for repeaters with a zero-hop
DISCOVER_RESP carrying its own public key, the inbound SNR (×4) and the
request's tag — rate-limited, skipped when hidden
(`mc:examples/simple_repeater/MyMesh.cpp:789-817`). This is the primary way a
MeshCore app finds a repeater; today our adverts are the only trace of us.

What we'd need: a zero-hop CONTROL TX path (we have none — everything we send
is a flood), the DISCOVER_REQ/RESP framing (gap 13's CONTROL decode covers the
read half), and a reply rate limiter. ~0.5 d.

### Gap 24 — the ACK half, for completeness

Listed in the P2 table above and priced at ~1 d: a unicast DM with `want_ack`
addressed to us gets no `Routing{error_reason: NONE}` back, so the sender burns
`NUM_RELIABLE_UNICAST_ATTEMPTS` and reports `MAX_RETRANSMIT`. It needs the
same bitfield decode and the same `Data`/`Routing` encoder work as gap 26,
which is why they are priced together. If `[nodeinfo]` is meant to be *identity
we advertise* rather than *an address we answer*, the honest cheaper move is to
say so in the `[nodeinfo]` docs and not build the module — but then gaps 26
and 27 stay unbuilt too, because they are the same "we are addressable" fact.

## Verified correct — do not re-audit

Meshtastic (cited against `references/firmware`):

- 16-byte header, `to|from|id` LE `u32`, then `flags, channel, next_hop,
  relay_node` — `RadioInterface.h:22,34-56` ≡ `lib.rs:37-79`.
- Hop packing `flags & 0x07` / `(flags & 0xE0) >> 5` — `RadioInterface.h:26,29-30`
  ≡ `lib.rs:63-64`.
- No header CRC; explicit header; PHY CRC over the whole frame —
  `RadioLibInterface.h:128-129`, `SX126xInterface.cpp:253` ≡ `engine.rs:75-76`.
- CTR nonce `packetId(u64 LE) ‖ 0 ‖ from(u32 LE)` and `setCounterSize(4)`
  counter-from-zero — `CryptoEngine.cpp:685-694,677-678` ≡ `lib.rs:287-307`.
- **There is no PKCS#7 in firmware's CTR path at all** — `grep -i pkcs
  references/firmware/src` is empty. Our lack of padding is correct; the padding
  belongs to MeshCore's ECB path. (AGENTS.md's *Code map* says otherwise — see
  corrections.)
- PSK family: `DEFAULTPSK` bytes, short-index expansion `*last += idx-1`,
  `#0` = no encryption, zero-pad 2..15→16 and 17..31→32, AES-128/256 by length —
  `Channels.h:170`, `Channels.cpp:258,275-299`, `CryptoEngine.cpp:500-507` ≡
  `lib.rs:184-279`.
- Channel hash = XOR of name ^ XOR of the *resolved-length* key —
  `Channels.cpp:30-58` ≡ `lib.rs:281-283` (callers pass the expanded key).
- XEdDSA: the 34-byte fixed prelude `version‖from‖packetId‖to‖portnum‖
  request_id‖reply_id‖emoji‖bitfield‖flags` LE then payload; absent bitfield
  signs as zero with presence in the flags byte; a signature must be exactly 64
  bytes or the packet is dropped — `CryptoEngine.cpp:145-181`,
  `CryptoEngine.h:58,69-70`, `Router.cpp:773-778` ≡ `identity.rs:145-165,625-631`.
- Node number = `crc32(public_key, 32)` — `NodeDB.cpp:658,4998`, re-checked by
  the receiver at `Router.cpp:691` ≡ `identity.rs:84-97`.
- Every field number we encode or decode (`User` 1,2,3,5,7,8; `Data` 1–10;
  `MeshPacket` 1,2,3,4,5,6,7,8,9,12,15; `NODEINFO_APP = 4`) —
  `mesh.pb.h:2308-2334,2380-2394`, `portnums.pb.h:47` ≡ `nodeinfo.rs:56-70`,
  `envelope.rs:95-125`. `priority` is `MeshPacket` field 11 and **never travels
  on LoRa** (`encodeRadioBuffer` writes header + `encrypted` only,
  `RadioInterface.cpp:1571-1591`), so a relay has nothing to preserve there.
- Role timing wholesale: CW size `map(snr,-20,10,3,8)`, router-early
  `random(0,2*CW)*slot`, client/late `2*CWmax*slot + random(0,2^CW)*slot`, the
  worst-case clamp, and the per-role dupe-cancel rules —
  `RadioInterface.cpp:841-890`, `RadioLibInterface.cpp:781-797`,
  `FloodingRouter.cpp:126-165` ≡ `role.rs:82-167` + `engine.rs:2596-2630`.
- Slot time `max(2.25, cad+0.5)*symbol + 7.6` with SX126x CAD = 4 symbols —
  `RadioInterface.cpp:1483-1497`, `SX126xInterface.h:97` ≡ `role.rs:82-90`.
- Preamble 16, sync `0x2B → 0x24B4`, auto-LDRO at symbol ≥ 16 ms —
  `RadioInterface.h:112-115`, `RadioLibInterface.h:131,141` ≡
  `rr-cli/src/args.rs:67-69`, `rr-sx1262/src/radio.rs:80-84,370-377`.
- **All 14 Meshtastic preset rows** match `MeshRadio.h:216-301` (including
  `LongMod` CR 8 and the 62.5 kHz/CR6 narrow pair), and EU_868 correctly omits
  the `*Turbo` presets absent from `PRESETS_EU_868`
  (`RadioInterface.cpp:46-48`).
- Region table and the factory-slot frequency model —
  `RadioInterface.cpp:89-153,1399-1441`, `Channels.cpp:435-449`,
  `DisplayFormatters.cpp:16-61` ≡ `presets.rs:940-975`.
- Relay payload byte-for-byte untouched, which is what keeps a signature valid
  past the first hop — `MeshTypes.h:74-76` ≡ `engine.rs:2665`.

MeshCore (cited against `references/meshcore`):

- Header `(payload_type << 2) | route`; route/type constants; transport-code
  presence rule and the 2× LE `uint16` position — `Packet.h:7-40,69`,
  `Packet.cpp:52-72` ≡ `lib.rs:24-45,83-92`.
- `path_len = ((hash_size-1)<<6)|count`; byte length = `count × hash_size`;
  `MAX_PATH_SIZE` 64 and the forward guard `(n+1)*hash_size ≤ 64` —
  `Packet.h:74-79`, `MeshCore.h:22`, `Mesh.cpp:347` ≡ `lib.rs:95-100,612,637-639`.
  Our extra refusal at 63 entries avoids upstream's 6-bit count wrap — deliberate
  and safer.
- Packet hash = SHA-256(`type ‖ payload`)[..8]; path, header, transport codes and
  timestamps are *not* hashed — `Packet.cpp:41-50`, `MeshCore.h:7` ≡
  `lib.rs:157-165`, corroborated by the captured live triplet test.
- `wasSeen` before handling, `markSeen` on first sight, **and `markSeen` on our
  own transmit** — `Mesh.cpp:127-135,655,682,709,723` ≡ `engine.rs:2903-2906`,
  `3375-3382`.
- Flood stamp = our hash appended, count bumped; node id = **public-key prefix**,
  not a hash — `Mesh.cpp:344-352`, `Identity.h:19-26` ≡ `lib.rs:629-661,1148-1156`,
  byte-identical against two captured live repeater copies (`lib.rs:836-855`).
- Retransmit contention grid `nextInt(0,5) * (airtime*52/50/2)` —
  `Mesh.cpp:17-21` ≡ `config.rs:1313-1321`.
- Group crypto: AES-128-**ECB** with the first 16 secret bytes, final block
  zero-padded; HMAC-SHA256 keyed with the secret padded to **32**, over the
  ciphertext, truncated to 2 and **prepended**; MAC checked before decrypt;
  `enc_len % 16 != 0` and `src_len <= 2` rejected — `Utils.cpp:85-176`,
  `MeshCore.h:12-15` ≡ `lib.rs:250-297`.
- Channel hash = `sha256(secret)[0]`, hashed as 16 or 32 by content, receiver
  compares byte 0 — `BaseChatMesh.cpp:402,918,937-942`, `Mesh.cpp:237` ≡
  `lib.rs:239-247`. `PUBLIC_SECRET` and hashtag derivation
  (`mc:docs/faq.md:375-503`, `mc:docs/companion_protocol.md:460-466`) ≡
  `lib.rs:222-233`.
- Group-text plaintext `ts(4 LE) ‖ txt_type(1) ‖ "name: msg"` —
  `BaseChatMesh.cpp:518-531` ≡ `lib.rs:290-330`.
- Advert payload `pub_key(32) ‖ ts(4) ‖ sig(64) ‖ app_data(≤32 clamped)`,
  signature message = exactly `pub_key ‖ ts ‖ app_data`, AdvertData flag bits and
  field order, `isValidName`, name mandatory, strictly-newer re-advert —
  `Mesh.cpp:252-278,421-429`, `AdvertDataHelpers.{h,cpp}`, `BaseChatMesh.cpp:122-136`
  ≡ `lib.rs:683-800,1194-1201,1310-1316`, `advertise.rs:208`. Our verifier
  accepts a real firmware advert (`lib.rs:1355-1375`).
- Physical params: `preambleLengthForSF = sf <= 8 ? 32 : 16`
  (`mc:src/helpers/radiolib/RadioLibWrappers.h:56`), sync
  `RADIOLIB_SX126X_SYNC_WORD_PRIVATE` 0x12 → `0x1424` (`CustomSX1262.h:56`), CRC
  on + explicit header (`CustomSX1262.h:69`) ≡ `presets.rs:569-575`,
  `config.rs:1936-1959`, `engine.rs:75-76`. Rows checkable here: `US_STANDARD_SF7`
  (`mc:docs/faq.md:192`), `NZ_NARROW` incl. its 2-byte path hash, `PT868`
  (`mc:docs/radio_presets.md`) ✓.

## Corrections to our own docs

Three statements in the tree are wrong about upstream. None changes behaviour;
all three will mislead the next session, so fix them with whatever edit lands
nearby.

1. **AGENTS.md, *Code map***: "`viewer.rs` … Meshtastic as header + **PKCS7
   strip**". There is no PKCS#7 anywhere in firmware's CTR path
   ([confirmed](#detail--meshtastic): `grep -i pkcs references/firmware/src` is
   empty). The payload is a bare protobuf `Data`.
2. **`crates/rr-daemon/src/nodeinfo.rs:3-8`, `config.rs:1051-1053`,
   `rr-meshtastic/src/identity.rs:5-16`**: "the default STRICT policy … drops an
   unsigned nodeinfo". [confirmed] Firmware's default is
   `PACKET_SIGNATURE_POLICY_COMPATIBLE` = 0, whose own header comment reads
   *"This is the default: firmware before 2.8 strips signatures when relaying"*
   (`fw:src/mesh/generated/meshtastic/config.pb.h:414-420`), and unsigned
   packets are dropped **only under STRICT** (`fw:src/mesh/Router.cpp:724-727,
   778-790`). Signing is still the right call — it is what makes a first-contact
   nodeinfo verifiable at all (`fw:src/mesh/Router.cpp:684-700`) — but the
   reason is that, not a default that would otherwise drop us.
3. **`crates/rr-meshcore/src/lib.rs:153-155`**: calls the missing `path_len` in
   the TRACE hash "a rare false-recompute case". It is not false-positive, it is
   a false-*negative*: the return leg of a trace differs from the outbound leg
   only in `path_len`, so we suppress it as a dupe (gap 7).

## Deliberately out of scope

Out of scope because this is a monitor + repeater, not a client or a gateway
with a phone attached. Listed so the next audit does not re-raise them.

- Meshtastic: `PhoneAPI`/`StreamAPI`/BLE/USB, `MeshService` and module delivery,
  admin/PKI key exchange, `HopScalingModule`, `TrafficManagementModule`,
  `StoreForwardModule`, `PositionModule` precision policy, X25519 DM encryption
  (`MESHTASTIC_PKC_OVERHEAD`). Replying to NodeInfo/TraceRoute *requests* was
  once listed here; it is now priced as gaps 24/26/27 in
  [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29).
- MeshCore: BLE/USB/serial `Dispatcher` client API, the `CMD_*` companion
  protocol, pairing/login/`ClientACL`, contacts sync, room server, RS232/ESPNow
  bridges, and unicast decryption — that needs the peer's public key plus
  Ed25519→X25519 ECDH (`Identity::calcSharedSecret`, `Mesh.cpp:150-176`), a
  client capability. Only the two plaintext hash bytes are monitor-visible
  (gap 12).
- **Gap 24** (never ACKing a unicast addressed to us) was once listed here as
  out of scope; it is now priced as a gap (~1 d) in
  [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29), because
  `[nodeinfo]` makes us addressable and the reply features (26/27) share its
  prerequisite. The decision it forces — *identity we advertise* vs *an address
  we answer* — is recorded there.
