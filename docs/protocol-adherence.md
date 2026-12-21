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

1. **Frame-size ceilings on the TX path.** This was the only finding that could
   emit something physically wrong on air, and both sides agreed on it. Fixed in
   `2d08b29`.
2. **Relay policy thinner than firmware's.** We forwarded things every real
   node drops, and dropped things firmware forwards. Cost was airtime and
   reach, never correctness. This is where nearly all of the audit has since
   landed.
3. **Decode coverage** — frames we hear and can name but not open (Meshtastic
   AEAD channels we cannot decode at all; a `GRP_DATA` whose plaintext this build
   has no decoder for). **Nearly closed:** the MeshCore header half landed with
   gap 13 (a `CONTROL`/`TRACE`/`GRP_DATA`/`ACK`/`MULTIPART` frame now shows its
   cleartext header) and the `PATH`/`REQ`/`RESPONSE`/`TXT` addressing half with
   gap 12 (both hash bytes in the row, the log line and the viewer). What is left
   is AEAD (10) and the responder gaps.

**State as of 2026-12-21, after every gap in this document: 30 of the 32
landed** (1–20, 22, 24–32), **one kept deliberate** (21), and **one open**: `23`,
the multipart-ACK dedup key (trivial, no operational effect, ~10 min if ever
wanted). Gap `24`, the ACK half, landed with this round behind
**`[relay] unicast_ack`** (default off, so a deployment that does not ask for it
answers nothing new). Every row below carries its own status; *landed* means the
code and the grade named in that row exist and pass (`cargo test --workspace`),
with the commit named. Three grades have a half still un-run, and say so in the
row: gap 4's and gap 15's *sim* shapes and gap 3's *live* witness. **Gap 24's
on-air witness landed 2026-12-21**, with gaps 28 and 30's beside it — a node never
answers a request it never hears (AGENTS fact 21), so all three waited on the
operator's app to originate one; see the *Witnessed on air* note under
[Responding to requests](#responding-to-requests-gaps-24-26-27-28-29-32). P0 and P1 are closed; the
decode-coverage block is closed too (10 landed `246e6a2`). Every relay-policy gap
is closed, and 30 — the missing broadcast clause — turned out to be the reason the
two trace gaps could never be *observed* on air even after 27 and 28 landed their
rewrites.

Nothing found contradicts a verified-hardware fact in AGENTS.md. **Three** of our
own statements about upstream were wrong and are listed in
[Corrections to our own docs](#corrections-to-our-own-docs); two more are this
document's own misreadings, each corrected where it was written: gap 5's third
clause read firmware's RX-edge rule as a TX rule, and gap 23 claimed upstream
normalises a multipart ACK's hash to match a plain ACK's — it does not (it only
excludes the `payload[0]` countdown byte, keeping the `MULTIPART` type).

## Priority — effort, then order

Effort was one experienced session on this codebase, including the test that
grades it. "Grade" is what proves the fix, not a build.

### P0 — closed 2026-12-07 (was: malformed TX, and a cheap flood-amplification fix)

All three landed. The frame ceiling is in `rustmesh-radio::tx_frame`, which is the one
place every TX path passes through, so `ctl send`, `POST /api/send`, advert,
nodeinfo, position and relay are all covered by the single guard.

| # | Gap | Severity | Effort | Grade | Status |
|---|---|---|---|---|---|
| 1 | No 255-byte frame ceiling on TX (both protocols) | **major** | **~1 h** | unit: `tx_frame` refuses 256 B with the length named; sim: a long `ctl send` is refused with the byte budget in the error, not truncated | **landed** `2d08b29` — `MAX_FRAME_LEN` in `tx_frame` covers every caller; `tx_frame_refuses_a_frame_over_the_255_byte_ceiling` + `tx_frame_passes_exactly_at_the_255_byte_ceiling` |
| 6 | MeshCore flood-type gate: we forward `CONTROL`/`MULTIPART`/`TRACE`/`RAW_CUSTOM`/reserved | **major** | **~30 min** | unit: `flood_is_forwardable(type)` — the four types upstream refuses are refused; the captured GRP_TXT/ADVERT copies still pass | **landed** `39e10c8` — gate at `engine.rs:3713`; `flood_is_forwardable` graded both ways plus the reserved range |
| 2 | `from == 0` accepted and relayed (Meshtastic) | **major** | **~30 min** | unit: verdict `Skip` for `from == 0` and for `from == 0xFFFFFFFF`; a snoop test that the neighbour table never gains a `00000000` row | **landed** `8d9549a` — `verdicts_skip_senderless_frames` covers both addresses; `neighbours.rs:1772` pins that a `00000000` row is refused |

**1 — frame ceiling.** [confirmed] `tx_frame` writes
`set_payload_len(frame.len() as u8)` (`crates/rustmesh-radio/src/lib.rs:455`) with no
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
Fix belongs in `rustmesh-radio::tx_frame` (one guard, every caller covered) plus a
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
(`crates/rustmesh-meshtastic/src/lib.rs:99-106`) checks `id == 0`, `from == self`,
broadcast and `hop_limit == 0`, but not `from == 0`, so such a frame is decoded,
given a neighbour row, and relayed.

### P1 — closed 2026-12-07 (was: one honest RX pass, then the two security-shaped gates)

All six landed. 4 and 5 were done together, as advised — same code region (the
header struct and the relay rewrite), one grading run — in `8d9549a`. What
remains in this block is two *half*-grades, both named in their rows: the sim
shape for 4 and the live witness for 3.

| # | Gap | Severity | Effort | Grade | Status |
|---|---|---|---|---|---|
| 4 | `want_ack`/`via_mqtt` flag bits dropped, then re-transmitted as 0 | **major** | **~1.5 h** (with 5) | unit: decode/encode round-trip for all four flag fields; sim: a frame heard with bit 4 set is repeated with bit 4 still set | **landed** `8d9549a` — `flag_bits_round_trip` grades byte-exact decode→encode for all four flag pairs × three hop shapes, and the relay copy is built as `..*h` (`engine.rs:3222`), so every decoded field travels verbatim. **The sim half is open**: no test puts a Meshtastic relay through the scan loop — no `via_mqtt: true` frame is heard-and-repeated anywhere in the suite |
| 5 | `next_hop` ignored as a relay gate and zeroed on the copy; `relay_node` stale when `[device] node_id` is unset; `relay_node` stamped on legacy `hop_start == 0` frames | **major** | in the 1.5 h above | unit: a directed relay request for another node's last byte is declined; a legacy frame is relayed without a stamp | **landed** `8d9549a`, legacy clause 2026-12-07 — `relay_requested_elsewhere_truth_table` grades the decline, the same byte with a *second* identity as a relay, and a `hop_start == 0` frame with a foreign `next_hop` as a relay. Stamp clause: `relay_node: run.my_id.map_or(0, …)`. The third clause needed the correction in the prose below before it could be marked |
| 3 | MeshCore advert forwarded without verifying its Ed25519 signature | **major** | **~1 h** | unit + live: a bit-flipped copy of a captured real advert is *not* forwarded, the genuine one is | **landed** `39e10c8` — `advert_signature_ok` gates the forward at `engine.rs:3732`, graded on the live Corruptedstack capture and a 1-bit-tampered copy. The *live* half is un-run: it needs a peer to witness a refusal |
| 7 | `packet_hash` omits `path_len` for `TRACE` | **major** | **~20 min** | unit: the outbound and return leg of one trace hash differently | **landed** `39e10c8` — `packet_hash_with_path_len` + `trace_hash_distinguishes_outbound_from_return` |
| 8 | MeshCore RX validation: `path_mode == 3` accepted, payload > 184 accepted, payload version > 1 not gated | **major** | **~30 min** | unit: each of the three shapes is `Frame::parse` → `None`, with a fixture per case | **landed** `39e10c8` — `rejects_reserved_path_mode`, `rejects_unsupported_payload_version`, `MAX_PACKET_PAYLOAD` 184 enforced at `lib.rs:161` |
| 9 | Originator retransmits (`hop_start == hop_limit`) dropped as dupes instead of re-flooded | **major** | **~1.5 h** | sim: two copies of a retransmit arrive, and a relay leaves after the second even under `role = client` | **landed** `8d9549a` — `is_originator_retransmit`, graded by `replay::tests::originator_retransmit_relaunches_a_lost_relay` and `…_with_a_queued_relay_does_nothing`; `replay` drives the same `ingress_frame` the scan loop does, so it stands in for the sim |

The prose under each gap describes the state the audit found, with the line
numbers of that checkout: `tx_frame` "with no length check anywhere" is the
*before* picture, kept because the firmware citations in them are the durable
part. The Status column is the now. (`parse_advert` below still does not verify
as it parses — it was never changed to; gap 3 landed as a separate
`advert_signature_ok` gate at the forward decision, which is where MeshCore
answers the question too.)

**3 — advert signature.** [confirmed] `Mesh::onRecvPacket` builds
`message = pub_key ‖ ts ‖ app_data`, verifies, and only then calls *both*
`onAdvertRecv` **and** `routeRecvPacket` (`mc:src/Mesh.cpp:263-283`). Our relay
gate is `pt == PT_ADVERT && !rl.adverts` (`crates/rr-daemon/src/engine.rs:7077`)
and `parse_advert` never verifies
(`crates/rustmesh-meshcore/src/lib.rs:725-745`) even though `identity::verify` exists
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
(`crates/rustmesh-meshtastic/src/lib.rs:63-64,76`), and the relay rewrites the whole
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
`fw:src/mesh/MeshTypes.h:44`). We ignored it on the way in and hard-zeroed it on
the copy, so (a) we flooded a unicast explicitly addressed to a *different*
node's last byte — pure duplicate air every real node suppresses — and (b) we
threw away a directed relay request the intended next hop was waiting for.
Separately: firmware stamps its own last byte on **every** send including
relays (`fw:src/mesh/FloodingRouter.cpp:21-22`,
`fw:src/mesh/NextHopRouter.cpp:116`), while we kept the previous relay's byte
when `[device] node_id` is unset, which made our transmit look like somebody
else's. Both are fixed in `8d9549a`.

**Correction, landed 2026-12-07.** This row's third clause — "when
`hop_start == 0` firmware treats both bytes as invalid … where we stamp anyway" —
read firmware's rule as a *TX* rule. It is an **RX** rule. Firmware nulls both
bytes as it decodes a header ("If hop_start is not set, next_hop and relay_node
are invalid (firmware <2.3)",
`fw:src/mesh/RadioLibInterface.cpp:1013-1015`), so by the time
`perhapsRebroadcast` reads `p->next_hop` it is already
`NO_NEXT_HOP_PREFERENCE` for a pre-2.3 frame — and `FloodingRouter::send:12`
stamps `getLastByteOfNodeNum(getNodeNum())` unconditionally on everything it
sends. The consequence is the opposite direction from the one written down: the
bug was **our gate trusting a legacy frame's raw `next_hop` byte**, declining a
relay every real node performs on traffic whose sender never meant the byte as
anything. `relay_requested_elsewhere` now returns false when `hop_start == 0`
(clause pinned by `relay_requested_elsewhere_truth_table`), and the TX stamp is
untouched, because firmware does not skip it either. The RX-side nulling is
already implicit on our read path: `note_mt_path` computes relays as
`hop_start − hop_limit` (`neighbours.rs:885`), which for `hop_start == 0`
either underflows or is zero, so a legacy frame contributes no relay row — the
same answer firmware reaches by nulling the field.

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

### P2 — twenty-one landed, one kept deliberate, one open (the coverage block)

| # | Gap | Severity | Effort | Grade | Status |
|---|---|---|---|---|---|
| 10 | Meshtastic AEAD (`use_aead`, AES-CCM) channels: no support, and the hash differentiation is unknown to us | **major** (for decode coverage) | **1–2 d** | vector: an AEAD channel's hash (`^0xAE`) arms and opens | **landed** `246e6a2` — both halves, ported from firmware rather than paraphrased: the hash is `h ^ 0xAE` (`Channels.cpp:57`) and the body is AES-CCM with a 12-byte tag last, an 11-byte nonce from packet id then sender, and 8 bytes of AAD holding **both** addresses (`CryptoEngine.h:152-155`, `CryptoEngine.cpp:577-620,685-694`). `[channel] use_aead` arms it and the RX `open` closure branches on the key's own cipher; `ccm 0.5` is the one new dependency. Graded at three levels (the CCM primitive upstream as RFC 3610, the Meshtastic wiring, and end to end through `handle_rx`) |
| 11 | MeshCore transport codes (region scope) parsed and then ignored; our own TX is un-scoped | major | **~4 h** | unit: a scoped flood we cannot resolve is not forwarded; a wildcard scope still is | **landed** `31e1a00`, **corrected 2026-12-10** — `McRelay::transport_allowed` is `allowPacketForward` ported (`simple_repeater/MyMesh.cpp:436-442`) via `RegionMap::findMatch` (`RegionMap.cpp:190-206`): a plain `ROUTE_FLOOD` is untouched; a **wildcard** scope (`transport_codes[0] == 0`) resolves to the wildcard region, which ships flood-allowed, so it is relayed; a **specific** scope is relayed only for a first code `[mc_relay] transport_codes` names (upstream matches `codes[0]` only, `:199`), anything else is "unknown transport code" and refused at the source. The first version refused the wildcard case too (empty table = every scoped flood dropped), which silently stopped relaying scoped client frames — found on air 2026-12-10. `build_transport_flood_frame` gives the harness a scoped frame to refuse; graded on sim in all three directions |
| 12 | MeshCore: REQ/RESPONSE/TXT_MSG/PATH `dest_hash`/`src_hash` never printed | minor→high value | **~1.5 h** | unit: the two hash bytes of a captured unicast are named in the snoop row and viewer | **landed** 2026-12-07 — `Frame::unicast_hashes()` (`rustmesh-meshcore/src/lib.rs:216`) reads the pair at the offsets `Mesh::onRecvPacket` uses; `SnoopEntry::mc_dest_hash`/`mc_src_hash` carry it, `handle_mc` fills it and puts `to=… from=…` on the `rx-mc` line, and the viewer answers an `address` block with a `unicast_note` saying the bytes are public-key prefixes. Graded by `a_unicast_names_its_destination_and_sender_and_nothing_else_does` (the four types yield the pair; `GRP_TXT`/`ADVERT`/`ACK`/`TRACE` yield `None`, and a one-byte unicast yields no half-pair), `a_meshcore_unicast_reports_both_addresses_without_naming_a_node` (row *and* log line from one hearing), `a_meshcore_group_text_invents_no_addresses`, `a_direct_text_is_not_called_a_group_text_and_its_hashes_are_labelled`. **Naming a peer stays open by construction**: resolution needs that node's identity, which a listener with no pairing does not hold — the same limit AGENTS fact 19 records for advert names |
| 13 | MeshCore: `ACK` / `CONTROL` / `MULTIPART` / `TRACE` / `GRP_DATA` payload framing undecoded | minor | **~3 h** | per-type unit test on a hand-built fixture; a sub-type stays a number, not a guess | **landed** `7825a4d` — `Frame::framing` returns the cleartext header `Mesh::onRecvPacket` reads before any secret (`mc:src/Mesh.cpp:116-330`): `ACK`'s confirmed CRC (refused under 4 B), `MULTIPART`'s two packed nibbles plus a sub-typed ACK's CRC, `CONTROL`'s sub-type with its release bit, `TRACE`'s tag/auth/`path_sz`/level count, `GRP_DATA`'s channel byte and sealed length. **Framing, not decoding** — `CONTROL`'s sub-type stays a number (this module names payload types, not control frames), `GRP_DATA` is never opened, and `NotFramed` yields no field rather than an invented one. Served as `mc_framing` on the snoop row and rendered by the viewer as content with a caveat saying what stays sealed (`3dc4d25`) |
| 14 | Hop-limit **upgrade** replacement | minor | **~2 h** | sim: a second copy heard with more hops left replaces the queued item | **landed** `42b02d0` — `Dedup::note` returns `upgraded`, the loop's upgrade branch is `engine.rs:3039`, graded by `a_copy_with_more_hops_left_replaces_the_queued_relay` (a better copy pulls ours and queues instead; an equal one does not) and `dedup::tests::an_upgrade_beats_the_best_copy_ever_seen`. Driven through `Run`/`hear`, not `rustmesh-sim` |
| 15 | Queued relays never re-backed-off | minor | **~2 h** | sim: two queued relays leave on the re-rolled grid, not bunched | **landed** `09c46f3` — `redraw_delay_ms` + `reschedule_front`, the engine's re-backoff line at `engine.rs:3361`. Graded at the function level (`an_overdue_relay_gets_a_fresh_draw_of_its_own_window`, `a_relay_still_waiting_keeps_what_it_owes`) and at the empty-queue edge (`an_empty_queue_has_no_relay_to_retime`, `engine.rs:6382`). **The two-relay sim shape is open**: no test observes two queued relays leaving on different draws |
| 16 | `portnum == 0` counted as a successful open | minor | **~15 min** | unit: `data_decode` → `None` for portnum 0 | **landed** `bf37fc1` — `an_explicit_portnum_zero_is_not_a_decode`, which also pins that an absent `portnum` is not a decode either |
| 17 | `SeenCache` TTL expires a still-populated table; firmware has no expiry | minor | **~30 min** | unit: a `(from,id)` re-heard after `ttl_s` is still a dupe while the ring holds it | **landed** `559a690` (default `ttl_s = 0`, `dedup.rs:102,178`); grade added 2026-12-07 — `a_zero_ttl_row_is_a_dupe_until_the_ring_evicts_it` proves the hour-later re-hearing is still a dupe and that a non-zero TTL still expires. Verified to grade: reverting the zero-TTL clause fails it |
| 18 | MeshCore dedup TTL 600 s vs upstream's timestamp-less 160-entry ring | minor | **~15 min** (config only) | unit: default TTL ⇒ no expiry, non-zero TTL still honoured | **landed** `39e10c8` — `seen_ttl_s` defaults to 0 (`config.rs:2291`); `seen_ring_zero_ttl_never_expires_but_still_evicts` and `seen_ring_dedups_within_ttl` are the two halves of the grade |
| 19 | `relay_node = 0` on our own `[nodeinfo]` broadcast | minor | **~10 min** | unit: the header our own nodeinfo plans carries our last byte | **landed** `559a690` (`nodeinfo.rs:362`); grade added 2026-12-07 to `what_leaves_is_a_signed_nodeinfo_a_peer_can_read` — the planned frame is decoded as a peer decodes it, and `relay_node == node_num() as u8`, `next_hop == 0`, `want_ack`/`via_mqtt` both clear |
| 20 | socket TX invents `0xF00D1A2B` when `[device] node_id` is unset | minor | **~30 min** | unit: the send is refused with the reason, not sent as an unverifiable node | **landed** `559a690` (refusal at `engine.rs:1112` and the frame builder; `validate` refuses a malformed id up front); grade added 2026-12-07 — `mt_socket_frame` was split out of `tx_from_socket` so the decision is testable with no radio, and `a_send_with_no_node_number_is_refused_not_invented` grades the refusal, the absence of the old invented address, and that an identity produces a frame addressed to it |
| 21 | own-copy suppression is permanently `LOOP_DETECT_STRICT` | minor (deliberate) | **~1 h** if relaxed | doc + unit; upstream default is `MINIMAL` = 3 self-appearances for a 1-byte hash (`mc:examples/simple_repeater/MyMesh.cpp:396,911`) | **unchanged, deliberate** — `flood_would_loop` is one sighting (`rustmesh-meshcore/src/lib.rs:840-846`), graded by `flood_loop_detects_own_hash` and the test that runs fact 20's captured foreign copy both ways. Kept: a repeater that re-floods its own copy is a storm, and `same_slot` is already opt-in on top of this |
| 22 | advert-name comparison `>=` vs strictly newer | minor | **~5 min** | unit: an equal timestamp does not overwrite the row | **landed** `bf37fc1` (`neighbours.rs:960`, `is_none_or` with a strict `>` on the held stamp); grade added 2026-12-07 — `an_equal_advert_timestamp_is_a_copy_not_a_rename` re-stamps a held advert with an *equal* timestamp and a different name and type, and asserts nothing moved. Verified to grade: changing `>` to `>=` renames the node to "Impostor" and fails it |
| 23 | multipart-ACK dedup key differs | trivial, **no operational effect** | **~10 min** if ever | unit: the countdown steps of one multipart ACK batch hash alike | **open, and the original row was wrong about upstream** — corrected 2026-12-07. The real asymmetry is narrow: `Mesh::routeRecvPacket` builds a tmp packet with `tmp.header = pkt->header` (type stays `MULTIPART`, `mc:src/Mesh.cpp:307`) and `tmp.payload = &pkt->payload[1]`, `payload_len − 1` (`:310-311`), so the `remaining` countdown in `payload[0]` is **excluded** from the hash and the 3→2→1 steps of one batch are one `wasSeen` entry — not "a multipart ACK and its plain ACK share one hash" (the plain ACK is `PAYLOAD_TYPE_ACK` in the header, `createAck` at `:561-567`, a different type byte, so it never shares a hash with a MULTIPART either). We hash `type ‖ payload` whole, so the countdown is in our key. **Nothing depends on it**: gap 6's gate (`flood_is_forwardable`, `engine.rs:3736`) never forwards MULTIPART, so the only place the key is used on a MULTIPART frame is our own RX ring (`engine.rs:3568`), where three countdown steps arriving as three "new" rows is three honest hearings of three distinct air frames. Implementing the strip changes dedup on frames we refuse to relay — no test would grade a behaviour an operator can see |
| 24 | Meshtastic unicast to us is never ACKed | minor, **scope** | **~1 d** | unit + sim: `want_ack` draws `Routing{NONE}`; an answer heard directly draws a 0-hop ACK; an unhandled `want_response` draws `Routing{NO_RESPONSE}`; nothing is ACKed with the key off | **landed** (this round) behind **`[relay] unicast_ack`**, default **off** — `responder::AckKind` + `offer_ack` implement firmware's three `ReliableRouter::sniffReceived` arms (`fw:src/mesh/ReliableRouter.cpp:95-160`): a request (`want_ack && !is_answer`) → ACK; an answer heard **directly** (`hop_start >= hop_limit`) or with `next_hop == us` → 0-hop ACK; `want_response && !handled` → NAK `Routing{error_reason: NO_RESPONSE}` (`RoutingModule.cpp:64-80`). The answer is built fresh by `crypto::data_reply` (fact 49's rule: no `want_response`, no `dest`, `request_id` set). Two of `Refusal`'s six arms **claim** the request and so suppress the NAK, mirroring firmware's `ignoreRequest` (`NodeInfoModule.cpp:153/:159`). **Deliberately not ported**: ACK suppression — firmware allows several ACKs of one packet "in case the our first ack gets lost" (`ReliableRouter.cpp:110-112`). Off by default so an existing config's air is unchanged |
| 25 | `RegionInfo` cannot express `override_slot == -1`; `bw_khz = 62` truncation reaches `slot_time_ms`/airtime | minor | **~1 h** | unit: a `-1` region and a 62.5 kHz row derive the firmware values | **landed** `995ca6f` — `override_slot: i16` with the `OVERRIDE_SLOT_PRESET_HASH` arm (`presets.rs:969,1033`, `the_preset_hash_arm_agrees_with_the_channel_hash_arm`), and `airtime::bw_hz` as the one table that knows 62 means 62 500 Hz (`the_half_khz_bandwidths_are_the_firmware_ones`), which `role::slot_time_ms` divides by |
| 26 | Meshtastic: a `want_response` NODEINFO_APP addressed to us is never answered | missing feature | **~0.5 d** | see [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29-32) | **landed** `55138c2` — a unicast signed `User` back to the requester (`nodeinfo::reply_frame`, framed by frame `MeshModule.cpp:264-283`), addressed `to` the requester with its `request_id`, hop limit from `getHopLimitForResponse` (`RoutingModule.cpp:64-80`), per-sender suppression of firmware's 12 h (`NodeInfoModule.cpp:16,38-45`), gated on our node number (`responder::offer`). Graded on a simulated board end to end; **also fixed** the two upstream-format bugs it exposed — `SignedData::meta` hardcoded `request_id`/`reply_id` to 0 and `parse_data` skipped every fixed32, so an id-bearing reply could not verify. **Corrected** `9b63690`: the trace half this row claimed was gated on `[nodeinfo]` (a trace needs no identity), and the reply was built into `route_back` with our id on it instead of into `route` with only our level (`TraceRouteModule.cpp:143-146`, `isToUs` → `SNRonly`) — the operator's on-air symptom. Both fixed; the trace path is now independent of the signer, and the reply carries the request's hops plus one level with an empty `route_back`. |
| 27 | Meshtastic: a relayed TRACEROUTE_APP frame is copied verbatim, never rewritten with our hop | **fidelity bug** | **~0.5 d** | unit: a relayed trace comes out with our node id and measured SNR on the array the request's direction names, index-aligned with a padded-hop placeholder | **landed** `573c688` — `ports::RouteDiscovery::with_self_appended` ports `insertUnknownHops`+`appendMyIDandSNR` (`TraceRouteModule.cpp:151-155,371-405`) over the raw quarter-dB `Vec<i32>` wire shape, and `engine::rewrite_trace` re-encrypts with the key that opened the frame — legal because the relay header preserves `from`+`id`, which are the whole CTR nonce. `crypto::data_with_payload` swaps only field 2, so `bitfield`/`request_id`/`dest` survive byte-for-byte and nothing a peer re-decodes changes. A rewrite that would pass the 255-byte ceiling is **refused** and the copy relayed unrewritten (`stats.trace_rewrites_refused`), because a short trace beats a missing one. Substrate also landed: `snr_towards`/`snr_back` were being read as `fixed32` (wire type 5) when firmware writes `repeated int32` packed varints — every real frame decoded to an **empty** SNR list, so the viewer printed `[]`. Now `route_snr` yields `None` for the `INT8_MIN` sentinel and an out-of-range value alike |
| 28 | MeshCore: a direct-routed TRACE frame whose next hop is us is dropped — the relay matched the wrong bytes | **fidelity bug** | **~2–3 h** | unit: the next hop is matched positionally in the payload's hop list, an SNR is appended to the header path, and the 6-bit boundary is respected; sim: the scan loop reforwards a trace whose *next hop* is us | **landed twice** — `2d3ce7a` added the engine hook and `relay_trace`, but that function scanned the header **path** for our prefix; on a trace that array holds **SNR bytes**, not hops (`mc:src/Mesh.cpp:61`), so nearly every trace died at our door. **Fixed `8c0cc14`**: match `payload[9 + (path_hops << path_sz)]`, entry `1 << (flags & 3)` (`Mesh.cpp:50-58`); the destination arm (`offset >= len`) is left alone (a repeater's `onTraceRecv` is a no-op); payload verbatim. Tests rebuilt to firmware's layout (hop list in payload, SNRs in header path, 2-byte entry, 62/63-SNR boundary) |
| 29 | MeshCore: a zero-hop CONTROL DISCOVER_REQ is never answered | missing feature | **~0.5 d** | unit + live: a DISCOVER_REQ for repeaters draws a DISCOVER_RESP carrying our public key and the request's tag | **landed** `2cda9b9` — `parse_discover_req`/`build_discover_resp` frame firmware's reply (`CTL_DISCOVER_RESP | ADV_TYPE_REPEATER`, snr×4, the request's tag, key cut to 8 bytes for a prefix-only ask), `should_answer_discover` ports the filter/`since` guard, and the engine answers a zero-hop CONTROL request with a zero-hop reply at `getRetransmitDelay × 4`, under firmware's `RateLimiter(4, 120)`. Graded on a simulated board |
| 30 | **`rebroadcast_verdict` required `is_broadcast()`, so no unicast was ever relayed** — every private message and every traceroute on the net, in both directions | **fidelity bug, the largest one in this audit** | **~30 min** | unit: a unicast to a third node is `Relay`, one addressed to us is `Skip`, `to == 1` is `Skip`; sim: a unicast trace request we are not the target of leaves with our hop appended, `to`/`from` untouched and one hop spent | **landed 2026-12-09** — firmware's condition is `!isToUs(p) && !isFromUs(p)` (`fw:src/mesh/NextHopRouter.cpp:266`) and contains **no broadcast test**; a repeater relays a unicast, because that is the only way a traceroute travels at all (`launch` sets `p->to = node`, `setReplyTo` sets `p->to = getFrom(&to)` — `fw:src/modules/TraceRouteModule.cpp:735`, `fw:src/mesh/MeshModule.cpp:268`). `to == BROADCAST_NO_LORA` is added to the early `Skip` (`NextHopRouter.cpp:261-262`) because it stopped being caught by the broadcast test. Graded by `a_unicast_trace_for_another_node_is_relayed_not_skipped`, which **fails with `rx=1, aired=0`** when the old clause is restored |
| 31 | Our trace **answer** carried the request's `Data` envelope: `want_response` set, the request's `dest`, `bitfield: 3`, and no `request_id` | **fidelity bug** | **~30 min** | sim: the frame a trace request draws back has `request_id == Some(the request's id)`, `want_response` clear, `dest == None`, `bitfield == Some(0)` | **landed 2026-12-09** — `crypto::data_reply` builds the fresh `Data` firmware builds (`allocDataProtobuf` encodes into a zeroed packet from `allocForSending`, then `setReplyTo` adds only `request_id` — `fw:src/mesh/ProtobufModule.h:43-55`, `fw:src/mesh/Router.cpp:372-386`, `fw:src/mesh/MeshModule.cpp:264-278`). The first version swapped only the payload with `data_with_payload`, and `Router::handleReceived` re-derives `want_response` from the bitfield (`fw:src/mesh/Router.cpp:1088`), so **the node we answered replied to our reply**. `4472553` in the 2026-12-09 capture is the reference shape: `request_id: 4219615896, bitfield: 1`, neither `want_response` nor `dest` set |
| 32 | MeshCore: unicast `REQ`/`ANON_REQ` addressed to us are never answered — a client that knows our key gets no clock sync, no stats and no neighbour list back | missing feature | **~1 d** | unit + sim: a flood status request draws a PATH return bundling `RepeaterStats`; an anon clock draws the 9-byte answer; a replay and the fifth anon in the window are refused; a stranger draws silence | **landed 2026-12-20** — `rustmesh_meshcore::unicast` (the `Utils::encryptThenMAC`/`MACThenDecrypt` envelope and the request/reply codecs at firmware's offsets), `Keys::shared_secret` (the ECDH over Ed25519 keys — `mc:lib/ed25519/key_exchange.c`, scalar `clamp(SHA-512(seed)[..32])`, peer Edwards→Montgomery with the sign bit masked — graded against firmware's own C arithmetic by `tools/mc-ecdh-oracle`), and `rr-daemon::mc_requests` (per-sender replay watermarks, `anon_limiter(4, 180)`, `SERVER_RESPONSE_DELAY` 300 ms through the duty-budgeted queue). Answered: the anon clock+status (direct-routed only, as firmware gates it), REQ status, REQ telemetry (an honest empty LPP buffer — this node measures no sensors), REQ neighbours v0. **Deliberately unanswered**: the whole admin family (login, ACL 0x05, owner 0x07, regions, CLI commands) — operator decision "no admin for now". The sender of a REQ resolves through the MAC: up to four candidate full keys from the neighbour table (`mc_pubkey`), each one's ECDH secret tried until the truncated HMAC verifies — firmware's "max 4 matches supported ATM" (`mc:src/Mesh.cpp:141`). An opened request is never reforwarded (`markDoNotRetransmit`, `Mesh.cpp:186`); a flood REQ's answer is a PATH return bundling the response, a direct REQ's a flooded datagram, a direct anon with a supplied reply path goes direct along it. Graded end to end on a simulated board (four tests); the on-air witness needs the operator's app to originate a request (AGENTS fact 21 — we cannot originate one ourselves) |

Gap 30 is the one the operator's report found ("I was able to see the tr message
go out, and come back, but it looks like rustrepeater can't handle it"), and it
is bigger than traceroutes: under the old clause **no private message between two
other nodes was ever repeated by us either**. The capture that proves the relay
exists on air is two *other* repeaters re-sending one packet id with the route
grown between them (`4472551` `[dmbs]` → `4472552` `[dmbs, csbot]`, `to = 🦊` on
both). Gap 31 is the reason an answered trace then went round twice.

Fixing 30 changes what `handle_rx` puts on air for every unicast, so two
consequences were checked rather than assumed. The **directed-relay** gate
(`relay_requested_elsewhere`) was already the thing that suppresses a unicast
whose `next_hop` names somebody else — firmware's own `NextHopRouter.cpp:273` —
so opening unicasts does not make us flood a frame explicitly addressed to
another node's last byte. And the cross-radio path is **unchanged**:
`engine::ingress_frame` still declines to offer a Meshtastic frame whose `to` is
not the broadcast (and a MeshCore frame that is not a flood) to the bridge, so a
unicast is now repeated on the radio that heard it and goes no further. Shifting
a private message between two of our own radios is a policy the operator has not
asked for and cannot configure; if it is ever wanted, that line is where it
starts, and gap 30 is why it would need a `[bridge]` key of its own rather than
a silent widening.

### Totals

**Original estimate vs now.** The estimates below are the audit's, kept so the
remaining work is comparable to what was quoted.

- P0: **~2 h — closed.** Three changes, all cheap; gap 1 was the only on-air
  correctness bug **the audit found**. That clause is now load-bearing: gaps 30
  and 31, both on-air correctness bugs, were found by the operator's own
  traceroute on 2026-12-09, not by either read-only pass. What the audit
  systematically under-covered is a *missing* condition — it compared every rule
  we implement against firmware's and found it right, and never asked which
  firmware rule our rule silently stood in for. `!isToUs && !isFromUs` and
  `!isToUs && !isFromUs && is_broadcast` both pass a reading-comprehension
  review of `rebroadcast_verdict`; only a trace on air tells them apart.
- P1: **~4–5 h — closed**, including the two security-shaped gates (3's advert
  signature, 8's RX validation).
- P2: **~2.5–3.5 d** estimated; **20 of 23 landed** (10–20, 22, 25–32), **21 kept
  deliberate**, **2 open** (23, 24). The AEAD item
  (10) is over half of what remains and is the only open gap that adds a *new
  decode capability*. **Both fidelity bugs are now closed**: a relayed
  Meshtastic trace carries our hop, and a MeshCore trace through us is
  reforwarded with our level instead of dying at our door. 30 and 31 cost ~1 h
  together and were the two highest-impact items in the whole document.
- Beyond the tables: the responder surface (24, 26, 29) is **~2–3 d** and is
  where a repeater stops being passive — 27 and 28 needed no responder at all,
  only a rewrite of the copy each already relayed — see
  [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29-32).

**Three half-grades stand between "landed" and "proven"**, each named in its
row: gap 4's sim shape (no test hears a `via_mqtt` frame and repeats it), gap
15's two-relay sim shape (the re-draw is graded per call, not as two relays
leaving on different draws), and gap 3's live witness (a peer confirming we
declined a forged advert). None is a code change; all three need a run rather
than a patch.

## Detail — Meshtastic

Gaps 1, 2, 4, 5, 9, 14, 15, 16, 19, 20, 24, 25, 26, 27 above. The remainder of
this section is the fine print that P0/P1 will need.

- **Dupe-cache key matches upstream exactly**: `(sender, id)`
  (`fw:src/mesh/PacketHistory.cpp:85-86,108`) ≡
  `crates/rr-daemon/src/dedup.rs:32-52`. What differs is only the TTL (gap 17):
  `PacketHistory` finds a live `(sender,id)` row with no timestamp test at
  default size; our `check_and_record_unix` adds `now.duration_since(e.at) <=
  ttl` to the same ring (`rr-daemon/src/dedup.rs:38`), default 600 s
  (`crates/rr-daemon/src/config.rs:2135`).
- **`to == 1` (`NODENUM_BROADCAST_NO_LORA`)**: firmware returns early
  (`fw:src/mesh/NextHopRouter.cpp:261-262`). Our `is_broadcast()` is
  `0xFFFFFFFF` only, so while the verdict also required a broadcast this id was
  `Skip` for the wrong reason and needed no change. **Gap 30 reversed that**:
  once a unicast can be relayed, `to == 1` is the one destination the broadcast
  test had been accidentally protecting, so it is now an explicit clause of the
  early `Skip` (`rustmesh-meshtastic/src/lib.rs`, pinned in `verdicts`).
- **`hop_limit` decrement on relay is the correct default**: firmware's own
  first-hop path always decrements (`Router::shouldDecrementHopLimit`,
  `fw:src/mesh/Router.cpp:255-301`) ≡ `engine.rs:2667`.
- **We are addressable but never answer.** `POST /api/send` and `[nodeinfo]`
  give us a node number peers can DM; firmware ACKs `want_ack` only when
  `isToUs(p)` (`fw:src/mesh/ReliableRouter.cpp:123-152`), so silence *in
  transit* is exactly right and silence *addressed to us* is a client feature we
  do not have. Nothing in the tree encodes a `Routing` message today
  (`ports.rs` only decodes one). Priced as gaps 24, 26, 27 — see
  [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29-32).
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
  (`crates/rustmesh-meshcore/src/lib.rs:85-112`) does none of the four, so we display
  as valid a frame no node on the net accepts, and gap 6 means we may also
  re-transmit it.
- **Gap 11 detail.** [confirmed] `examples/simple_repeater/MyMesh.cpp:436-443`:
  a flood whose transport code resolves to no region is *not* forwarded —
  "unknown transport code, or wildcard not allowed for FLOOD packet" — and
  `:424` spells out the other half: *"un-scoped would be dropped at hop 0 by
  repeaters running `flood.max.unscoped=0`"*. We parse the codes and never look
  again (`crates/rustmesh-meshcore/src/lib.rs:85-92`), preserve them verbatim on the
  copy (`:648-651`), and originate everything through `build_flood_frame` with
  none (`:170-177`), including the advert and the group text. Two separate
  fixes: a forward gate (needs a small known-code table), and an optional
  `transport_codes` for our own TX so a net that runs
  `flood.max.unscoped = 0` does not silently kill our adverts at hop 1.
- **Gap 12 landed; gap 13 framing, ready to implement.** The
  `REQ`/`RESPONSE`/`TXT_MSG`/`PATH` pair — `dest_hash(1) ‖ src_hash(1) ‖ mac(2) ‖
  ciphertext`, both hash bytes in the clear — is read by `Frame::unicast_hashes`
  and rendered in the row, the log line and the viewer. Firmware's own logger
  prints `[src -> dest]` for exactly these types (`mc:src/Dispatcher.cpp:231-235`,
  framing at `mc:src/Mesh.cpp:130-137`), the same pair the accessor returns as
  `(dest, src)`. What is left of this list is the other five: `ACK` is a 4-byte LE
  `ack_crc`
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
  (`crates/rustmesh-meshcore/src/presets.rs:171-183`), the conflict is stated in the
  row's own note and pinned by a test (`:723-728`). Keep or change is an
  operator call against real Australian air, not something this reference can
  settle. The other non-US rows (`AU_WIDE`, `AU_MID`, `AU_SA_WA`, `AU_QLD`,
  `EU_UK_*`, `CZ_NARROW`, `EU433_*`, `NZ_WIDE`, `PT433`, `VN_*`) have **no
  counterpart in `references/meshcore`** — that file says outright that presets
  live on the MeshCore App API server. They are unverifiable here and
  `presets.rs`'s notes already say so.

## Responding to requests (gaps 24, 26, 27, 28, 29, 32)

A repeater that advertises an identity is *addressable*, and firmware's nodes
answer the requests that land on them. These are the things upstream does that
we don't, verified against the vendored trees. Two are **fidelity bugs in
traffic we already relay** (27, 28); three are missing reply features (26, 29,
32); one is the ACK half (24). They shared one prerequisite, and it is
**landed**
(2026-12-07): `data_decode` returns `(portnum, payload)` and drops the rest of
the `Data` message, so `want_response`/`want_ack`/`request_id` never reached a
decision. `crypto::data_request` now decodes fields 3/4/5/6/7/9
(`mesh.pb.h:2621-2631`) without reshaping `data_decode`'s tuple — eight callers
depend on it, and a decryption check needs only the port and the payload. The
packet viewer reads it today: a frame that asked for an answer is summarised as
one, and the `request` block names the `request_id` a reply would have to carry.
The other half every one of these needed — a TX path for a frame the scan loop
did not schedule — landed with 29 and is shared by all of them: a reply is
parked on the duty-budgeted `TxQueue` at `Priority::Direct` and leaves between
dwells, on the air it arrived on, so the scan loop still owns the radio.

**Witnessed on air, 2026-12-21** (gaps 24, 28 and 30). None of these could be
witnessed by the bench alone: a node never repeats or answers its own frames
(AGENTS facts 21, 29), so each needed the operator's app to originate one. Three
frames from that session, on the two deployed boxes:

| what | the evidence |
| --- | --- |
| **30** — a unicast is relayed | `rx from=A20A12D0 to=F67F8F28 id=DFBB80D2 hop=4/7` — unicast, carrying a traceroute — then `relay queued slot=meshtastic-1 hop=4->3 … trace route=3->4 snr=6.00 dB`. The same packet on the second box at `hop=3->2 … route=4->5`. The old `is_broadcast()` clause skipped exactly this frame. |
| **24** — the ACK | a trace addressed to fadeface drew `trace reply -> 05EF4E9D request_id=09EB77A1` **and** `ack -> 05EF4E9D id=09EB77A1`, both leaving as `on air … prio=Direct … mode=0x20 irq=0x0001` half a second apart; the peer answered with `portnum=5 acknowledgement` rows. Two ACKs of one packet is firmware's behaviour, not a bug (`ReliableRouter.cpp:110-112`). |
| **28** — the TRACE relay, positionally | `mc TRACE direct hops=0 … len=12` heard, `mc trace TRACE -> slot meshcore-2 len=13 hops=1` queued — **one byte longer**, our stamp appended, fact 20's shape — and `on air … TRACE len=13 … irq=0x0001`. |

**Not yet witnessed: a trace that terminates at us** (28's destination arm, and
the `mc trace ends here` record this round adds). No such frame has been heard;
the arm is graded by test only, and a `None` from `trace_hops()` stays firmware's
`incomplete`, never a destination.

### 24 — Meshtastic ACK / NAK — **landed** (opt-in)

[confirmed] Firmware ACKs on behalf of the destination in `ReliableRouter::
sniffReceived` (`fw:src/mesh/ReliableRouter.cpp:95-160`), and it does it for
three distinct shapes:

- a **request** to us that asked to be confirmed — `want_ack` and not itself an
  answer — draws `Routing{error_reason: NONE}`;
- an **answer** to us (so the original requester hears its own packet back)
  draws the same ACK when it arrived **directly** (`hop_start >= hop_limit`) or
  with our byte as `next_hop`, which is how firmware knows it is the intended
  recipient of the reply and not a listener three hops on;
- a frame that asked for an answer (`want_response`) that **no module here
  handles** draws `Routing{error_reason: NO_RESPONSE}` — one code for every
  failure, so a remote cannot probe which PSKs are good (`MeshModule.cpp:
  224-236`, `RoutingModule.cpp:64-80`).

`responder::offer_ack` ports those three arms and `responder::AckKind` names
which one fired. The answer is built by `crypto::data_reply`, the fresh `Data`
firmware builds — no `want_response`, no `dest`, `request_id` = the request's id
(the fact-49 bug: reusing the request's envelope made the node we answered reply
to our answer). Hop limit comes from `hop_limit_for_response`, the same helper
the nodeinfo and trace answers use.

**Two of `Refusal`'s six arms claim the request** and so suppress the NAK:
`Suppressed` (the 12 h per-sender nodeinfo window) and `NotArmed` (no
`[device] node_id`). Those are firmware's `ignoreRequest` — a module that *has*
the request and chose not to answer (`NodeInfoModule.cpp:153/:159`) — and the
framework does not NAK after it. The other four (`NotForUs`, `WrongPort`,
`NoIdentity`, `AlreadyAnswered`) say no module took it, which is exactly when
the NAK is owed.

**Not ported, deliberately**: ACK suppression. Firmware allows several nodes to
ACK one packet "in case the our first ack gets lost"
(`ReliableRouter.cpp:110-112`), so a frame this radio hears three times earns
three answers. A suppression window here would look like an improvement and would
make the net's own redundancy worse.

`[relay] unicast_ack` gates the whole thing and defaults to **off**, because this
is new air on a deployment that today answers a nodeinfo request and a traceroute
and nothing else. A monitor run may queue the answer, and the TX path's existing
`tx refused: … is a monitor run (RX only)` arm keeps it off the air — the same
shape every other destination-side reply uses, so "RX only" is enforced in one
place rather than once per feature.

### 26 — Meshtastic NodeInfo reply — **landed**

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

**Landed `2d3ce7a`.** Before it our MC gate was flood-only, so **a TRACE whose
path ran through us was dropped and the trace died at our door**. Two shapes
that are easy to conflate, and the difference is the whole fix:

- **A relay appends to `path[]`**, not the payload: `pkt->path[pkt->path_len++]
  = (int8_t)(getSNR()*4)` (`mc:src/Mesh.cpp:61` — "append SNR (Not hash!)").
  `sendDirect`'s payload-append (`:698-706`, which zeroes `path_len`) is the
  *originator's* layout, so copying it from there would corrupt the frame.
- **The match is positional in the payload**, not a scan of `path`: with
  `n` SNRs collected, firmware tests `payload[9 + (n << path_sz)]` for our
  prefix at entry size `1 << (flags & 3)` (`:48-58`). The header `path` is
  only where relays stamp their SNR (`:61`) — reading it for hops is the
  bug `8c0cc14` corrects.

`relay::relay_trace` ports that arm as a pure function (`TraceRelay`:
`Reforward`/`NotOurs`/`TooShort`/`PathFull`), and the engine sends a non-flood
frame naming us to `mc_trace_relay` before the flood gate. Its boundary is the
**6-bit count**, not the array's 64 bytes: appending at 63 entries wraps
`path_len` to `0x40`, which a peer reads as size 2/count 0 and loses every hop
— the test at the boundary caught exactly that. No reply path was needed (the
destination's `onTraceRecv` is an empty virtual on repeaters), which is why it
landed in hours.

**The destination arm — recorded, never answered** (2026-12-21). A trace whose
hop list runs out at our door (`offset >= len`, `Mesh.cpp:56`) is the one TRACE a
repeater does not forward, and the operator's question was whether we should
answer it. We should not, and the reason is a client fact rather than a policy
choice: the vendored tree's only `onTraceRecv` override is the **companion
build**'s, and what it does with the finished trace is push
`PUSH_CODE_TRACE_DATA` (0x89) down its own serial/USB link to the app attached to
*that* node (`mc:examples/companion_radio/MyMesh.cpp:855`). The repeater build's
`onTraceRecv` is an empty virtual (`mc:src/Mesh.h:107`), and the originator
expects nothing back — it is sitting on a `TRACE` it sent and reading its own
replies. There is **no reply frame to invent**, so inventing one would be
inventing protocol. What a headless repeater owes the operator instead is the
evidence: `mc_trace_end` logs `mc trace ends here (slot …)` with the tag, the
levels and the hop list, and the snoop row's `preview` says the same, so `/api/
snoop` shows the arrival and an offline capture keeps it. The record sits
**above** the `monitor || !mc_relays(cfg)` gate in `handle_mc`, because the ring
row is pushed before that gate — a log line below it would make the two
renderings of one hearing disagree about whether the hearing happened. Flood-
routed traces still never match: `Frame::trace_terminates()` requires
`is_direct()`, as firmware's arm does.

Two things the same round corrected, both the **same bug as `8c0cc14` wearing a
different hat** — reading a TRACE's header path as relay entries:

- `McFraming::Trace` claimed a `snr_levels` field it never filled. It now answers
  `path_sz`, `entry_bytes`, `targets` (hop entries the originator listed), `levels`
  (bytes in the header path) and `terminates`, computed by `Frame::trace_hops()` /
  `trace_entry_size()` / `trace_terminates()` — one predicate the engine,
  `relay_trace` and the framing view all share, so none of them can drift back
  into scanning the wrong array. `relay_trace` answers a distinct
  `TraceRelay::Terminates` rather than filing the destination under `NotOurs`.
- The packet viewer rendered those SNR bytes as a relay list — `0xb4`, `0x2c`
  as "two relays", naming nodes that were never on the path. A TRACE row now
  renders `+11.00 dB` per byte, its `structure[]` names the array `snr_levels`,
  and `path_note` says what the bytes are.

### 29 — MeshCore DISCOVER reply — **landed**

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

### 32 — MeshCore unicast request answers — **landed**

[confirmed] The four request families a client can send a repeater that is not
an admin query, all of them verified against the pinned v1.18.0 tree:

- **ANON_REQ 0x03 (clock + status)** — the one request a node that has never
  met us can make. Direct-routed only: firmware gates all three data sub-types
  on `packet->isRouteDirect()` (`mc:examples/simple_repeater/MyMesh.cpp:585-591`),
  and a flood ANON_REQ that opens is marked do-not-retransmit and not answered.
  The reply is firmware's 9 bytes — the sender's stamp echoed as a tag, our
  clock, one features byte (0: no bridge, forwarding not enabled) — under
  `anon_limiter(4, 180)` (`MyMesh.cpp:869`). A request whose body carries a
  reply path (`0xFF` = "flood instead") gets the answer **direct** along that
  path, `chooseReplyRoute`'s supplied-path leg.
- **REQ 0x01 (get status)** — "guests can also access this now"
  (`MyMesh.cpp:213`). The 56-byte `RepeaterStats` (`MyMesh.h:44-62`) carries
  the values this daemon has — queue length, packets heard/sent, air time,
  uptime, flood sends, receive errors, the radio's last RSSI/SNR — and zeros
  for the ones it does not measure (battery, noise floor, the dup/route
  counters), because a number a client reads at a fixed offset should not be a
  guess. `n_sent_flood` is `stats.mc_fwd`, a documented approximation: it
  counts every MeshCore frame this run queued, forwards and answers alike.
- **REQ 0x03 (get telemetry)** — the stamp and an **empty** LPP buffer: this
  node measures no sensors and reads no battery, and an entry it cannot source
  is an entry it does not send.
- **REQ 0x06 (get neighbours v0)** — the rows this radio has heard **directly**
  at least once, sorted by the request's `order_by`, sliced by its
  `count`/`offset`, packed into firmware's 130-byte results buffer
  (`MyMesh.cpp:342`). Firmware's own list is narrower — zero-hop *repeater*
  adverts only (`MyMesh::onAdvertRecv`) — and the deviation is written down in
  `mc_requests`: "nodes this antenna has heard itself" is the honest answer
  from a store that counts hearings, not advert types.

The sender of a REQ is a 1-byte `src_hash`, so the reply's secret resolves
through the MAC: up to four full keys from the neighbour table (the new
`NodeExtra::mc_pubkey`, set from every advert — replayed ones included, since
the key is a fact about the sender, not a claim its timestamp gates), each
one's ECDH secret tried until the truncated HMAC-SHA256 verifies. No candidate
means no answer *and no suppression* — the frame still takes the relay path,
which is firmware's own shape (`found` stays false, `markDoNotRetransmit`
never runs). The ECDH itself is `ed25519_key_exchange`'s arithmetic — scalar
`clamp(SHA-512(seed)[..32])`, peer converted Edwards→Montgomery with bit 255
masked — and `tools/mc-ecdh-oracle` grades it against firmware's C, including
a sign-bit peer and the firmware test client's own key.

The replay guard is firmware's `timestamp > client->last_timestamp`
(`MyMesh.cpp:678`), per sender, capped, and **run-local**: firmware persists
the watermark in its ACL, and the benign direction of forgetting it (one extra
answer to a replayed request after a restart) is written down rather than
papered over with a state file full of per-peer timestamps.

Graded end to end on a simulated board — an anon clock direct along a supplied
path and flooded on `0xFF` with the fifth-in-window refused; a flood status
request drawing a PATH return whose interior is the request's path byte,
`PT_RESPONSE` and the stats; a direct request's replay refused; the neighbours
reply listing the injected peer by its key prefix; a stranger's request drawing
silence; and `[mc_relay] enabled = false` silencing the responder along with
the forwarder. What no test here can prove is the app's acceptance: the on-air
witness needs the operator's phone to originate a request, because a node never
repeats its own frames and we cannot originate one ourselves (AGENTS facts 21,
29).

### Gap 24 — the ACK half, for completeness

Listed in the P2 table above and priced at ~1 d: a unicast DM with `want_ack`
addressed to us gets no `Routing{error_reason: NONE}` back, so the sender burns
`NUM_RELIABLE_UNICAST_ATTEMPTS` and reports `MAX_RETRANSMIT`. It needs the
same bitfield decode and the same `Data`/`Routing` encoder work as gap 26,
which is why they are priced together. If `[nodeinfo]` is meant to be *identity
we advertise* rather than *an address we answer*, the honest cheaper move is to
say so in the `[nodeinfo]` docs and not build the module — but then gaps 26
and 26 stay unbuilt too, because they are the same "we are addressable" fact.
27 and 28 needed no responder — each is a rewrite of a copy already queued for
relay — which is why they closed ahead of them.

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
  `rmesh/src/args.rs:67-69`, `rustmesh-sx1262/src/radio.rs:80-84,370-377`.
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

Three statements in the tree were wrong about upstream. None changed behaviour;
all three would have misled the next session. **All three are now applied**
(verified 2026-12-07 by grepping for the old wording, not by trusting this
list), and are kept here because the firmware citations are the reason.

1. **AGENTS.md, *Code map*** — *applied*: "`viewer.rs` … Meshtastic as header + **PKCS7
   strip**". There is no PKCS#7 anywhere in firmware's CTR path
   ([confirmed](#detail--meshtastic): `grep -i pkcs references/firmware/src` is
   empty). The payload is a bare protobuf `Data`.
2. **`crates/rr-daemon/src/nodeinfo.rs:3-8`, `config.rs:1051-1053`,
   `rustmesh-meshtastic/src/identity.rs:5-16`** — *applied 2026-12-07* to the first two;
   the third named the policy correctly and was left alone: "the default STRICT
   policy … drops an unsigned nodeinfo". [confirmed] Firmware's default is
   `PACKET_SIGNATURE_POLICY_COMPATIBLE` = 0, whose own header comment reads
   *"This is the default: firmware before 2.8 strips signatures when relaying"*
   (`fw:src/mesh/generated/meshtastic/config.pb.h:414-420`), and unsigned
   packets are dropped **only under STRICT** (`fw:src/mesh/Router.cpp:724-727,
   778-790`). Signing is still the right call — it is what makes a first-contact
   nodeinfo verifiable at all (`fw:src/mesh/Router.cpp:684-700`) — but the
   reason is that, not a default that would otherwise drop us.
3. **`crates/rustmesh-meshcore/src/lib.rs:153-155`** — *applied*: calls the missing `path_len` in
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
  [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29-32).
- MeshCore: BLE/USB/serial `Dispatcher` client API, the `CMD_*` companion
  protocol, pairing/login/`ClientACL`, contacts sync, room server, RS232/ESPNow
  bridges, and unicast decryption — that needs the peer's public key plus
  Ed25519→X25519 ECDH (`Identity::calcSharedSecret`, `Mesh.cpp:150-176`), a
  client capability. Only the two plaintext hash bytes are monitor-visible
  (gap 12).
- **Gap 24** (never ACKing a unicast addressed to us) was once listed here as
  out of scope; it is now priced as a gap (~1 d) in
  [Responding to requests](#responding-to-requests-gaps-24-26-27-28-29-32), because
  `[nodeinfo]` makes us addressable and the reply features (26/27) share its
  prerequisite. The decision it forces — *identity we advertise* vs *an address
  we answer* — is recorded there.
