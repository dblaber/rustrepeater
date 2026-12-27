# TODO — operator-requested work, 2026-11-29

Requested by the operator after the MQTT/auth round. Numbering is the
operator's (note the two 3s). Each item says what was asked, what the design
has to respect, and where it landed when it landed.

## Status

| # | Ask | Status |
|---|---|---|
| — | Move the spectrum analyzer into Live; explain the experimental patched scan and make the graphs update during a sweep (2026-12-26) | **implemented** — `/scan/spectrum` is the Spectrum view under Scan beside Survey; Live retains Packets and Raw log, and Metrics no longer owns an analyzer socket. RSSI/CAD publish marked partial snapshots after each frequency, with `expected_bins` and no completed cursor, so the trace updates bin-by-bin and the waterfall keeps one row per sweep: partial snapshots update that row in place, while completed sweeps append and scroll older history upward; partial snapshots never enter completed history or advance cursors; zero-valued experimental bins have visible baseline ticks and labelled axes, and experimental scans have a selected-center time waterfall, an MHz center-frequency activity map (click or arrow keys to select; center-level only), plus a bounded center-activity table with **Use** actions, with center-aware row identity and a 4096-row experimental history so one cycle's centers cannot collapse or flap. Each tab has its own one-run start action — **Start RSSI sweep**, **Start CAD sweep**, and **Start power histogram (experimental)** — with no confirmation step or config write; the 33 power-bin counts are not calibrated frequency/dBm data and remain unvalidated on real RF. Browser-graded at 1440/390/320 px, including partial progress, mode switches, upward scrolling, and tab-scoped controls. |
| -1 | Role should default to `client`, not `router` | done (`client` is the default; the shipped combined template was the thing saying `router`) |
| 0 | MeshCore relaying appears stopped — no "relayed by" when sending | **not a code regression**: the daemon had been restarted as `monitor` (RX-only) at 11:47, which is exactly when the operator stopped seeing repeats. Relaying is proven working earlier the same day (07:04) from the mirrored witness log — see below |
| 1 | Neighbours: keep state, show collected nodeinfo names, direct-only view, relay path-byte table + metrics, candidate names from other nodeinfos | done — `neighbours.rs` holds the store (names, hardware, role, the relay bytes each node was heard through, per-node hear counters), the engine feeds it from both RX paths and persists it in `[state]`, and `GET /api/nodes` answers it; `/nodes` renders it |
| 2 | TX page: choose which channel to send on | done — `POST /api/send` takes a channel **name**, validated against the rows the engine pushed; `/tx` has the picker and the send receipt |
| — | "Couldn't transmit meshcore default — it says channel not defined" (2026-12-08) | **fixed** — MeshCore's published `Public` group key was armed for RX and never for TX, and a MeshCore send resolved its key solely from `[[mc_channels]]`, which the bench file has never had. MeshCore's hash is `sha256(secret)[0]`, so that key *is* one addressable channel (`0x11`) with a name, unlike Meshtastic's unnamed default, and it is now a built-in row: `POST /api/send {"protocol":"meshcore"}` answers `channel:"Public", channel_hash:"11"` on a file with no MeshCore rows, `/tx` offers it, and `remove` of the last row warns that the egress moved there. `[relay] default_channel = false` is still the off switch. See *A MeshCore send no longer needs a `[[mc_channels]]` row* in AGENTS.md |
| — | "Traceroutes are still not working — I could see the tr message go out and come back, but rustrepeater can't handle it" (2026-12-09) | **fixed 2026-12-09 and witnessed on air 2026-12-21** — two defects. (1) **`rebroadcast_verdict` required `is_broadcast()`, so no unicast was ever relayed.** Firmware's rule is `!isToUs(p) && !isFromUs(p)` (`fw:src/mesh/NextHopRouter.cpp:266`) with no broadcast test, and a traceroute is unicast on **both** legs (`TraceRouteModule.cpp:735`, `MeshModule.cpp:268`) — so every trace and every private message between two other nodes was counted `skip`ped here in both directions, while gap 27's correct rewrite stayed unreachable. `to == 1` (`BROADCAST_NO_LORA`) moved into the early `Skip` as the one destination the broadcast test had been protecting. (2) **Our trace answer carried the request's `Data` envelope** — `want_response` set, the request's `dest`, `bitfield: 3`, no `request_id` — which firmware reads as a *new request* (`Router.cpp:1088` re-derives `want_response` from the bitfield), so the node we answered was obliged to answer our answer; `crypto::data_reply` now builds the fresh `Data` that `allocDataProtobuf` + `setReplyTo` build. Graded by `a_unicast_trace_for_another_node_is_relayed_not_skipped` (verified to fail `rx=1, aired=0` with the old clause restored) plus envelope assertions on the reply test; reasoning in rows 30/31 of [`protocol-adherence.md`](protocol-adherence.md) and AGENTS.md fact 49. Cross-radio is unchanged deliberately — `engine::ingress_frame` still offers only broadcast/flood frames to the bridge, so a unicast is repeated on the radio that heard it and no further. **Graded on air 2026-12-21**, by the operator's own traceroute rather than a capture: `rx from=A20A12D0 to=F67F8F28 id=DFBB80D2 hop=4/7` — unicast, carrying a trace — was queued with `hop=4->3 … trace route=3->4` on fadeface and `hop=3->2 … route=4->5` on pi-directional, which is the frame the old clause skipped; and a trace addressed to fadeface was answered in the fresh `Data` (`trace reply -> 05EF4E9D request_id=09EB77A1`) with an ACK beside it. The capture sent with the report (`meshmonitor` 4472551–4472553) stays what it was: a working trace between two *other* nodes, sent by **a deployment, not this checkout's bench** |
| 3 | Noise floor, packet cadence and channel usage: show and graph them | done — `GetRssiInst` sampled in RX, gaps and busy fraction derived per slot; `/api/noise` plus the `condition` block on `/api/metrics`, the overview's air-activity row and the `/metrics` panels. **The opcode is now proven on this clone**: `rspike --noise 30` on the bench read −86…−88 dBm across 30 in-RX reads (all plausible) and −127 dBm / raw `0xff` on the three reads taken outside RX, which its plausibility gate rejects — see §1.3-43 |
| 3b | Snoop: packet viewer dialog for decrypted packets — the decoded content, not just the protobuf dump | done — `viewer.rs` builds the `view`, `GET /api/snoop/packet/<seq>` serves it, `PacketViewerDialog.tsx` opens it from a `/snoop` row, a neighbour row and a map marker |
| 4 | Neighbours page: click a row for details/metrics, with a link into the packet viewer for the packet the name came from and the last packet heard | done — the row opens a detail dialog; its two links are resolved against the ring at read time, so an aged-out frame says so instead of pointing at nothing |
| — | Neighbours on a map: a new webserver tab plotting the positions neighbours report | **done** — `/map` is Leaflet over OpenStreetMap raster tiles with pan/zoom and click-through to the node panel and the packet viewer. It is the dashboard's only third-party asset, so the CSP names `https://tile.openstreetmap.org` in `img-src` and `docs/osm-tile-usage.md` records the attribution. **The tiles were blocked until 2026-12-03: the daemon's `Referrer-Policy: no-referrer` made OSM's CDN answer every tile with a 200-status "Access blocked" placeholder, so nothing reported an error. Fixed to `origin-when-cross-origin` and browser-verified — 12/12 tiles, no `x-blocked`, referer = the daemon's origin** |
| — | MQTT broker credentials that work | **blocked on the operator** — and the symptom is not a rejected login: `<broker-host>` is `<broker-ip>` on this LAN, and every CONNECT we send gets the socket **closed with no CONNACK at all**, on plain `:1883` and on a TLS `:8883` whose certificate chain (`a private CA`) handshake succeeds first. Details and what would fix it are in *Also open*. The publisher itself is graded against a local mosquitto; nothing is pointed at that broker |
| — | Build/run the container image | **blocked** — `/var/run/docker.sock` is root/`docker`-only for this session, so `docs/containerization.md` still says unverified |
| — | Verify the dashboard in a real browser | **done** — this round was graded in Chrome for Testing 150 driven over CDP (`Page.captureScreenshot` only, after mount): desktop 1440×900 and phone 390×844 with mobile/touch emulation, signed in with the admin password, on `/` `/events` `/snoop` `/nodes` `/metrics` `/scan` `/slots` `/channels` `/config` `/tx` `/map`, plus scripted flows (tab routing, sheet open/close/Escape/backdrop, focus return, back button, sticky Apply bar geometry, offline navigation from the worker cache) |
| — | Mobile experience: the crowded top nav, "more like a phone app" | **done** — under 760 px the wrapped rail of eleven pills is gone; the shell is one 54 px sticky header row, a painted bottom tab bar (Overview / Events / Snoop / Nodes / More) and a `More` bottom sheet holding the other seven sections, the run card, install and the credential line. See *The phone shell and the PWA* in AGENTS.md |
| — | PWA for desktop and mobile | **done, with one honest boundary** — manifest + worker + install state landed (`ui/public/manifest.webmanifest`, `ui/public/sw.js`, `ui/src/pwa.ts`), served by the daemon itself (``application/manifest+json`, `no-cache`, pinned by `web/assets.rs` tests). Chrome/Edge offer install on `https`/`localhost`; a plain-`http` LAN address is not a secure context, so the sheet says that instead of showing a dead button. Safari installs through Share ▸ Add to Home Screen / File ▸ Add to Dock. **Mobile install prompt fixed 2026-12-24:** the listener was wired on the first subscriber, and on the phone the only subscriber (the More sheet's `InstallApp`) mounts only when the sheet opens — so `beforeinstallprompt` fired while the sheet was closed and was missed. `wireOnce()` now runs at module load; the sheet shows the Install button the moment the event fires, and the fallback names the browser menu route instead of "No install prompt yet" |
| — | Audit Meshtastic + MeshCore protocol adherence against the official projects, with effort per gap | **audit done 2026-12-06; 28 of the 31 gaps landed (statuses 2026-12-09)** — [`protocol-adherence.md`](protocol-adherence.md), cited line-by-line to `references/firmware@f5842917a` and `references/meshcore@75b04ef06`. Both wire formats were already correct. Implemented since: the P0 size ceilings (gap 1, the one on-air correctness bug), the whole P1 relay-policy block (3, 6, 7, 8 — advert signature, forward gate, TRACE hash, RX validation) and the P2 small items (12, 14–20, 22, 25). Answered: gaps 29 and 26 (a MeshCore `DISCOVER_REQ` now draws a zero-hop reply; a `want_response` nodeinfo addressed to us draws a unicast signed `User`), both graded on a simulated board (`2cda9b9`, `55138c2`). Just before those, gap 13: the five MeshCore payload types that carried only a name now show their cleartext header on the snoop row (`mc_framing`) and in the viewer, framed rather than decoded (`7825a4d`, `3dc4d25`). Just before it, the two fidelity bugs, 27 and 28: a relayed Meshtastic trace leaves with our node id and measured SNR appended (`573c688`), and a MeshCore TRACE whose path names us is reforwarded with our level on it (`2d3ce7a`) instead of dying at the flood-only gate — 27 also fixed the `snr_towards`/`snr_back` decode, which read packed `int32` as `fixed32` and so dropped every SNR a real trace carried. Before them, gap 12: a MeshCore unicast names its destination and sender hash bytes in the snoop row, the log line and the viewer. **Where it landed, with the estimates the operator asked for:** **the list is down to two.** AEAD/CCM channels (10, the one adding a *new decode capability*) and MeshCore transport scoping (11) followed 26 and 29. Still open, and honestly not built: the ACK half (24) — a unicast DM to us draws no `Routing{error_reason: NONE}` back — and 23, the multipart-ACK dedup key (trivial, no operational effect). The request-reply family the operator asked about is **answered end to end** on both airframes: a MeshCore `DISCOVER_REQ` draws a zero-hop reply (29), a `want_response` nodeinfo addressed to us draws a unicast signed `User` (26), and a Meshtastic traceroute addressed to us is answered with the request walked backwards (26's trace half).  **GUI coverage of the new settings (2026-12-08):** `use_aead` is a checkbox in `/channels` `Set key…` (Meshtastic only, rides `set`; an absent flag leaves the file’s line alone rather than writing `false` over it), and `transport_codes` is shown read-only on the config page with an empty array rendered `[]`, never absent. Nothing else from the audit needs config: gaps 24/26/29 are responder behaviour with no table to fill. **(2026-12-21: gap 24 landed behind `[relay] unicast_ack`, so the list is down to 23 — the row below this one.)** |
| — | "Pings are only supposed to be 0 hops; tracepaths can be multiple" — make it behave like stock firmware for a ping and a tracepath, and give the UI a button for a 0-hop broadcast (2026-12-21) | **done offline, on-air witness owed the same way as 26 and 32** — four things. (1) **`Send 0-Hop Advert`** on `/identities` (`POST /api/advert {"protocol":"meshcore","local":true}`): the `ROUTE_DIRECT` advert with `path_len = 0` that makes a nearby app store a `Direct` contact and so a path it can trace. **On demand only, and that is a firmware fact, not a shortcut** — the 2-minute default exists only on a factory-fresh node (`CommonCLI.cpp:160-164` disables the timer whenever `interval * 2 < 60`), so a scheduled version would be airtime stock firmware does not spend. It draws from the same monotonic `last_ts` and never moves the flood schedule. (2) **Meshtastic ACK/NAK (gap 24) behind `[relay] unicast_ack`, default off** — firmware's three `ReliableRouter::sniffReceived` arms; the answer is `crypto::data_reply`, and only `Suppressed`/`NotArmed` claim a request (firmware's `ignoreRequest`). (3) **A MeshCore trace that ends here is recorded, not answered**: a repeater's `onTraceRecv` is an empty virtual and the originator expects nothing back, so no reply frame was invented; `mc trace ends here (slot …)` plus the snoop `preview` are what a headless repeater owes. (4) **Two more places that read a TRACE's header path as relay stamps** — `McFraming::Trace` and the packet viewer (which named nodes that were never on the path) — corrected to one shared predicate, `Frame::trace_hops()`. Also answered from firmware why every app ping timed out: **a flooded ANON_REQ is ignored by every node**, stock included (`isRouteDirect`), and a contact's path comes from our **advert** — which is what (1) delivers. Graded: `tools/ci.sh` green, 1021 workspace tests, five new tests, each behaviour **verified to fail with the feature disabled**. |
ap, not three (26, ~4 h), MeshCore `PATH`/`REQ` (29). Nothing started there; the operator has the table and has not picked a slice |
| — | "Are we calculating chutil the same way Meshtastic does? … Chutil should show on overview page as well" (2026-12-23) | **answered and done** — **not the same arithmetic**, and now a comparable one: firmware sums the last 6×10 s of TX + parsed-RX + failed-RX **airtime** (when the failed frame's length is known) and divides by a fixed 60 s (`airtime.cpp:185-197`), while this daemon divided occupied airtime by the time it **watched**. `GET /api/noise`'s `usage` now also answers `tx_ms`, `channel_util_pct`, `tx_util_pct` and `lower_bound` (and `/api/metrics` per minute), one sum under **both** scan bases so a CAD run and a dwell run agree, with a **floor** flag only when the daemon can support it and `null` when it cannot. The Overview prints the busiest air's figure as its own card. `busy_pct` stays the separate question (watched fraction / CAD probe rate), `airUtilTX` is Meshtastic's TX-only metric over our window rather than its hour, and MeshCore has no firmware equivalent at all — all three are said where they are printed |
| — | "The left is quite crowded, can we move some things elsewhere? … theme switcher … install button and logout button … make this still work ok on standard resolutions less than my own" (2026-12-23) | done — see *The shell gives its foot back* below |
| — | "Add a way to configure advert thresholds … defaults 1 every twelve hours. Position … one every 12 hours" (2026-12-09) | **done and verified on air 2026-12-09** — three things. (1) `BROADCAST_DEFAULT_INTERVAL_S` = **43200 s (12 h)** is now the `interval_s` default for `[mc_advertise]`, `[nodeinfo]` **and** `[position]`, replacing three numbers no operator chose (advert 7200, nodeinfo 14 400, position 3600); a file's own value still outranks it, so the bench's explicit `interval_s = 7200` is untouched. The floors are unchanged and per table (advert 60 s, nodeinfo 3600 s, and firmware's 21 960 s stationary-position **raise** for `[position]`, which lifts rather than refuses), ceiling `MAX_INTERVAL_S` 30 d. (2) The range is **served**, not copied: `GET /api/config/effective` answers `interval_min_s` / `interval_max_s` / `interval_default_s` per table from the same constants the routes validate against, and `[position]` adds `interval_floor_s` (21 960) beside `effective_interval_s` — its `interval_min_s` is **1** on purpose, because the write is legal and the air raises it. (3) `effective` grew `mc_advertise_file` / `nodeinfo_file` / `position_file` — the file's half, which is the editor's subject, because every identity write is a file write and an editor that re-read the armed table shows the operator no change at all (`channels_file`/`mqtt_file` already worked this way; the identity tables had not). Measured on air: `[mc_advertise] interval_s = 60` put adverts at `t=0.000 s` and `t=60.002 s` with `ts` 60 apart and `mode=0x20 irq=0x0001` on both; `[nodeinfo] interval_s = 3600` sent at t=28 s; `[position] interval_s = 60` armed and announced as `every 21960 s` and still transmitted at t=0.106 s. Plus **`POST /api/config/password`** — the dashboard can now set its own credential (see the auth round in AGENTS.md and *Changing the admin password* in `docs/web-api.md`) |

| — | "This whole asking user to restart thing is awkward … make the apply button just change it to begin with" (2026-12-13) | **done, graded live 2026-12-13** — a config write now **applies itself**: every config route writes the file *and* parks the run's own cooperative reload (the same request `POST /api/restart` parks), so the loop flushes `[state]`, publishes the MQTT good-bye, and `exec`s its own argv in the same PID armed from the new file. `"restart": false` stages a write for a script doing several at once; `restarting` says whether *this* write parked one; `GET /api/status` grew `config: {path, pending}` so the pending state is visible from any page (`RunControls` shows **Restart to apply**). A `[[radios]]` fabric stages rather than reloading — one process owns every board. No-op wording is one pair everywhere: **`Config updated` / `No changes`**. Graded: 667 `rr-daemon` tests, a live sim run whose armed plan moved `sf 11 → 10` with the PID unchanged, and a new `tools/mqtt-smoke/run.sh` phase. See *Write, and it applies itself* below |
| — | "i tried adding an identity and its buggy … error when adding and removing identities" (2026-12-13) | **fixed 2026-12-13, graded live on a sim run in the deployed file's shape** — the refusal was `[mc_relay] path_hash = "auto" … but [mc_advertise] is disabled`, and it answered *every* add and remove because two halves of the new entity model disagreed about a legacy file. A declared `[[identities]]` row **covered its kind**, so the one the dashboard creates (switched off, because a MeshCore advert with no name is refused by every peer) silently silenced the identity the run broadcasts with, moved `run.my_id` and the node id, and took the relay's stamp away — while `Config::validate` still asked `mc_advertise.enabled` about that stamp and about `[retry]` overhear, so a file whose MeshCore identity was a row refused to load and every identity write (which revalidates the whole file) answered it. A declared row is now just **added**: `identity_entities()` is every enabled table plus every enabled row, built-in first, so the first entity of a kind — what this radio originates as and what the relay stamps with — is exactly what it was before the click; handing a row the run's identity means turning the table off. `Config::mc_advert_armed()` is the one question for "does anything stamp us", so disabling one of two armed adverts is allowed and only the write leaving none is refused. Four more things the flow (not the reading) found: `add` honours `enabled` and answers the row it generated (`mc_advertise-1`, not `entity: null`); `kind: "position"` is accepted and **once** (`[position] enabled` counts; a second is 409, `validate` holds the same rule); an id that names a built-in identity is refused; and MeshCore's `isValidName` rule moved to `rustmesh_meshcore::identity::name_problem` and now runs in `Config::validate` over **both** identity halves — `advert_data` *strips* `[ ] \ : , ? *` and truncates a long one, so the file and the peer's display would disagree about who we are. 906 workspace tests green; the operator's own click sequence on a sim run started from the deployed file's shape. See *Identities are named rows and slots select them* in AGENTS.md |
| — | "Fix the UI feedback when changes are applied/restarted — quick and simple, not wordy" (2026-12-11, with a screenshot of the MQTT card) | **done, browser-graded 2026-12-11** — the notice the operator photographed was three sentences saying one thing, and it was drawn as three narrow columns because `.notice` is `display: flex`. One box now (`ui/src/components/WriteOutcome.tsx`): a two-word past-tense title, one clause, at most two short details, the daemon's `warnings` verbatim, the paths as chips, and the Restart button as the box's own child. Every server `note` was cut to one short clause (`restart to start the schedule`, `restart to apply`, `the file already said this`), because `restart_required` / `changed` / `matches_running` are the fields that carry those facts. See *Write confirmations* below |
| — | "This is confusing and not clear … simplify this and make it easier to understand what this even means" — the identity card's `[nodeinfo]` box (2026-12-11, pasted in full) | **done** — the box said `Written [nodeinfo]` / `restart to stop the schedule — next frame due in 641 s` / `broadcasts no nodeinfo`: a TOML key as the title, a countdown that read as a contradiction of the clause beside it, and a fragment restating the title. The title now names what the operator touched and the state it is in (`Meshtastic nodeinfo off`, `MeshCore adverts on`, `Position updated`), the note's vocabulary is the card's own (`restart to stop broadcasting`), a disable's countdown is phrased as a consequence of not restarting yet (`until then, the next frame goes out in 641 s`), and the planned bullet only appears on a write that arms something (`after restart: nodeinfo every 12 h as "…"`). See *Write confirmations, round two* below |
| — | "Separate MQTT broker for meshtastic vs meshcore" (2026-12-11) | **done 2026-12-11, browser-verified** — `[mqtt.meshtastic] url` / `[mqtt.meshcore] url` (with their own `username`/`password`/`password_env`) override `[mqtt]`'s for that protocol's session alone. Shadowing per chain: a slice holding a `password`/`password_env` resolves its own chain alone, `url`/`username` fall back field by field; `enabled = true` needs a broker *somewhere*, not everywhere. `mqtt::start` resolves broker and password per airframe, so one protocol's dead broker is that protocol's row while the other keeps publishing; each session dials its own username. The route takes the slice keys, gates a slice `password` by `key_edits`, removes a dead slice `password_env` silently in the same write, refuses an unset slice env with no slice password; `mqtt_file.<air>.url` is served parsed and a slice `password` as `{set, len}` (a hand-written one was the place the old slice loop served raw). Dashboard: a Broker URL field per airframe (blank = the shared broker; clearing one is a real edit) and a Default/Meshtastic/MeshCore picker on the broker-password card. Graded: two mosquitto instances (18841/18842), both sessions connected to their own broker with a retained status on each, and 27/27 CDP checks on `/config` — seeds, the two live rows, the picker's per-target write, the slice-url write and clear, no overflow at 360 px. See the 2026-12-11 paragraph in AGENTS.md |
| — | "The packets that meshmonitor is seeing is different … rustrepeater seems to be repeating things differently" (2026-12-11) | **fixed 2026-12-11, offline-graded** — the relay itself was conformant (same `to`/`from`/`id`, `hop_limit − 1` on the TX copy only, `hop_start` untouched, `relay_node` = our low byte, `next_hop` 0, ciphertext verbatim, firmware's eligibility set), so no malformed frame was going on air. The meshmonitor split was the MQTT uplink's channel identity: a published-default hearing was named by the key row's `default #1` label, so it published as `0x08` while every stock gateway published the same hearing as `LongFast`, and meshmonitor held one `mesh_packet_id` under two channel ids. `presets::channel_name_for_hash` now recovers `0x08 → LongFast`, and a relayed broadcast drops `want_ack` (`Router.cpp:528-531`). Four tests grade it; `cargo test --workspace` 895 green, clippy `-D warnings` clean |
| — | Relay-policy gaps accepted as **deferred future work** after the meshmonitor audit | **tracked, not scheduled** — favourite-router hop preservation (G1), directed-unicast next-hop re-resolution/retransmission (G2), `rebroadcast_mode = NONE` (G3), `CLIENT_BASE` favourites (G4), relay-byte `0x00 → 0xFF` (G5), routing-auth gate (G6), transport-mechanism dupe gate (G7), traffic-management/event-mode hop caps (G8), opaque LOCAL_ONLY/KNOWN_ONLY gating (G9). Each is a **feature gap, not a malformed frame**. See *Relay-policy gaps accepted at the 2026-12-11 meshmonitor audit* below |
| — | "Revamp the identity section … easy to generate an identity from the UI … airframes should be renamed to Mesh Protocol … merge snoop and events, one consolidated screen" (2026-12-13) | **done, browser-graded 2026-12-13** — `/identities` gained a one-card **Generate identity** flow: `POST /api/config/identities` with `"action":"generate"` creates or adopts the key through the schedulers' own loaders, writes the row enabled, and answers `identity {node_id, public_key, path_hash, key_path, created}`; entity views also serve `node_id`/`public_key` read-only when the key file exists, never a seed, and a GET never creates a key. MeshCore nameless-advert and position cases are refused before a key exists. Visible **Airframe** wording became **Mesh protocol**. `Events` and `Snoop` are one **Live** screen: one page head, **Packets** / **Raw log** switch (`/events` = Packets default, `/snoop` = Packets alias, `/log` = Raw log), one Live nav/tab item via `tabOf()`, every old control preserved. Notifications were left as the shared `Config updated` / `No changes` box (the operator corrected that ask). Verified: 942 workspace tests, clippy `-D warnings`, `npm run check:tokens`/build, and CDP at 1440×900 and 390×844. See *Identity generation and one Live screen* below |
| — | Same round, follow-up: "merge slots and configured entity on the overview … a slot has an identity, show it in slot info"; "call it packets not frames under new Live tab, default Packets, call log raw"; "remove is not working under new identities UI"; "slot identity selection should be a dropdown, there can be many identities" (2026-12-13) | **done, browser-graded 2026-12-13** — `/` now has one **Slots & identities** section: each slot card shows its assigned identity (`off` / `not armed` / `on`, label, name, node id) and any unassigned identity appears in a **Not on a slot** card; the old Configured-identity card was removed. Live's tabs are **Packets** (default for `/events` and `/snoop`) and **Raw log** (`/log`). Identity **Remove** was failing whenever a slot still named the entity: the route now detaches the id from `[slot]`/`[[slots]]` before validating, and the page no longer falls back to legacy cards when `/api/config/effective` answers an empty `identities` array. `/slots` now keeps carried identities as removable chips and adds another through a **select** ("Add identity…"), rather than a wrapped rail of one toggle per entity. Verified `cargo test --workspace` 943 passed, clippy `-D warnings`, UI build/tokens, and CDP: generate → remove round-trip, slot identity assigned through the select, overview slot card reading `Meshtastic nodeinfo · … · !…`, `/events` Packets, `/log` Raw log, `/snoop` Packets. See *Identity generation and one Live screen* below |

| — | "I generated an identity, then Preview on Slots said `identity \"nodeinfo-1\" is not a known identity entity`" + "slot identity should be ONE at a time" (2026-12-14) | **done, browser-graded 2026-12-14** — a slot carries **one** identity entity now: `Config::validate` and the draft check refuse a second by name, the `/slots` picker is a single select (pick replaces the assignment; a legacy >1 draft shows an amber `carries 2: …` badge and collapses on the next pick). The unknown-entity refusal names the fix (`… removed or renamed; pick another for this slot, or add it again on /identities`), and a carried value the daemon no longer offers stays a **select option** (`<id> — no longer offered` / `rides another airframe`) instead of an unremovable chip — the operator's trap was a draft in `localStorage` naming a row an identities `remove` had deleted. **Preview no longer writes**: `POST /api/config/slots {"dry_run":true}` validates and answers the same document with no file, no `.bak`, no parked reload — before it, Preview POSTed the write route and moved the file, which made the sticky bar's promise false. 947 workspace tests green; CDP-graded on a sim run (pick → Preview left the file's sha256 untouched, Apply wrote and answered `Restarted Live`, stale draft recovered in one pick). See *A slot carries one identity* below |
| — | "Publish this as two repositories, with nothing about this machine or this operator in either" (2026-12-14) | **published 2026-12-14** — `gitlab.com/corruptedstack/rustmesh` (MIT OR Apache-2.0, eight libraries + `rmesh`/`rspike`) and `gitlab.com/corruptedstack/rustrepeater` (GPL-3.0-or-later, the daemon + dashboard), both Public, both CI-green on `main`, the second one resolving the first as a git dependency pinned to tag `v0.1.0` and proven to do it **anonymously**. The first published pair was red in its own CI and that took a runner to find; the corrections are a **second commit**, because `main` on gitlab.com cannot be force-pushed by its own maintainer over SSH. Two further rounds have landed the same way since: the legal/responsibility section, and the corrected `RR_ADMIN_PASSWORD` behaviour (running the published image showed a missing credential switches the web API off rather than stopping the run). **The GitHub mirrors are green too** (2026-12-14): both repositories carry `main` on the
mirror, `rustmesh`'s `v0.1.0` came across with it, and `.github/workflows/ci.yml` has now run and passed there on the mirrored push — the container-build job included. It took two findings to get there (host keys are a create-time field; a mirror's SSH key belongs to its row, so a re-created row needs its key re-registered on GitHub), and both are written up in `docs/publishing.md` |
| — | "Update the CI/CD so the container image is built for arm64 and riscv64 in addition to amd64, published as a multi-arch image" (2026-12-18) | **built; first publish run hit a platform-attribution bug, fixed** — the GitHub workflow now builds three architectures and merges them into one manifest list. amd64 and arm64 build natively (arm64 on the free `ubuntu-24.04-arm` runner, no emulation); riscv64 is cross-compiled through a new `Dockerfile.riscv64` whose builder stages run natively and whose COPY-only runtime stage needs no qemu to *build* — qemu is registered only for its smoke run. The riscv64 build is **verified on the dev host** (`arch=riscv64`, both binaries `UCB RISC-V … static-pie linked, stripped`, no binfmt registered). The **first publish run has since run** (2026-12-18): all three architectures built and pushed, but the merged `latest` failed its own verify — the docker driver's attestation index attributed the cross-built riscv64 image to the *host's* platform, so it held two amd64 entries and no riscv64. Fixed with `--provenance=false` on the build step; the next run's verify step is the re-check. See *Multi-arch container image* below |
| — | "When I DO TRANSMIT, it is showing on a FRESH DEVICE as rustrepeater … NOT ONLY MESHMONITOR. official MESHCORE APP ITSELF!!!" (2026-12-20) | **fixed 2026-12-20** — the sender name was **hardcoded**: `tx_from_socket` built every MeshCore group text with `build_group_txt(&secret, "rustrepeater", …)`, and a group text's plaintext is `"<sender>: <text>"` (firmware's `sendGroupMessage`, `BaseChatMesh.cpp:523`), so **every** text the daemon sent carried the literal string `rustrepeater: <text>` inside the ciphertext — which the official app, meshmonitor and every repeater decrypt and display as the sender, because the frame itself carries no sender address. The old comment in the loop said "a MeshCore send is unaffected: a group text carries no sender identity at all (fact 23)" — true of the frame, false of the message. The embedded name is now the run's **MeshCore identity name** (the primary `[mc_advertise]`/`[[identities]]` entity, captured into `Run.mc_name` at startup beside `adv_pubkey`), the TX receipt carries it (`tx mc GRP_TXT [Public] hash=11 as "<name>" …`), and a run with no armed MeshCore identity is **refused** on `tx-refused` naming `[mc_advertise]` — gap 20's rule ("no identity, no transmit") applied to the one frame that carries a name. The loop's early refusal and `mc_socket_frame` (the radio-free split, graded by `a_group_text_embeds_the_identity_name_and_refuses_without_one`, which decrypts the frame with the published key) both enforce it. `rmesh mc-send`'s `--mc-name` default is unchanged but its help now says the default is the software's own name and peers see it. The fadeface container's legacy `[mc_advertise] name = "rustrepeater"` (enabled, 92 adverts, relay stamp `02`) was taken off the production airs the same day — that ghost is a config, this one is code; both were real |
| — | "sendbroadcast now is not working anymore — 'No MeshCore advert broadcast is active in this run. Enable [mc_advertise] and restart, or choose Meshtastic.'" (2026-12-20) | **fixed 2026-12-20** — not a TX bug: the bench file had `[mc_advertise]` off (taken off the same day, above) and the new `[[identities]]` row (`corruptedstack rr fadeface`) **carried by no slot** — dormant, so the run armed no advertiser and `POST /api/advert` refused with "enable [mc_advertise] and restart": advice to do the one thing the file already did, over a restart that would change nothing. The refusal now states the run's actual state — the scan loop pushes a dormant fact at startup (`Config::dormant_identity` names the first enabled row no slot carries): enabled-but-dormant → *assign it on /slots*; nothing enabled → the old advice, and the "or choose X" hint only when the other airframe is armed. The dashboard's **Send Broadcast Now** is disabled with that reason for an identity no slot carries (a dormant identity has no scheduler; offering the click and then a refusal was the dead-button failure). The bench itself was unblocked by assigning `mc_advertise-2` to its MeshCore slot. See below |
| — | "relaying is no longer working … only meshcore relaying … I don't see a way to toggle relaying on/off for meshcore, is this missing? … add a config dump, or a troubleshooting piece somewhere" (2026-12-20) | **done, browser-graded 2026-12-20** — the diagnosis was configuration, not code: the deployed file carried `[mc_relay] enabled = false` from the same day's reconfiguration, so MeshCore frames were heard and counted and never forwarded while Meshtastic kept relaying, and the toggle the operator could not find was already on **/config → Running plan → MeshCore relay** (the Overview card they were reading is status-only). Two stale reads and one new surface came out of the same confusion. (1) The Overview's Runtime-info **MeshCore adverts** fact and /config's **Broadcasts** row read the legacy `[mc_advertise]`/`[nodeinfo]`/`[position]` singletons, so a run whose identity is a `[[identities]]` row reported "off"/"disabled" over adverts it *was* broadcasting — both now read the run's armed identity view (`/api/status`'s `identity`) and `effective.identities`, and an enabled row no slot carries says **on · not assigned — assign it on Slots** instead of "off". (2) New **Troubleshooting** section on /config, open by default under Running plan: this run's problems, one line each, pointing at the page that fixes it — radio link lost (with the transport's own words), monitor/survey mode, MeshCore relay off or armed without a flood-path hash, dormant advert/nodeinfo, channel keys that do not decode, slots whose dwell holds no 128-byte frame, a CAD cycle that does not fit the shortest preamble, per-protocol MQTT errors, and a file that differs from the run — or **No problems found in this run.** Facts a daemon does not report are skipped, never guessed. (3) **Download dump** in that section: a JSON file with the redacted config, the redacted-key list, the run's version/commit/mode, radio link, both MQTT sessions, the armed identities and the effective plan — assembled client-side from the two polls the page already makes, no new endpoint, and no secret in it (the config half is the API's own redacted view). Graded over CDP on a `backend = "sim"` run in three states: a row-based advert armed (Overview reads *every 2 h as "ui-sim row" · from slot meshcore-us* where the old code said "off"), the same row dormant (Overview *on · not assigned*, Troubleshooting *assign it on Slots*), and /config in both (relay-off line, dormant-nodeinfo line, Broadcasts row naming the dormant row, dump button present) |
| — | "turning on meshcore relay should be at slot level, not config level" + "include the version/hash of the rustmesh crate next to the rustrepeater version/hash in the UI" + "layout of packetreader still has layout issues" + "get rid of this env requirement for mqtt password! It should come from defined config" (2026-12-20) | **done, 2026-12-20** — four changes. (1) **MeshCore relay is per-slot**: `Slot.relay` (`Option<bool>`; unset inherits `[mc_relay] enabled`), `Config::any_mc_slot_relaying()` the one resolver for the engine gate, the `path_hash` requirement and the banner; a `relay` on a Meshtastic slot stays in the file with a startup WARN (mirrors `role`). `/api/config/slots` drafts/writes the key (`None` omits it = inheritance) and views answer resolved `relay` + `relay_source` (`slot`/`mc_relay`); `POST /api/config/mc_relay` is kept for API compat; `McRelayToggle.tsx` is deleted and /config's relay row is a read-only resolved view pointing at /slots; `/slots` carries a per-MeshCore-slot select whose default names the table's value. (2) **The library identity rides the build line**: `build.rs` parses the workspace `Cargo.lock` git-source line (`?tag=…#sha`) of the first `rustmesh-*` package and stamps it; the dev workspace (path deps) stamps nothing and answers `libs: null`. Served on `/api/status`, the JSON index and both WS `hello` frames; `format.ts::buildLine` appends it and the overview prints it beside the daemon's commit. (3) **Packet viewer layout**: the Interpretation block's nested lists were squeezed into the two-column grid's 66% value column — a short key (`address`, `structure`) left a wide gap and double-indented the contents, reading as "pushed to the right"; block fields now stack full-width with a left rule keeping the hierarchy. The phone-width widening came from `.sfrom`'s `nowrap` (a 370 px origin string at a 390 px viewport widened the layout viewport so the fixed gate/tabbar grew to 420 px); both now wrap. Graded by CDP measurement at 320/390/1440 (`scrollW == vw`, no offenders). (4) **The MQTT credential chain never refuses** (operator instruction): env var wins when set and non-empty, else the stored `[mqtt] password`, else the session carries no password and connects anonymously — both startup bails and the write-path `400` are gone; `password_env` is an optional override. The seed's interlock line is commented out, and `tools/mqtt-smoke/run.sh`'s refused-start phase now grades the anonymous connect (its own subscriber, `stdbuf -oL`, and a bug found on the way: the main `$root/#` subscriber died before this phase ran, so the check needed one of its own). 998 workspace tests green, `tools/ci.sh` green, smoke 0 failed. **Same day, the operator's first per-slot relay click found two more gaps**: a slot opt-in on a file with no `path_hash` answered the validation wall with no UI way to act on it (the old toggle route auto-wrote `path_hash = "auto"`; the new write path did not, and the old repair's condition was stale — legacy `[mc_advertise]` only, blind to `[[identities]]` rows), and the startup stamp resolution was gated on the **table's** bit, so an opt-in with `auto` resolved nothing and forwarding stayed off silently. Both fixed: `slots_api` performs the same narrow repair (absent key only, armed identity required, Preview included), both repairs ask `mc_advert_armed`, the stamp gate is `any_mc_slot_relaying()` with a regression test verified to fail on the old gate, `replay`/presets follow the resolver, and the advertiser banner prints the entity's own key path and interval. Verified end to end on a sim run in the deployed file's shape: slot opt-in + table off + `auto` → `mc relay ENABLED (… path_hash=ea74e2 (our identity))` |
| — | "its still not turning on … no matter what i change in the ui" + "check the way the path is being stamped into meshcore messages, i do not seem to see the proper route display on other clients for things relayed by rust repeater. please compare. ping also didn't work" (2026-12-20 evening) | **max_hops fixed, deployed and proven on air; stamping proven faithful; route display and ping both resolved** — diagnosis on the deployed box (`ssh root@fadeface`, logs + live config): (1) the relay was armed and stamping (`path_hash=788344 (our identity)`) but the log showed `mc fwd skip: max_hops` on **every** deep flood — the deployed net's traffic arrives at 6–19 stamps and the `max_hops` default was 3. Firmware has **no** such threshold: `Mesh::routeRecvPacket` (`mc:src/Mesh.cpp:344-357`) relays any flood where `(n+1)*getPathHashSize() <= MAX_PATH_SIZE` (64 B), and `forward_for_relay`→`append_path` already enforces exactly that ("path full"). The default is now **64** — past the deepest `path_hops()` can hold (6-bit count ⇒ ≤63), so the invented gate provably never fires and stays as an opt-in tightening; `a_deep_path_flood_is_relayed_because_firmware_has_no_hop_threshold` injects a 16-stamp GRP_TXT and grades the copy byte-for-byte, verified to FAIL with the old default restored. **The deployed container needs the new image (or `max_hops = 64` in the file) for this to take effect.** (2) The stamping comparison the operator asked for: ours is byte-faithful — firmware appends `Identity::copyHashTo` = `pub_key[..frame's hash_size]` and bumps the count; `append_path` does the same and keeps the frame's size bits; proven three ways (the live b4/35 captured-copy test, code equivalence, and the three frames fadeface actually emitted that evening — `21 01 78`, `09 43 …78 83`, `15 81 78 83 44` — each decoding exactly as firmware would build it for its ingress). (3) Net observation: the net carries **2- and 3-byte path-hash frames**; shipped firmware never produces those (`PATH_HASH_SIZE 1`, every origination writes `path_len = 0`, relaying keeps the frame's size bits), so a non-firmware sender is on it — we relay them faithfully and a wide-hash frame displaying oddly is that sender's, not our stamp. (4) Route display: a 1-byte stamp resolves only on a client that holds our advert; the row identity's key was created 19:11Z, advert #2 went out 19:34:24Z with the current key, and the next is ~43 h out (the 47 h firmware default) — a client that missed that window cannot name our repeats until then; "Send Broadcast Now" forces one, or shorten the advert interval. (5) Ping: **resolved — protocol behaviour, not a bug.** The operator's two pings were in the old run's log (`mc ANON_REQ flood hops=11` at t=1170 and t=2655): the MeshCore app sends a ping **direct only when the contact has a stored path** (`BaseChatMesh::sendAnonReq`: `out_path_len == OUT_PATH_UNKNOWN` → `sendFloodScoped`), and firmware answers ANON sub-types **only when `isRouteDirect`** (`MyMesh.cpp:584-590` gates regions/owner/clock; `mc_requests.rs` mirrors that and skips with "ANON_REQ flood-routed (answered only direct)"). A flood-routed ping to a node the app has no path to is answered by nobody, stock repeater included. With the advert now out and witnessed, the app can learn fadeface and build a path; direct pings are then answered. **Deployment proof (same evening):** `max_hops = 64` written into fadeface's live `[mc_relay]` (backup `config.toml.bak-maxhops-*`), container restarted — the new run forwarded `hops=19`, `17` and `14` floods with `stamp=788344` and logged **zero** `max_hops` skips; a forced on-demand advert left with `irq=0x0001` and was **witnessed re-forwarded by neighbor `d7`** (`mc tx-witness ADVERT hops=1 path=d7`), the receipt items (4) and (5) needed. |
| — | "make relay default to on" + "still shows as it being off" with the pi-directional config dump (2026-12-20) | **done 2026-12-20** — MeshCore relaying is **on by default**: `[mc_relay] enabled` is three-state (`Option<bool>`), the key **absent** means on (`relay_enabled()`), and the two defaults that moved with it are `same_slot = true` (the single-radio shape both deployed boxes run) and an absent `path_hash` reading as `"auto"` while `enabled` is absent, so a fresh box's stamp resolves from the identity the /identities wizard creates. With no identity yet the run starts **dormant** — one banner line, the flood path silent at the no-stamp arm, never a refusal (that would be chicken-and-egg with the wizard) — and the identity write's own restart arms it. Explicit `true`/`false` keep their old semantics; the mc_relay route's "no table = already off" no-op is gone (an absent table is the on state, so toggling off writes the explicit `false`); the served view answers `enabled: null` and the three UI readers treat null as on (/slots inherited default, Overview Fact, /config Troubleshooting's dormant line). The seed ships `path_hash = "auto"` + `same_slot = true` with no `enabled` key. 762 rr-daemon tests green (three new, all verified to fail with the old resolver restored). **pi-directional needs the new image deployed** — its file (identity row, no `[mc_relay]` table) parses against both, and under the new one its armed `mc_advertise-2` row resolves the stamp at startup. See *MeshCore relaying is ON by default* in AGENTS.md |
| — | "still not working" + full pi-directional config paste + "the dropbox should only be off or on" (2026-12-20 night) | **done 2026-12-20** — root cause was **`same_slot = false`** over a plan with one MeshCore slot: `mc_egress_slots` answers `[]`, so a relayed frame is armed and stamped with nowhere to leave (the banner names it: `0 forward target(s)`). Config fix on the box: `same_slot = true` + pull the new `latest` image (the file sets no `max_hops`, and an older default of 3 skips this net's deep floods). Two UI asks landed with it: the `/slots` MeshCore relay menu is **on/off only** now — it shows the resolved state and picking writes the slot key explicitly, an unpicked draft stays keyless (inherits) — and `POST /api/config/slots` answers a **zero-egress warning** naming the slot and `same_slot` (the mc_relay route always stated this; the slot route, the one the operator used, stayed silent). See *The pi-directional follow-up* in AGENTS.md |

| — | "why does identity dropdown still have none and 'nodeinfo no longer available' … it should be blank until they select one" + "ping and traceroute are not working when I just tried" (2026-12-20 night) | **done — the picker is a prompt until a choice; both pings/traces were tests aimed at stale ids, not responder bugs** — (1) The `/slots` identity select no longer offers "none — no identity assigned": its first option is the prompt "Select identity…", and a **stored** draft carrying an id the daemon no longer offers for that slot's airframe is healed on load — to the file's own assignment for the slot when that is offered, to unassigned otherwise — so the dead "&lt;id&gt; — no longer available" entry (a stored draft carrying the legacy `nodeinfo` kind after the deployed file moved to the declared `nodeinfo-1` row) cannot linger; a carried id an open page stopped offering shows the prompt while the draft keeps it, and the protocol switch drops any carried id the new protocol cannot offer. Graded over CDP against a sim daemon on the deployed file's shape: fresh load shows both assignments, a stored `nodeinfo` heals to the file's row, a dead id on an unknown slot shows the prompt, clearing works, and the string "no longer available" appears nowhere. (2) The deployed box's log (current run, from 02:06Z) carries **zero** requests aimed at fadeface's current identities: no `ANON_REQ` direct or flood that our key opens (a flood aimed at us would log `mc request skipped: ANON_REQ flood-routed`), and no traceroute to `!698b5bcb` or the retired `!9d211c4e`. The pings visible were flood `ANON_REQ`/`REQ` aimed at *other* nodes — relayed per firmware, because a flood ping is answered by nobody (`simple_repeater/MyMesh.cpp:584-590` gates the three anon sub-types on `isRouteDirect`; `BaseChatMesh::sendAnonReq` floods only when the contact has no stored path). The Meshtastic traceroute that was visible (phone → attic box, 02:53Z) was relayed by fadeface on **both legs** with on-air receipts, and fadeface (`!698b5bcb`) sits in the returned route — the repeater side works. The 19:33Z identity switch moved both airframes to new keys (MT `!9d211c4e` → `!698b5bcb`, MC `0225c4`/`7d1b09` → `788344`), so the operator's app contacts point at ghosts. Re-test: re-add the contacts from the current ids, force an advert if the app has not seen one ("Send Broadcast Now" — the interval is 47 h), then ping (the first may still flood until the app stores a path) and trace `!698b5bcb`. |
| — | "please fix, an identity should easilly be removed/added. It shold disable any slots that all ready use that identity until a new one is replaced" (2026-12-21, continuing the ping round) | **fixed 2026-12-21** — two findings, one fix. **(1) The ping root cause is a first-hash-byte collision, not a responder bug**: fadeface's log carries zero frames addressed to any current or retired id (MT `to=698B5BCB`/`to=9D211C4E`: 0; MC `to=0x78`/`to=0x02`: 0; zero `mc request skipped:`/`reply ->` lines ever), while the responder is proven alive by three sim tests — and the neighbour table shows why: fadeface's `788344` and **BIRDSEYE ROUTER's `78c372`** share the leading hash byte `0x78`, MeshCore's ANON_REQ addressing works on the 1-byte dest, and the app resolves "prefix 78" to two repeaters, so the ping is never addressed or encrypted for fadeface's full key. Remove+rebroadcast cannot fix it (BIRDSEYE stays); the fix is **regenerating fadeface's identity with a non-`78` first byte**, which needs the remove flow to work. **(2) The remove flow was bricked by a bail in `Config::validate`**: removing the MeshCore identity `path_hash = "auto"` resolves from answered "Not saved" — an explicit relay ask + `auto` + no armed identity was a refusal. That state is **dormant and safe** (the engine never airs an unstamped MeshCore copy; the banner says so; the default-on relay already treated it as dormant), so the bail is gone: `auto` + no identity is dormancy for an explicit ask too, while a `path_hash` neither `"auto"` nor valid hex is still refused. The identities route now warns when a write leaves the relay dormant — asking the engine's real question (an enabled mc_advertise entity **a slot carries**, not merely "one is enabled") and naming both remedies; slot detachment on remove already existed (`detach_slot_identity`). The DORMANT banner, `McRelay::enabled`/`mc_advert_armed` docs, the openapi description, `web-api.md`, `containerization.md` and the example seed were corrected with it. Pinned by `disabling_the_last_advert_goes_dormant_not_refused`, `removing_the_last_stamping_advert_goes_dormant`, `removing_and_regenerating_the_relay_stamp_identity_round_trips` and `auto_path_hash_is_the_identity_and_goes_dormant_without_one`; 768 rr-daemon tests green, workspace green, clippy + rustdoc `-D warnings`, copy-lint unchanged. See *An identity removes cleanly* in AGENTS.md. **After the deploy the operator's path is**: remove `mc_advertise-2` → generate a fresh identity → check its first hex byte is **not** `78` (the answer carries `path_hash`; regenerate if it collides) → assign it to `meshcore-2` → re-add the contact in the MeshCore app → ping (the first may still flood until the app stores a path) |
| — | "deleting identity worked, recreating did not fix ping issue … is it not even using new identity??" (2026-12-21, same day) | **fixed** — it was not using a new identity: remove left the seed on disk (a key outlives its row), the auto-named id allocator handed the regenerate the **same id** (`mc_advertise-2`), and generate **adopted** the orphaned key — same node `788344`, same colliding `0x78` byte (proven on air: the on-demand advert went out as `788344` 20 s after the recreate, `tx-witness path=b4`). Auto-named ids now **skip** ids whose derived seed file exists (shared derivation `config::derived_key_path`), so remove→generate always mints a fresh seed; a generate that adopted (`created: false`, the explicit `id`/`key` case) answers a warning naming the path, the reused node and the remedy. Pinned by `generate_after_remove_mints_a_fresh_identity_over_an_orphaned_seed` + the reuse test's new warning assertion; the stale pre-dormancy 400 bullet in web-api.md corrected in the same pass. fadeface unblocked operationally: its orphan retired in-volume to `.retired-788344`. 769 rr-daemon tests green. See *The recreate silently adopted the old seed* in AGENTS.md. |
| — | "i tried pinging other nodes on same version… and they all get timeout, so there is still a pinging problem" (2026-12-21 evening) | **investigated; root cause is MeshCore's own rule, not a version regression.** fadeface's log contains **no frame ever addressed to it** (no `to=0x78`; zero `reply ->`/`mc request skipped:` lines), so its responder was never reached. The air shows the operator's companion (`0x48`) flooding `REQ`/`TXT` because the app holds **no path**, and a flooded `ANON_REQ` ping is dropped by every node by design (`simple_repeater/MyMesh.cpp:585-591` — answered only on `isRouteDirect`), while stock repeater firmware answers a status `REQ` only for a known admin client. The **app** does receive an advert's path (`CMD_GET_ADVERT_PATH`) and can push it back as the contact's `out_path` (`CMD_ADD_UPDATE_CONTACT` → `updateContactFromFrame`) — which is why other routers ping direct with no login. Fadeface's advert path had not reached the app, and a path-less ping floods; every node refuses a flooded ANON, and firmware's own `populateContactFromAdvert` leaves `OUT_PATH_UNKNOWN`. fadeface also has not heard `0x48`'s advert (15 MeshCore neighbours, none `0x48`), so it cannot authenticate that node's REQ to send the PATH return that would teach the app. **Instrument fix landed**: `Frame::anon_hashes()` names ANON_REQ's `dest_hash` + sender key prefix, so the `mc ANON_REQ` log line, snoop row and PHY view can attribute a ping (pinned by `an_anon_request_names_its_destination_and_key_prefix`); no air behaviour changed. **Open, operator's call**: make pings answerable by (a) implementing the deferred admin/login path flow, or (b) answering flooded ANON_REQ/BASIC behind an opt-in (documented deviation). See *A MeshCore ping is not a free probe* in AGENTS.md. |
| — | "please also check tracepath functionality as well, as thats also not working" (2026-12-21 evening) | **fixed** — the trace relay read the wrong bytes. `relay_trace` scanned the header **path** for our prefix, but on a TRACE that array holds **SNR bytes**, one per relay crossed (`Mesh.cpp:61`); the hop list is at the end of the **payload** (`sendDirect`'s TRACE append, `:698-702`), and firmware's match is positional: `payload[9 + (path_hops << path_sz)]`, entry `1 << (flags & 3)` (`:48-58`). So nearly every trace whose next hop was us was refused and died at our door. Fixed in `8c0cc14`: positional match, destination arm (`offset >= len`) left alone (a repeater's `onTraceRecv` is a no-op), 2-bit entry size honoured, payload verbatim; tests rebuilt to firmware's layout (hop list in payload, SNRs in header path, 2-byte entry, 62/63-SNR boundary) and the sim test injects that shape. See *The trace relay read the wrong bytes* in AGENTS.md. |
| — | "show a subset of the hash for rustrepeater and the mesh rust crate" (2026-12-21) | **done** — `ui/src/format.ts::buildLine` now shows seven-character daemon and rustmesh commit hashes beside their versions/tags, including a library tag and hash together; full API values remain available for diagnostics. Added `ui/tests/format.test.mjs` and `npm run check:build-line` to `tools/ci.sh`; full `sh tools/ci.sh` green. |
| — | "looks like rust crate version got removed. if its too tight, why don't we have a about model that opens when clicking that gives additional technical details including version, full git commit hash, build date etc.?" (2026-12-21) | **done, browser-graded** — the compact line gives the library clause its **tag when it has one, its version otherwise** (`rustmesh v0.1.0` for a tagged release, `rustmesh 0.1.0` for a workspace build), and a workspace library drops its hash because it would only repeat the daemon's; the full facts live in one **About this build** dialog (`ui/src/components/BuildAboutDialog.tsx`), opened by every copy of the version line: the sidebar foot, the phone More sheet and the Overview's Build row (a `btn sm ghost` action). The dialog follows the packet viewer's modal contract (scrim + `role="dialog" aria-modal`, Escape/scrim close, focus trap, close button first, body scroll frozen) and shows version, release tag, **full** commit hash, build time (the daemon's `built_epoch`, never the browser's clock) and the rustmesh version/tag/commit with an honest source line (`workspace` = built from this repository's path dependencies — which is also why a dev build's library stamp names the daemon's own commit instead of a published hash). Backend: `build.rs` now stamps `RR_BUILD_COMMIT_FULL`, `RR_BUILD_EPOCH` and the library's version/source/commit-full (`RR_LIBS_*`), served additively on `/api/status`, the JSON index and both WS handshakes + the openapi schema; the Dockerfile and `docs/containerization.md` carry the new build args. `libs` is `null` only when the build recorded no rustmesh package at all. Graded: full `sh tools/ci.sh` green, `scan-clean` clean, 6 formatter tests, and CDP on a `backend = "sim"` run at 1440×900 and 390×844 — sidebar and sheet lines open the dialog, focus lands on Close, Escape closes, the Overview action opens the same dialog, the card fits 390 px. |
| — | "pings are only supposed to be 0 hops … tracepaths can be multiple" + "firmware sees 2 is below the minimum of 60 minutes and resets advert.interval to 0" + "create a button in the UI for sending a 0 hop broadcast on demand" (2026-12-21) | **confirmed against firmware and implemented as on-demand only** — `CommonCLI::savePrefs` disables `advert_interval` whenever `advert_interval * 2 < 60` (`src/helpers/CommonCLI.cpp:160-164`), and `set advert.interval` accepts only 60–240 minutes; the docs' **Default: 2 on a factory-fresh node, then 0 (disabled) once configured** is therefore exact. So this daemon schedules no zero-hop timer: the configured repeater's steady state is 0, like stock firmware after the first save. The zero-hop form exists on demand as firmware's `advert.zerohop` (`ROUTE_DIRECT`, `path_len = 0`; `Advertiser::plan_local_frame`), served by `POST /api/advert {"protocol":"meshcore","local":true}` and by the MeshCore card's **Send 0-Hop Advert** button on `/identities`; it never moves the flood schedule and is MeshCore-only. The flood advert interval (the deployed file's `169200 s`) is untouched. Graded by `a_local_advert_is_zero_hop_and_on_demand_only` and `a_zero_hop_advert_is_parked_as_local`; a first ping may still be flood-routed until the app stores a path. |

| — | Operator's answer to the round's two open questions: forward other nodes' adverts **on** (both boxes and as the code default); keep TRACE **stock** — no reply as destination (2026-12-21) | **done** — `[mc_relay] adverts` now defaults to **true**. An advert is the only MeshCore frame that teaches a client *who* a node is and *how to reach* it (the app learns a contact's `out_path` from the flood advert's relay stamps, `CMD_GET_ADVERT_PATH` → `updateContactFromFrame`), so a repeater that refuses one makes every node behind it unnameable and untraceable — exactly the symptom the ping and trace rounds kept hitting. Both deployed boxes were logging `mc fwd skip: advert` on every advert they heard while the net's other repeaters copy them (`11 01 b4 78…`, `11 01 35 78…` — facts 20/31). Firmware's `routeRecvPacket` (`mc:src/Mesh.cpp:252-288`) has **no** advert exception. Third correction of the same class after `max_hops = 3` and `same_slot = false`: a conservative default we invented that reads as a broken network. The storm worry is bounded by mechanisms firmware relies on — the Ed25519 verify a forged advert cannot pass (gap 3), the packet-hash dedup that turns our own copy into `mc dup`, and the strictly-newer timestamp (fact 23). `adverts = false` still buys ~0.76 s of air per advert and the skip runs *before* the verify, so refusing costs nothing. TRACE is unchanged and deliberate: a repeater's `onTraceRecv` is a no-op (`Mesh.cpp:42-68`), so we forward a trace whose path names us and never answer one. Also give the advert TX log lines the frame head (`f=`), which the relay line already carried: the two advert forms differ in **one byte** (`0x11` flood vs `0x12` direct), so without it the log cannot answer the first question after pressing **Send 0-Hop Advert**. Proven on a `backend = "sim"` run — button `f=1200…`, flood send `f=1100…`, both `mode=0x20 irq=0x0001`. Graded: `tools/ci.sh` green, 773 `rr-daemon` tests |

Two sessions earlier in this round reported "done" without writing any files, so
treat a subagent report as a claim until `git status` shows the file. `neighbours`
and the whole of `ui/` are the second attempt at those. The 2026-12-11 confirmation
round adds the other failure mode: a delegated doc session that reported changing
five lines and deleting one it had invented, having actually edited one row and
deleted nothing (`git diff` shows it). Same rule, same reason.

## Published as two repositories (2026-12-14)

`docs/publishing.md` is the record — the split and why the licence forces it, the
generators, the forced order, the scans, the CI, the mirror. What belongs here is
what was asked, what is blocked on a human, and the two decisions that changed the
plan on the day.

**Asked:** publish the workspace as `rustmesh` (permissive libraries) and
`rustrepeater` (the GPL application) from one development tree, with nothing
machine-, operator- or secret-specific in either. GitLab is primary; GitHub is a
read-only mirror; the pre-public history stays on the private origin.

**Delivered:** both repositories are public and green on `main`; `rustmesh`'s tag
`v0.1.0` resolves from a clean host with no credential, which is the release check
that matters (a pipeline runs with its owner's token, so a private tag looks green).
Both trees carry `tools/scan-clean.sh` and its self-test. The GitHub mirrors are
green, and `ci` has run and passed on each mirror on the commit the mirror
delivered — the container-build job included. Both `github.com/<owner>/…`
repositories now hold `main`, and `rustmesh`'s `v0.1.0` came across with it: *only
mirror protected branches* filters branches, not tags.

**Two decisions that changed the plan:**

1. **Two commits, not one.** `main` is protected against force-pushing and a
   maintainer cannot lift that for its own branch over SSH, so the corrections
   landed as a second commit on top of the published first one. Tags are
   unprotected, so `v0.1.0` moved to the corrected tree — and since the
   application's `Cargo.lock` pins a tag's *commit*, that move makes regenerating
   the application tree mandatory, not optional. The recipe is in
   `docs/publishing.md` under *The recipe for a correction after the first push*.
2. **`tools/scan-clean.sh` is a push gate, not a CI step.** A tree generated
   against a local bare repository carries that local path by construction, so a
   check that is red on every generated tree gets commented out within a day. CI
   runs only its `--self-test` and refuses a tree that lacks the script.

**Configured, and it did need a mouse.** Settings → Repository → *Mirroring
repositories* on each GitLab project — URL `ssh://git@github.com/<owner>/<repo>.git`
(not the SCP form), direction push, auth **SSH public key**, username `git`, *keep
divergent refs* on, *only mirror protected branches* on, and **Detect host keys**
pressed before saving. The key GitLab shows on the resulting row becomes a **deploy
key with write access** on the matching GitHub repository; that is the form of
credential that can push a commit containing `.github/workflows/ci.yml`, which a
personal access token without the `workflow` scope cannot. Two things this took,
both written up in `docs/publishing.md`: the host keys are read only when the row is
created, so a row created without them has to be deleted rather than edited; and the
public key belongs to the row, so the re-created row's key — not the first row's —
is the one GitHub needs, and a stale one shows up as an update that never finishes
rather than as a refusal.

## A slot carries one identity, Preview is a dry run, and the refusal names the fix (2026-12-14, operator report: "I generated an identity, then Preview on Slots said `slot \"meshtastic-1\": identity \"nodeinfo-1\" is not a known identity entity`")

Three defects behind one screenshot, and the operator's own framing ("meshcore
isn't being related properly") was the tell: the file and the browser were
telling **different** stories and neither said how to reconcile them.

**(1) The refusal was true but unactionable.** An identities `remove` (proved
by the <bench-host> `.bak` diff: the `[[identities]] nodeinfo-1` block was the only
change at 01:44:15Z) deleted the entity a saved browser draft still named.
`Config::validate` correctly refused the draft, but its message named neither
*what happened* nor *what to do* — it read as the server disagreeing with
itself. It now says: `identity "nodeinfo-1" is not a known identity entity — it
was removed or renamed; pick another for this slot, or add it again on
/identities`.

**(2) The stale value was invisible in the editor.** The `/slots` picker was a
rail of toggles for offered entities plus a **non-interactive `<span>` chip**
for a carried value the daemon no longer offered — the operator could see the
id but could not remove or replace it, so the draft stayed poisoned across
reloads (`localStorage` keeps drafts). A carried value now stays a **select
option** labelled `<id> — no longer offered` (unknown id) or `rides another
airframe` (known, wrong protocol), so the recovery is one click.

**(3) A slot could hold more than one identity, which no egress could honour.**
Egress resolves by kind (`mc_advertise`/`nodeinfo`/`position`), so
`["nodeinfo", "position"]` on one slot meant two entities sharing one
scheduler slot and two rows fighting for one timer. `Config::validate` and the
draft check now refuse a second value **by name** (`slot "x" carries 2
identities (…) — a slot carries one: keep one here and move or remove the
rest`); the picker is a single select — pick replaces the whole assignment —
and a draft that holds more renders an amber `carries 2: …` badge that the next
pick collapses. The deployed <bench-host> file (one id per slot) is untouched by
the rule.

**Preview was lying about being a preview.** The sticky bar said "nothing is
written until Apply", but Preview POSTed the write route — a preview of a
moving plan **wrote the file**, backed it up and parked the reload (proved on a
sim run: Preview moved `config.toml` to `sf = 12`). `POST /api/config/slots`
now takes `"dry_run": true`: same candidate, same `check`, same answer document
(`changed`/`diff`/warnings/armed view) and **no write, no `.bak`, no parked
reload** (`restarting: false`, note `preview — nothing was written`); a refusal
comes out of the same validation arm, so what Preview shows is exactly what
Apply would answer. Apply is unchanged and remains the sole writer.

Graded: `cargo test --workspace` **947 green** (new: two-identity refusal by
name in `config.rs` + the draft mirror, the actionable unknown-entity message,
`a_dry_run_preview_answers_the_diff_and_writes_nothing` — which asserts the
file byte-identical *and* the non-dry POST writing right after), clippy
`-D warnings`, `tsc`/`check:tokens`/build clean. Browser-graded over CDP on a
`backend = "sim"` run: the picker (single select, offered entities labelled), a
pick → Preview leaving the file's sha256 and mtime untouched while the diff
card appears, Apply writing `identities = ["nodeinfo-1"]` and answering
`Restarted Live`, and the seeded stale draft (`["nodeinfo-9", "nodeinfo"]`)
rendering both values with the amber badge and collapsing on one pick.

## Write, and it applies itself — the restart dance is gone (2026-12-13)

The operator's ask: *"this whole asking user to restart thing is awkward. Can we
make it so any kind of change that user wants makes restart button easily
available, or even better if apply button can just change it to begin with?"*
Both, in that order: **a config write now reloads the run onto what it wrote**,
and a restart control is available from anywhere when something is still
pending. The same round fixed the no-op wording: a write that moved no byte is
**`No changes`**, everywhere, on every page.

### Why a reload and not a true hot apply

An in-process reload was the obviously better answer and was rejected on the
evidence this file is full of. Mode (`run`/`monitor`/`survey`), `[radio]
backend`, `[[radios]]`, `[server] port` and `[web] listen` can never be moved by
a running process, so an in-process path would be a partial mechanism with a
"class of key it cannot apply" footnote — and fact 30's lesson is that a radio
mis-armed by a partial change reads as *silence*, not as an error. The scan loop
is the part of this daemon with on-air proofs behind it; threading a
config-version channel through it to save one cooperative exit trades a proven
relay path for a reload path with no proof. So the change is at the level above:
**the write is still not a retune, but the write now schedules its own restart.**

### The mechanism

`config_api::park_reload(api, wrote, changed, want_restart)` parks
`restart::Target::Same` on `Shared` — the identical request `POST /api/restart`
parks. The scan loop reads it at the top of its next iteration and leaves the way
a shutdown leaves (fact 41's cooperative exit: `[state]` flush, then the MQTT
good-bye published before DISCONNECT, fact 40's ordering), after which
`restart::apply` `execvp`s the same argv. Same PID, same ports, same supervisor,
and the `[state]` the child restores is the one the parent just wrote — so a
reload does not re-advertise on a stale timestamp or re-send a packet id peers
dedup on (fact 23). A `survey` run reloads between grid steps.

Every config route ends in that one call: `apply`, `/slots`, `/channels`,
`/mc_relay`, `/mqtt`, `/adverts`, `/nodeinfo`, `/position`, `/identities`.
`POST /api/config/password` deliberately does not: the credential belongs to the
listener, so it swaps the live `Verifier` and never takes the field or answers
`restarting`.

`restart` is `true` when a body omits it — a write is the operator asking the
**run** to change, not only the file. `apply` posts raw TOML, not a JSON object,
so there its flag is the query parameter `?restart=false`. Five staged writes
behind one restart is the reason the flag exists at all: five reloads for one
intended change is five radio gaps.

### Three fields, because none of them substitutes for another

| field | what it answers |
| --- | --- |
| `changed` | did the file move — `false` means no byte, no `.bak`, no reload |
| `restarting` | did **this write** park the reload — `true` means the run is on its way |
| `restart_required` | is this run still armed from something other than the file — `true` even in the answer that started the reload, because the answer is written before the loop leaves |

`restarting: false` is three facts told apart by `changed`: nothing moved, the
caller staged it, or the run refused to. The refusal is a `[[radios]]` fabric —
one process serves every board, so re-execing it on one member's write would drop
the other radios' scan state — and `restarting: false` is what tells a page to
keep offering its own restart button instead of waiting for a reload that will
not come.

A write that parked a reload answers the note `restarting`
(`config_api::restart_note`), because a box that says the run is reloading and
then promises `restart to apply what changed` is the daemon contradicting its own
spinner. Every `restart to …` clause survives as what a **staged** write answers.
The one exception is the identities `remove` note (`identity removed — its carrier
is dormant, not invalid`), which states what something *is* rather than what a
restart would do, and keeps its sentence mid-reload.

`GET /api/status` grew a `config` block — `{path, pending}` — from
`Shared::config_pending()`, a **text** compare of the file on disk against the
bytes this process armed from. `rmesh ctl status` answers it too, because
`dispatch("status")` is one payload for both transports. `pending: null` means
unknown (a run with no file), never *up to date*; the UI lights the control only
on `=== true`.

### The UI half

* `ui/src/hooks/useDaemonRestart.ts` is the one poller: `waitForDaemon(onDone,
  {auto})` **waits only** and `useDaemonRestart` **posts then waits**. The
  distinction is the whole point — a write confirmation must never `POST
  /api/restart`, because the write already parked one and a second request is a
  second radio gap. The reply and the exit race, so a post-then-wait treats a
  refused request as a connection attempt, not a failure.
* `WriteOutcome.tsx` grew `writeTitle(changed)` — **`Config updated`** / **`No
  changes`**, one pair for all nine routes — and `Applying…` → **`Live`**, one
  line, for a reloading write. `restartLine()` is deleted: `restarting` replaced
  the guess it was making.

  The four words this replaced at HEAD were `Written` (most pages), `Already
  saved` (/slots), `Already set` (the admin credential) and `Config unchanged`
  (the three cards that already had a pair of their own). The three entries
  above this one record those words as what *their* round shipped; a grep for
  `Config unchanged` finds them, and they are superseded — the UI no longer
  contains that string anywhere.
* `RunControls` carries the operator's other half: when `config.pending` is
  **Restart to apply**, the sidebar's second control is that, labelled for what
  it does, whatever page you are on and whoever made the change (`rmesh`,
  another tab, a hand edit).
* All eight write surfaces converted — `/config` (apply, mc_relay, MQTT panel,
  broker passwords), `/slots`, `/channels`, `/identities` — each refetches on the
  proof so the "file vs armed" badges stop describing the process that is gone.
  `PasswordCard` waits for nothing; the /slots sticky bar keeps its richer phase
  text over the same hook.

### Graded

* `cargo test -p rr-daemon` **667 green**, `cargo test --workspace` green, clippy
  `-D warnings` clean. New tests: three router-driven `apply` tests (default
  reload, `?restart=false` staged, no-op parks nothing and keeps no `.bak`) and a
  new `web::identities_api::tests` module (six), plus `restarting` / no-op /
  staged assertions across the mqtt, slots, channels, mc_relay and advert suites.
  Refusals are pinned to park nothing (400, 403, 409) and the fabric case is
  pinned to stage.
* **Live, on a `backend = "sim"` run**: a `/slots` write with `sf` moved answered
  `restarting: true` / `note: "restarting"`; one second later the plan the run is
  **armed with** read `sf: 10` with a derived dwell of 1324 ms (was 2250); the
  PID was unchanged; `/api/status`' `config.pending` was back to `false`.
* `tools/mqtt-smoke/run.sh` has a phase for it — six checks: the answer, the
  written file, the armed plan, the `config` block, two startup banners in one
  log (`dwells=['2250', '1324']`) and the surviving PID. Two stale checks in that
  script were reworded at the same time: they asserted the advert note said
  `this run` / `until restart`, wording the 2026-12-11 copy sweep had already
  replaced, so the script had been failing at HEAD. That script also had a
  broker bug that hid until a run without a pre-existing broker: its generated
  `mosquitto.conf` said `listener 127.0.0.1 1883`, and mosquitto's order is
  `listener <port> [<host>]` — it opened "port 127." and died with
  `EADDRNOTAVAIL`, so the harness could only ever have run against a broker
  someone else had started.
* `tsc -b`, `vite build`, `npm run check:tokens` clean; copy-lint at **footers 0 /
  UI strings over 25w 9**; browser-graded on a sim run over CDP.

### What it costs, said rather than hidden

The dwell in progress is not interrupted — the loop leaves at the top of the next
one, so the gap is the rest of that dwell plus bring-up (the cooperative exit
measured 305 ms from signal to exit). The in-memory TX queue does not survive: a
relay that had not left yet is gone with the process, which is exactly why a
write is parked rather than performed mid-frame. `/api/metrics` starts a fresh
series (those counters are per-process and subtracting another process's totals
would be a lie) and the snoop and event rings start empty. `events_this_run`
restarts — that is the point of it, but a page must not read it as a drop.

## Write confirmations — one box, one clause (2026-12-11)

The operator's screenshot was the MQTT card's `Written` notice: a tall stack that
said *"this writes the file; the bus this run armed keeps running until restart"*,
then *"restart to apply"*, then the same again in different words. Three causes,
each fixed on its own terms:

1. **The prose.** Every config-write `note` is now **one short clause**
   (`restart to start the schedule` / `stop the schedule` / `arm what changed`,
   `restart to apply`, `the file already said this`), because `restart_required`,
   `changed` and `matches_running` already carry the restart and no-op facts, and
   the two notes that pasted `last_error` in beside a card that prints it were
   deleted. Companion-socket notes moved the same way (`queued — the loop sends it
   between dwells`, `restarting — the loop flushes state, then re-execs`).
2. **The layout.** `.notice` in `ui/src/styles.css` is `display: flex`, so every
   direct `<p>`/`<ul>` child became a narrow flex column — three columns of prose
   in a 65 `ch` box. A page-level `display: block` could not fix it: `main.tsx`
   imports the component sheets before `./styles.css`, so the single-class
   override loses the cascade. The box now has exactly **one** body element, so a
   page cannot reproduce the shape.
3. **The duplication.** Even in one column, the identity card said *"restart to arm
   what changed"* and *"a restart was already pending"* in the same box. The page
   now drops a detail whose fact the daemon's own line already states;
   `matches_running === false` is a second fact only on a no-op write, where an
   *earlier* write is the thing still pending.

`WriteOutcome` (`kind: "ok" | "warn" | "err"`) is the one shape: title (≤2 words,
past tense) + line (the daemon's note when it answered with one, else
`restartLine()`) + ≤2 details + `warnings` verbatim + `wrote`/`backup` chips +
optional action child. Ten surfaces use it — MQTT, the two identity tables,
`[position]`, channels, the config editor, slots, password, scan, TX, MeshCore
relay — and the refusal path still prints the daemon's `error` **verbatim**, mono.

Graded in Chrome for Testing 145 over CDP (`Page.captureScreenshot` after
`scrollIntoView` + `captureBeyondViewport: true` — a clip outside the viewport
photographs blank, which is what the first pass's 676-byte PNG was) against a
`backend = "sim"` run: every body column measured full width (`narrow: []`), the
slots box with a real change is 470×187 with a 158×44 Restart button as its child,
the no-op box is 470×70, `/channels` and `/slots` measure `scrollWidth ==
clientWidth` at 360 px. Rust side `cargo test --workspace` green (614 in
`rr-daemon`), `cargo clippy --workspace --all-targets -D warnings` clean,
`tools/ui-verify.sh` OK, `tools/ui-copy-lint.mjs` unchanged at 13 long strings.

## Write confirmations, round two — the operator's words (2026-12-11)

The operator's second report the same day was the identity card's box:

```
Written [nodeinfo]
restart to stop the schedule — next frame due in 641 s
broadcasts no nodeinfo
wrote /etc/rustrepeater/config.toml
backup /etc/rustrepeater/config.toml.bak
```

— *"This is confusing and not clear … simplify this and make it easier to
understand what this even means."* Three defects, all in the wording, none in
the facts the box carried:

1. **The title was a TOML key.** `Written [nodeinfo]` named the table, not the
   control the operator pressed. The title now names what was touched and the
   state it is in — `Meshtastic nodeinfo off`, `MeshCore adverts on`,
   `Position updated`, `… unchanged` — from the card's own half titles
   (`IdentityCard.tsx::TABLE_LABELS`, `PositionCard.tsx::describe`). The
   planned table's `enabled` wins over the action, so a `set` carrying
   `enabled = false` still reads as "off".
2. **The note read as a contradiction.** "restart to stop the schedule — next
   frame due in 641 s" promised two opposite things in one line. The truth is
   that the write only moves the file and the *running* schedule sends one more
   frame until the restart; the note now says that as a consequence —
   `restart to stop broadcasting — until then, the next frame goes out in
   641 s` — and the vocabulary is the card's own (`start/stop broadcasting`,
   `apply what changed`; never "the schedule"). `advert_api.rs::Action::verb`
   and `note_after_write`; the position route's three verbs moved with it.
3. **A bullet restating the title.** "broadcasts no nodeinfo" said "off" in
   fragment form. The planned line now appears only on a write that arms
   something, and says what comes after the restart: `after restart: nodeinfo
   every 12 h as "rustrepeater" from slot longfast`.

The paths stay as chips (the established shape), and the no-op note lost its
redundant subject: `already off — the file has no [mc_advertise] block`. The
three note tests were updated in place (they pin the strings, so they pin the
new wording too). Graded in Chrome for Testing 158 over CDP (1440×900,
`Page.captureScreenshot` after `scrollIntoView`) against a `backend = "sim"`
run, across three restarts so each box was graded in the state the file really
held: **`Meshtastic nodeinfo off`** / `restart to stop broadcasting — until
then, the next frame goes out in 43089 s` (the operator's own case, the
countdown being the run's), **`MeshCore adverts off`** (same shape),
**`Meshtastic nodeinfo on`** / `restart to start broadcasting; nothing is
scheduled in this run` + `after restart: nodeinfo every 12 h as "sim bench"
from slot meshtastic-1`, **`MeshCore adverts on`** (same shape), **`Position
off`** / `restart to stop broadcasting the position`, and **`Position on`** —
the form-submit-into-an-off-table case, which the pre-write state turns into
"on" rather than "updated". Every box: title, one line, path chips, no fragment
bullet. One behaviour worth knowing while grading: after a disable the card's
button keeps saying "Disable" until the restart, because the button follows the
**armed** run (which really is still broadcasting) — the file's half moves, the
run's does not, and that is the same split every other identity surface states.

## Write confirmations, round three — "Config updated" and a button (2026-12-11)

The operator's follow-ups, in their words: *"experience is still just not great,
Can't we just say Config updated, and a restart button next to it to restart the
daemon?"* and *"'restart to start the schedule; nothing is scheduled in this
run' does not help the user, please remove that"*. The box is now two things:

- **`Config updated`** (or **`Config unchanged`** when the file already said
  it) — no line, no bullets. Everything the box used to recite (which table
  moved, what the run arms after the restart, the armed run's countdown) is on
  the card **above** the box, where it belongs: the box confirms the write, the
  card reports the run.
- **A `Restart daemon` button** inside the box (`ui/src/components/
  RestartButton.tsx`), offered only when the write answers `restart_required`:
  `POST /api/restart`, then poll `/api/status` until the daemon answers again —
  the reply and the daemon's exit race, so a bare reply would claim a restart
  that is still under way. It becomes `Restarting…` then `Restarted`, and
  re-reads the page. The /slots box keeps its own richer phase UI; same
  contract, smaller shape.

And the daemon's note lost its unarmed clause: an unarmed run (a monitor run, a
fabric radio whose slots belong to another board) now gets the same one clause
as an armed one — `restart to stop broadcasting`, full stop. The countdown
clause stays, gated on `armed`, because it is the run's own fact. Pinned by
`a_disable_on_a_run_with_no_scheduler_says_only_what_to_do`, which now asserts
the note **equals** the one clause.

Graded in Chrome for Testing 158 over CDP on a `backend = "sim"` run: the
disable box is `Config updated` + `Restart daemon` + the path chips and nothing
else; clicking the button restarts the daemon and the box reads `Restarted`
while the card above re-reads the armed schedule; the position card's box is the
same shape. **Deployed 2026-12-11**: the `linux/arm64` image was built on the
dev host (`6cf5cf4f499e`), loaded on the bench host and retagged `rustrepeater:local`
(the image it replaced kept as `rustrepeater:prev`), and the container
recreated — healthy, on live air, serving `index-DuBT9yhD.js`, with the new
note literal in the binary and the removed clause absent from it.

## Reliability round — four gaps ported from `yaymesh-firmware` (2026-12-11)

Requested after the MeshCore relay investigation: make relay reliable and
observable, not just "the wire format is correct". All four landed on `main`
as opt-in behaviour; an existing file keeps its old bytes unless it names the
new keys.

| Gap | What landed | Status |
|---|---|---|
| 1 | `[relay] wake_slot` + `wake_probe_ms` / `wake_timeout_s` / `wake_active_ms`: one slot continuously received, the named slot probed; a hit extends the active cadence | code + `rustmesh-sim` tests; **not on air** |
| 2 | Adaptive CAD `detPeak` per slot (`peak_adj`, 10 s window, >5 % raises, six <1 % windows lower, offset 0 = old byte) | pure/unit/sim tests; real-noise raise **not on air** |
| 3 | `false_hits` / `false_pre` / `late` kept apart per slot, in `/api/noise`, `/api/metrics` (minute sums) and `/metrics` | unit + API + sim tests |
| 4 | `[retry]` modes (off default) + MeshCore overhear stand-ins; same queue/LBT path; `/api/status` retry/overhear attempt counters | unit + sim tests; peer echo and firmware acceptance **not on air** |

`cargo test --workspace`: **874 passed, 0 failed**; clippy clean. Durable
design notes live in AGENTS.md fact 50, `config.wake.toml` is the wake
example, and `[retry]` is documented in `retry.rs`'s module doc.

**Deploy is done 2026-12-11**, with the live container as the witness: the
`linux/arm64` image was built on the dev host (default buildx +
`qemu-aarch64`), `docker save`d, loaded on the bench host, retagged
`rustrepeater:local`, and `docker compose --profile radio up --no-build
--force-recreate` recreated the container at 17:26Z. The live `/api/status`
carries the new `stats.retry_*` / `stats.overhear_*` fields and
`slots[].peak_adj` (5 on `longfast`, 1 on `meshcore-us`), `/api/noise?window_s=120`
answers live CAD-false-hit accounting (73/1159 = 6.3 % on `longfast`,
18/1156 = 1.56 % on `meshcore-us`), and the log shows the adaptive
`cad peak slot …` raises. **MeshCore relay is now witnessed on air**
(2026-12-11 ~17:30Z): the `meshcore-us` slot heard a third-party
`mc GRP_TXT flood hops=1 len=38`, logged
`mc fwd GRP_TXT -> slot meshcore-us len=39 hops=2 stamp=<its own identity>`, and a
second later the receipt `on air slot meshcore-us GRP_TXT len=39 …
mode=0x20 irq=0x0001 f=1502b4024d15e911`. The frame bytes are the
fact-20/29 shape: path_len `02` with path `b4 02` — `b4` was the
repeater that heard it first and `02` is our identity prefix appended
by the forward. The MeshCore slot's `tx` rose `0 → 1`; `/api/status`
reports `meshcore-us rx=2 tx=1`. `mc dup … path=35` is another
repeater's copy of the original, not our copy, and no `mc tx-witness`
came back in the same window, so the operator's app repeat count is
still the peer-side confirmation. Wake cadence and a retry stopped by
a peer echo remain ungraded on air.


## 0 — MeshCore relaying (diagnosis, recorded so nobody re-debug it)

The running demo was `rustrepeater monitor /tmp/demo-app.toml`.
`monitor` is deliberately RX-only (`main.rs::is_monitor`), and it says so in
its own header:

```
[mc_advertise] is enabled in the config, but this is a monitor run: no TX
mc relay ENABLED (max_hops=3, adverts=true, same_slot=true)
```

so `[mc_relay]` was configured and armed but no TX path existed. A relay run is
`rustrepeater run <cfg>` (or the container's default `CMD`). Two supporting
observations from the same log:

- The MeshCore slot heard **nothing at all** (`slot 1 meshcore-us rx=0`) while
  the Meshtastic slot heard 1055 frames. Per fact 21/30 that is either a quiet
  MeshCore air or a wrong preset — but the slot is `910.525 MHz SF7/62.5k
  sw=0x1424`, which is the preset the net was confirmed on bidirectionally, and
  `rx=0` with `crc=0` means not even a preamble, which is what silence looks
  like. Silence is not evidence of a broken link.
- A relay only becomes visible to the sender when a **third party's** frame is
  repeated: a node never repeats its own frames (fact 29). To watch it, the
  operator sends on `dmb`, and the witness is `tools/mc-node-watch` (the
  companion bridge at `<witness-host>:8765`) printing `path=7d`, not our own log.

**Action taken:** the demo was restarted as `run`. **Still to confirm with the
operator:** send a text on `dmb`, then check `mc fwd GRP_TXT … stamp=7d1b09`
and `on air … mode=0x20 irq=0x0001`, and `path=7d` at the witness node.

**Update 2026-11-29, after the restart.** The demo is relaunched as
`run /tmp/demo-app.toml` (it was `monitor`), so forwarding is live:
the banner answers `mc relay ENABLED (max_hops=3, adverts=true, same_slot=true,
path_hash=7d1b09 (our identity)): 2 forward target(s)` and the scheduled advert
left as `mc advert node=7d1b09 … mode=0x20 irq=0x0001`.

A second cause is visible in the numbers and is **not** a bug: a two-slot dwell
scan gives the MeshCore slot a 250 ms usable window in a 3327 ms cycle —
**7.5 % coverage** (fact 34) — so most texts on that air are never heard, and a
frame we do not hear cannot be repeated. `[relay] scan = "cad"` (fact 35: a
two-slot CAD cycle measures ~54 ms) is the fix for that number; it is a config
change, not code, and was left to the operator to decide mid-test.

**The proof that nothing in the MeshCore path regressed** (from
`tools/mc-node-watch`'s mirrored log, `/tmp/correlate.log`, which keeps
the daemon's own lines with a `[B]` prefix across restarts). **Today 07:04**, an
earlier run of this same config heard three third-party group texts and forwarded
every one, and the witness node at `<witness-host>` logged them with our stamp:

```
[B] 07:04:20  mc GRP_TXT flood hops=0 ver=0 len=37 rssi=-10 snr=12.25 slot meshcore-us
[B] 07:04:20    mc fwd GRP_TXT -> slot meshcore-us len=38 hops=1 stamp=7d1b09 delay=1.2s
[B] 07:04:21  mc dup GRP_TXT flood len=38 hops=1 path=b4 ...   ← the two peers' copies
[B] 07:05:19    mc tx-witness ADVERT hops=1 path=b4 — repeated on by b4
[B] 07:05:20    mc tx-witness ADVERT hops=1 path=35 — repeated on by 35
```

and at **11:48** and **12:03** the witness saw our own advert `node=7d1b09
len=121` followed by `path=b4` and `path=35` copies of it — both repeaters still
accept our identity. The operator stopped seeing "relayed by" at ~11:47, which is
the minute *I* restarted their daemon as `monitor`. So: the code is fine, the
`[mc_relay]` config is fine, and the fault was the run mode I chose — recorded
here so the next person checks the run mode and the mirrored log before the code.

**Action taken after that finding:** the demo runs `run` again, and the config now
also has `[relay] scan = "cad"` + `lbt = true` (kept in
`/tmp/demo-app.dwell.toml` as the previous version), because the other
number that limits relaying is RX coverage: the dwell scan hears each slot
7.5 % of the time, the CAD scan probes every 54 ms. The MeshCore air is also not
always on `dmb` — the witness saw a group text at 08:57 on channel hash **0x11**
(MeshCore's default/public group), not 0x4d, so a "we did not repeat it" report
must be checked against the `ch=` the frame arrived with.

One honesty gap this diagnosis exposed, to fix with the engine slice: the
MeshCore path returns **without a log line** when a fresh frame is not
forwarded because it was not a flood (`!f.is_flood()`), because the run is a
monitor, or because `[mc_relay]` is off. That silence is exactly what made
"did the relay decide no, or did nobody ask?" unanswerable for an hour — the
first minutes of the relaunched run showed a fresh `mc ADVERT` and
`mc_fwd=0` with nothing between them (that advert was route `DIRECT`, which
MeshCore repeaters do not forward, so `no` was correct — it just was not
*said*). A `mc fwd skip: …` line for each of those three is the whole fix.

## -1 — role default

`[relay] role` already defaults to `client` in code (`Relay::default()`,
`Role::default()`, `Slot::role()` falls back to the plan role, the Meshtastic
nodeinfo role default is 0/CLIENT). What said `router` was the shipped template
`crates/rr-daemon/examples/config.combined.toml` (a leftover from the timing
confirmation, where the early window was the point) and the operator's copy of
it in the session's scratch directory. Both now read `client`.

## 1 — Neighbours: state, names, direct-only, relay bytes

- **Keep state**: neighbours are already persisted and restored
  (`rmesh ctl nodes`), so this is about what is stored per neighbour, not new
  plumbing. Names collected from nodeinfo must survive a restart.
- **Names**: Meshtastic `NODEINFO_APP` (**portnum 4**, from firmware's own
  `PortNum` enum — an earlier note here said 6, which is `ADMIN_APP`) packets
  carry long/short name —
  decode them on the RX path when they are readable and attach the name to the
  node id. MeshCore adverts carry `pubkey|ts|sig|data` with the name
  (`ADV_NAME_MASK 0x80`), and the node id is the pubkey prefix (fact 19/23).
  A name is a **claim from the sender**, never a proof: every row answers
  `name_source` beside it, and a `User.id` that disagrees with the header `from`
  is reported as a mismatch instead of adopted.
- **Direct-only view**: a neighbour is "direct" when it was heard with zero
  relays — for Meshtastic that is `hop_limit == hop_start`, for MeshCore
  `Frame::path_hops() == 0`. `Neighbour` gained `hops`/`direct_seen` for this;
  the page gets a filter, and "direct" must be labelled as *heard directly*
  rather than a claim about where the node lives.
- **Relay node bytes + metrics**: the set of path/hop bytes seen on this air —
  Meshtastic `relay_node` byte (the low byte of the forwarding node id, what a
  Meshtastic app shows as the repeater), MeshCore flood-path bytes. Each gets
  the counters we actually have: frames carrying it, first/last seen, and the
  hop positions it appeared at. A byte with no matching nodeinfo stays an
  unknown relay — naming one would be a claim the daemon did not observe.
- **Candidate names from other nodeinfos**: for each observed relay byte, list
  the nodes whose node id ends with that byte and whose name we collected.
  That is a *candidate* list (the byte is one byte of a 4-byte id: collisions
  are expected), so it must be presented as candidates, never as the relay's
  name. Reference implementation to read for the algorithm, ideas only, mind
  the license: `~/Projects/ramble` (Kotlin Meshtastic+MeshCore client).

**Landed.** `neighbours.rs` is the store: `Neighbour` is what a *hearing* tells us
(counters, the last frame's RSSI/SNR with best-ever SNR kept separately, `hops` from
the relays on that frame, `direct_seen`), `NodeExtra` is what a node **claims**
(name, short name, hardware, role, position, and the snoop cursors of the frames
those claims arrived in), `Store` is one table per airframe keyed `mt:<hex>` /
`mc:<hex>`. It is fed only from the RX paths, flushed into `[state]` and restored at
start (`hops`/`direct_seen` are `#[serde(default)]`, so a state file written before
this round still loads), and read by the one route: `GET /api/nodes` grew
`total`/`known`/`direct_rule`/`relays[]` next to `nodes[]` rather than becoming a
second endpoint.

Two things about the agreed contract are worth recording. The separate
`GET /api/neighbours/node/<node>` route was **not** built: it would have had nothing
to say that a `/nodes` row does not already carry, and a second shape for the same
rows is a way for the two to drift — `docs/INTEGRATE-neighbours.md` §5 records the
decision. And the relay row grew past the contract rather than short of it:
`hops_positions[]` stayed (the hop counts seen on frames carrying that byte), and
`rssi`/`snr4` joined it — the levels of *that relay's* own last frame, which is the
number that says something about a repeater — along with `unnamed_matches` and, per
candidate, `matched` (`suffix` for a Meshtastic id's last byte, `prefix` for a
MeshCore path entry, fact 29) so a view can say *how* it guessed instead of leaving
a one-byte guess looking like a fact.

Graded against the live panel (216 rows): `direct_only=1` matched 3, two nodes
carry names and both are MeshCore adverts, and three Meshtastic relay bytes came
back with `candidates` and an `unnamed_matches` count — a byte that matches nodes
nobody has ever heard a name from is answered as that, not as a blank. A Meshtastic
`POSITION_APP` then arrived on air and `/api/nodes` answered `mt:182AC3C9` at
`40.815821, -74.475110` with `pos_via: "POSITION_APP"`: the conversion from
deg×1e-7 happens at the boundary (`Position::from_mt`), the store holds deg×1e-6,
and the API answers plain degrees in both units' words, so no caller has to know
what either airframe ships.

## 2 — TX page: pick the channel

`POST /api/send` today takes `{"text", "protocol"}` and signs with the
protocol's default (first) row. It needs a channel selector:
- the request gains an optional channel **name** (never a key);
- `/api/tx/channels` (or reuse `effective.channels` + `effective.channels_file`
  from `GET /api/config/effective`) supplies the pick list: name, hash,
  protocol, `is_tx_default`, and whether a key is present — a row without a key
  can receive but cannot be transmitted on;
- an unknown name is refused with the list of names the daemon has;
- MeshCore and Meshtastic behave as today otherwise: a MeshCore group text is
  `GRP_TXT` with the channel's secret, a Meshtastic send is the `dmb`-style
  PKC route with the row's PSK. The key itself never round-trips through the
  API.

**Landed** — and not as a new route. `dispatch("send")` grew a `channel` field
holding a **name**, checked against the `Shared::tx_channels` view the engine
pushes at startup (`note_tx_channels`), so a wrong name is refused *before*
anything is queued and no request can carry a key or a hash. A refusal answers
the names that exist for that protocol. `/tx` reads
`effective.channels_file` for its picker and lists a keyless row as
**receive-only** rather than hiding it — "this hash decodes, and we cannot
transmit on it" is exactly what the operator needs to see, and it is what the
default-PSK work makes common.

Graded against the live panel: an invented Meshtastic name came back
`no_channel` — *"no meshtastic channel named … is armed; this run can send on
\"dmb\""*, no queue, no transmit — and `{"protocol":"meshcore","channel":"dmb"}`
was accepted as `{"queued":true,"channel_hash":"4d"}`. That second probe put one
real one-character MeshCore group text on 910.525 MHz; the picker was not going to
be graded by refusing every name.

## 3 — Noise floor, packet cadence and channel usage

The operator's words, in full: *"show the Noise Floor and graph in air activity
section and any other metrics page… Noise floor, not the rssi/snr of a packet —
but the background noise floor that the radio sees, and the interval between
received packets (I think), and maybe the channel usage."* Three numbers, none
of them packet RSSI:

1. **Background floor** — the level the receiver reports with nothing addressed
   to it. Two sources, and the API must say which one a number came from:
   - `rssi_inst`: the SX1262's instantaneous `GetRssiInst` (opcode `0x15`,
     `-raw/2` dBm) read while the chip is in RX with no frame pending — the
     only thing on this chip that answers "how loud is the idle air". This
     clone has caught us assuming an opcode before (§1.3-2), so the read is
     cheap, rate-limited, never on a poll with a frame event pending (fact 37),
     and a failed or implausible read is **no sample**, never 0 dBm.
     `rspike --noise` prints 20 real reads to settle whether `0x15` exists
     here.
   - `heard_frames`: the floor implied by what the PHY reported, CRC failures
     included. Real, and useful, but it is a *consequence* of the floor.
2. **Interval between received packets** — the gap between frames this slot
   heard: last / median / mean / max and a bucketed distribution.
3. **Channel usage** — how much of the recent window the air was busy: Σ heard
   frame airtime / window, plus the CAD busy fraction in CAD mode.

   **Follow-up (2026-12-23): Meshtastic-style channel utilization.** The
   operator asked whether `chutil`/`airUtilTX` can be reported. Meshtastic's
   `channel_utilization` is a 60 s rolling airtime percentage: TX + parsed RX +
   unparseable RX airtime (when its length is known) / 60 s; `airUtilTX` is our TX
   airtime / 1 h. MeshCore
   has no equivalent field (its firmware has cumulative `tx_air_secs` /
   `rx_air_secs` and a `TODO` for a moving-window metric), so this daemon
   computes both for either airframe from its own scan loop. `/api/noise`'s
   `usage` gained `tx_ms`, `channel_util_pct`, `tx_util_pct` and
   `lower_bound`; `/api/metrics`'s per-slot rows carry the same values per
   minute, the Overview prints the busiest air's figure as its own card, and
   `NoisePanel` labels them. The sum is **the same arithmetic under both scan
   bases**, so the number is comparable across them. A measured CAD row is a
   **lower bound**, and a dwell row is one when more than the one-bucket edge
   tolerance was unaccounted for; an unmeasured row has a null flag. What the CAD
   probes measured stays in `busy_pct` / `cad_probes` / `cad_busy`, which is a
   different question ("how often was something transmitting when we looked").

`SlotSignal`'s existing RSSI/SNR min/max + histogram stays where it is: that is
per-*frame* signal, a different thing, and the page labels them apart.

**Landed, and the opcode question is settled.** `GetRssiInst` (`0x15`) is real on
this clone and its answer is only a level **while the chip is in RX** (fact 43,
`docs/low-level-radio.md` §13): `rspike --noise 30` got 30/30 plausible in-RX
reads at −86…−88 dBm on idle 906.875 MHz air, and the three reads taken after the
chip had left RX answered raw `0xff` → −127 dBm. So the driver returns the raw
byte, `rssi_inst_plausible` (−125…−20 dBm) decides, and an out-of-band read is **no
sample** — it is counted as rejected and the API degrades to `source:
"unavailable"` rather than reporting a floor of 0 dBm. The scan loop samples at most
once a second, only in RX, only with no frame pending (fact 37), and the floor it
publishes is the **median** of the window so one loud frame cannot drag it.

Graded live over a 300 s window on the two-slot CAD plan: `longfast` floor **−83
dBm** (`now −81`, thermal −120.0, `margin_db 37.0`) from 185 samples, with **32 of
462** reads rejected and named as such in a caveat; usage `basis: "cad"` at **12.99
%** busy (538 of 4143 probes found a preamble) beside a separate `occupied_ms` of
25528 ms in 212647 ms listened; cadence 25 frames, median gap 2407 ms, with the
caveat that the CAD plan watched 70 % of the window. `meshcore-us` answered floor
**−93 dBm** (`now −98`, margin 33.1) from 40 samples, 3.12 % busy and **zero frames**
in the window — a floor with no traffic on it, which is exactly the case where the
floor has to be an idle-air read and not a by-product of heard packets.

## 3b — Snoop packet viewer

For a decrypted row, `/api/snoop` rows already carry a `text`/decoded view.
The dialog must show, for one packet: the framing fields (airframe, slot,
direction, addressing, hop path, channel hash/name, RSSI/SNR, timestamps), the
**decoded application content** (Meshtastic portnum + decoded text, MeshCore
`GRP_TXT`/`ADM_TXT`/advert with name), the protobuf structure for
Meshtastic `PORT_DEBUG`/unknown ports rather than raw bytes where a schema
exists, and the raw frame hex as the last section. It must link from the
neighbour rows (task 4) and it must never claim a decode the daemon did not
perform: an encrypted row says which hashes were tried (fact: `tried_default`).

**Landed**, as `viewer.rs` (`view(&SnoopEntry, plain)`) behind
`GET /api/snoop/packet/<seq>` — a reader of the same ring as `/api/snoop`, never of
the radio, and it **never decrypts**: it renders what the scan loop already put on
the row, so the keys stay the loop's. The reply is the snoop row verbatim plus one
`view` object (`summary`, `reason`, `address`, `port`, `content`, `path` +
`path_note`, `structure`, `caveats`), and there is no `readable` boolean for a page
to guess at — `reason` is present exactly when nothing opened the frame, and it
names what was tried (`tried_default` decides *"the default key didn't open it
either"* from *"no channel row covers hash 0x…"*, which are different facts). An
evicted cursor is a `404 aged_out` that names the oldest row still held.

The offline suite pins both airframes and both outcomes: text, a position, a
nodeinfo, a `Routing` **ack** (an empty `Routing` *is* firmware's success answer), a
`RouteDiscovery` with its route, an advert, a resolved flood path, a MAC-failed
frame, an undecodable payload and a MeshCore frame no key opens. `PORT_NUM_ENUMS`
became `rustmesh-meshtastic/src/ports.rs`, cited line by line to `PortNum.proto` and
`Telemetry.proto`, with `AdminMessage`'s 100+ variant list deliberately **not**
transcribed: an unknown enum value answers `"unknown"` and an unknown port stays
`"port 67"`, which is the difference between a viewer and a guesser.

## 4 — Neighbour detail pages

Click a neighbour → detail view: identity (node id, name + which packet it came
from, hops seen, relay bytes seen on its frames), hear history (first/last
heard, count direct vs relayed, RSSI/SNR last and best), and two links into the
3b viewer: the packet its name came from (the nodeinfo/advert) and the last
packet it was heard in. Both links need the packet to still be in the ring —
when it has aged out, the page says so instead of pointing at nothing.

**Landed** as a dialog rather than a page: `PacketViewerDialog`, opened from a
`/nodes` row, a `/snoop` row and a `/map` marker alike, so *heard it → who is it →
what was in the frame* is one click path from every surface that shows a node. The
row itself is the identity half (node id, name with its `name_source`, hops, the
relay bytes its frames carried, the hear split, RSSI/SNR last and best), and the two
links are `last_packet` and `name_packet` — plus `pos_packet` on a node that has
ever stated a position. A cursor the daemon answered `null` for renders as **no
button**, because the daemon said it no longer holds that frame; a click that would
have hit a `404` is a bug the page is not allowed to have.

## 5 — Map tab: a map, not a plot

The operator asked, explicitly, for "a real map, pan/zoom, OSM tiles, click a node →
its details", and not for a hand-rolled scatter plot. That is what `/map` is:
**Leaflet 1.9.4** over **OpenStreetMap**'s raster tiles, `circleMarker` per placed
node, click → the same node panel `/nodes` shows → the packet viewer.

- **The one external dependency in the whole dashboard is one line of CSP.**
  `script-src 'self'` still holds; `img-src` names exactly
  `https://tile.openstreetmap.org`, and `docs/osm-tile-usage.md` records the
  attribution and the tile-usage terms the page repeats in its own footer. It is
  Leaflet and not a charting library because Leaflet draws markers in **SVG** by
  default, which is what the design rules allow, and it asks for no images to do it.
- **Tiles are a toggle** (`rustrepeater.map.tiles`), because a host with no route to
  the internet should still get its neighbours: off, the markers sit on a plain
  grid; asked for and not delivered, the page says *the tiles did not load* and
  keeps the markers, rather than rendering an empty box that reads as "no nodes".
- **A node with no position is listed, never plotted**, with `pos_via` saying how a
  position would have arrived. Firmware's all-zero `Position` means "no fix", so a
  dot at `0, 0` would be a statement about a node that said nothing — and the
  daemon refuses out-of-range coordinates and null island at the boundary where it
  converts each airframe's units, so the page cannot be talked into it.
- **A position is a claim** (fact 19): every marker says *stated*, names the message
  it arrived in and prints when **we** heard it, which is not the sender's fix time.
- **The view belongs to the operator**: the map fits itself to the first answer that
  has points and then leaves the viewport alone — a map that recentres on every 5 s
  poll cannot be looked at — with `Fit to nodes` for when it is wanted.

**Landed and graded**: the route is in the client router and in
`web/assets.rs`'s fall-through list, the CSP test asserts the tile host is the only
foreign origin, `tsc -b` and `vite build` are clean, and the live panel plotted the
`POSITION_APP` node above at 40.815821, −74.475110 with its panel opening on the
frame that carried it. What has *not* been done is a human-eyed round trip: the
browser tool on this host is unpaired, so the tiles, the pan/zoom feel and the
marker click are verified as far as the served HTML, the CSP and the API go — the
operator's eyes are the last check.

## API contract for tasks 1–4 (agreed here so backend and UI cannot drift)

> **As shipped (2026-11-29), this sketch is superseded by `docs/web-api.md`** —
> which is the reference, with `openapi.json` machine-checked against `web::ROUTES`.
> Three differences from what was agreed here: there is **no**
> `GET /api/neighbours/node/<node>` (§5 of `INTEGRATE-neighbours.md` says why);
> `GET /api/snoop/packet/<seq>` answers the snoop row verbatim plus one `view`
> object rather than `SnoopDetail` with `raw_hex`/`plain_hex`, because the row
> already carries the frame as heard and a page given `plain_hex` will render bytes
> where it should render meaning; and `/api/noise` kept every block and every
> `source`/`basis`/`caveats` from here and gained `thermal_floor_dbm`/`margin_db`
> (both labelled arithmetic). Everything else below is what shipped, field names
> included.

Read surfaces are all readers of `server::Shared`, all under the existing bearer
gate, all `{ ok, data }` envelopes. Names are the operator's spelling; a value the
daemon did not measure stays absent (`null` + `skip_serializing_if`), never 0.

- `GET /api/nodes[?direct_only=1]` — **extend the existing route, do not add a
  second one** (`/nodes` in the SPA is this page) — `neighbours[]` rows:
  `node` (hex id), `name?`, `short_name?`, `protocol`, `hops?` (relays on the last
  frame, `null` = unknown), `direct_seen` (last zero-relay hear, 0 = never),
  `heard` (total), `first_seen`, `last_seen`, `rssi?`, `snr?`, `best_snr?`,
  `last_seq?` (snoop cursor of the last packet heard from this node) and
  `name_seq?` (the cursor of the nodeinfo/advert the name came from) — those two
  are what make the viewer links in task 4 real instead of decorative;
  plus `relays[]`: one row per observed relay byte — `byte` (hex), `protocol`,
  `heard`, `first_seen`, `last_seen`, `hops_positions[]`, and `candidates[]` of
  `{node, name}` whose id ends with that byte **and** whose name we collected.
  `direct_only` filters `neighbours` on `hops == 0` and says so in the row count.
- `GET /api/neighbours/node/<node>` → the one row, same field names, so a detail
  page does not need a second shape.
- `GET /api/snoop/packet/<seq>` → `SnoopDetail`: every field of the snoop row at
  the same level, plus `raw_hex` (the ciphertext as heard) and `plain_hex` (what a
  channel key opened it to). 404 `{ error: "aged_out" }` when the ring evicted it.
  A row with no `plain_hex` has no decode to show — the dialog says so.
- `GET /api/noise` → the channel-condition read, one row per slot. Every block
  carries its own `source`/`basis` and its own `caveats`, because the three
  numbers are measured differently and two of them are bounded by our own scan
  cycle. Shape:

  ```json
  {"ok": true, "data": {
    "now": 1795982000, "window_s": 300, "scan_mode": "dwell",
    "slots": [{
      "slot": "meshcore-us", "protocol": "meshcore", "freq_hz": 910525000,
      "noise": {
        "source": "rssi_inst" | "heard_frames" | "unavailable",
        "now_dbm": -95, "floor_dbm": -98, "min_dbm": -104, "max_dbm": -88,
        "samples": 412, "last_sample_epoch": 1795981990,
        "hist": [{"dbm": -104, "n": 3}],
        "caveats": ["…"]
      },
      "cadence": {
        "frames": 41, "last_gap_ms": 8421, "median_gap_ms": 8500,
        "mean_gap_ms": 9100, "max_gap_ms": 41000,
        "gap_hist": [{"bucket": "1-2 s", "n": 4}],
        "caveats": ["gaps are measured only while this slot was listening"]
      },
      "usage": {
        "basis": "heard_frames" | "cad", "busy_pct": 4.2,
        "occupied_ms": 12600, "listened_ms": 300000,
        "cad_probes": 5500, "cad_busy": 12,
        "caveats": ["a dwell scan hears a fraction of the air: busy_pct is a lower bound"]
      }
    }]
  }}
  ```

  `now_dbm` is only present for `source: "rssi_inst"` (an instantaneous read has
  a "now"; a distribution does not). `cad_probes`/`cad_busy` only in CAD mode.
  `/api/metrics` gains the matching per-slot series so `/metrics` can graph the
  floor, the cadence and the usage rather than only packet RSSI.
- `POST /api/send` gains an optional `channel` = the channel **name** (never a
  key). Unknown name → 400 that lists the names the daemon has for that protocol.
  The picker reads `effective.channels` from `GET /api/config/effective` (name,
  hash, `key.ok`, `is_tx_default`) and must not offer a row with no key.

## Also open, from the same round

- **MQTT broker credentials — still the operator's answer, not ours.** The
  broker the operator names resolves to an address on the **same LAN as the
  bench**, not a public host. Probed three times, deliberately not more (a
  hammering client is how you get yourself banned), and the answer is not an
  auth rejection:

  | probe | result |
  |---|---|
  | TCP `:1883`, no bytes sent | stays open, says nothing for 6 s |
  | MQTT CONNECT on `:1883`, anonymous | **closed after our first byte, 0 bytes back** |
  | MQTT CONNECT on `:1883`, `meshdev`/`large4cats` (firmware's own `default_mqtt_password`, `Default.h:79`) | same — no CONNACK at all |
  | HTTP `GET /` on `:1883` | same close, so it is not an HTTP port answering oddly |
  | TLS `:8883` | **TLS 1.3 handshake succeeds** — cert on the operator's own private CA — then the same close with no CONNACK |
  | TLS on `:1883` | `UNEXPECTED_EOF_WHILE_READING`: no TLS there |

  A broker that dislikes a client answers with a **CONNACK** (05 for
  not-authorised); something that dislikes the *client reaching it at all* closes
  the socket after the first byte, which is what every probe here got. So the
  symptom is "our traffic is not admitted", before credentials are even examined —
  an L7 filter, a listen-ACL, or a broker that only accepts TLS sessions and closes
  plaintext ones after reading enough to tell. The second half is ours: **this build
  has no TLS**, and refuses an `mqtts://` URL rather than silently downgrading it
  (`docs/mqtt.md`), so a TLS-only listener needs `stunnel` (or a plaintext listener
  on the broker) in front of it. What would let this go live is a
  username/password for a listener that answers CONNACK, and the URL is then
  `url = "mqtt://host:1883"` with `password_env` naming an environment variable —
  the password never goes in the file, and no endpoint can read it back.

  Everything around the connection is merged and graded: the uplink framing itself
  (firmware `ServiceEnvelope` as the default `encoding`, with the `json`/`firmware`
  switch, graded by `tools/mqtt-envelope-oracle/` against the python codec's own
  decode of a recorded capture), `POST /api/config/mqtt` with a read side that cannot
  leak a credential, and the transport and lifecycle behaviour against
  `mosquitto 2.0.22` on `127.0.0.1:18841` — retained `status` plus the Last Will, the
  good-bye published *before* DISCONNECT (fact 40), SIGTERM parking the cooperative
  stop (fact 41), and `GET /api/status`'s `mqtt` block separating "no `[mqtt]` table"
  from "the broker is refusing us" (fact 42), which is the exact row this host would
  show if `[mqtt]` were pointed at `<broker-ip>:1883` today. `tools/mqtt-smoke/run.sh`
  grades all of it in one run once a broker answers.
- **Container image**: `Dockerfile`, `docker-compose.yml` and the
  one-node-USB README are written but the image has still never been built —
  this host's docker daemon needs root/docker group.
- **Docker USB grant**: one `/dev/bus/usb/<bus>/<addr>` node, chosen by a udev
  rule (`99-meshtoad.rules`), not `--privileged` and not the whole `c 189:*`
  char-device class.

## 2026-11-29 review round 2 — snoop typing, TX default channel, UI help

| # | Ask | Status |
|---|---|---|
| 1 | Snoop filter by packet type (e.g. text only) and show the packet type | done — `kind` is the semantic bucket (`text`, `position`, `nodeinfo`, `telemetry`, …), `packet` carries firmware's exact label, and `/api/snoop?kind=` filters on the former while `?packet=` matches the exact label |
| 2 | Snoop must not show binary junk; open rows must agree with what they say | done — Meshtastic decoding no longer labels every port `text` or stores `from_utf8_lossy` payloads as text; non-text ports get a one-line `preview` (coordinates, a node name, or an explicit "payload not decoded") |
| 3 | Air activity layout has an indent before slot names | done — the noise-brief `<ul>` resets its UA padding; rows start on the card edge |
| 4 | Help copy is too much everywhere | done — page-head descriptions live behind a native `?`/`<details>`; the longest static notices moved into it, and the overview's air-activity/noise briefs keep only a `?` |
| 5 | No way to send Meshtastic to the default channel | done — `/tx` offers the built-in `LongFast` row (PSK #1, hash `0x08`), `POST /api/send` accepts `channel:"LongFast"`, and it is armed only while `[relay] default_channel` is on and the file's own `[channel]` is not already that channel |

## 2026-12-01 round — survey scanner and the restart button

| # | Ask | Status |
|---|---|---|
| 1 | A scanner that sweeps whatever the LoRa radio supports (frequencies, spread factors, …), to find what is out there | **landed and graded on air (fact 44)** — `rspike --scan-probe` measured the physics first: cross-combo CAD is blind at every shape tested, detPeak sf+16 cuts false alarms at center but the probe's off-center phases ran sf+13 and saw the ±125 kHz air at a 21% hit rate, so the survey probes at **sf+13** with baseline rows pricing the floor. `[survey]` config + `/api/scan` + a `/scan` dashboard page landed; the engine walks the grid (every-cycle energy map, fine lattice at **bw/8** steps — the demod skirt is measured (`--demod-skirt`): ±BW/8 demodulates fully, ±BW/4 is asymmetric (only the −side sometimes completes, an AFC pull), per-row persistence across restarts, sync rotation gated on no-frame-artifacts arms) and is sim-green; the 900 s on-air trial detected the live MT air at its own grid point and decoded one of its frames (`906875000/11/250/meshtastic: 7 visits, 2 hits, 1 decoded`) while the ±125 kHz rows got hits with zero decodes — detection reaches ±BW/2, demodulation needs ±BW/8, and `step_khz` is the operator's lever |
| 2 | A restart button on the slots page, instead of just "restart required" | **done and verified end to end on a sim run** — `POST /api/restart` parks like shutdown; the loop exits cooperatively (state flush + MQTT goodbye) and the process re-execs itself with the same argv in the same PID (806959 before and after, state written then restored, socket rebound); `rmesh ctl restart` sends it; `/slots` has the button that polls `matches_running` until it flips true. A `[[radios]]` fabric run refuses it at loop-top with the message naming why (verified: parked, refused, daemon stayed alive) |

## 2026-12-02 round — starting a scan from the dashboard

| # | Ask | Status |
|---|---|---|
| 1 | "Can't the scan start from the GUI? I would like to start the scan from the GUI, which would stop the repeater for the duration of the scan." | **done and verified end to end on a sim run** — `POST /api/scan/start` parks a mode switch (`server::dispatch("scan")`, so `rmesh ctl scan-start` is the same request) and the scan loop's last act execs `survey <file> --seconds <window> --resume <mode>` **in the same PID**, after the cooperative exit (state flush + retained `reason:"clean"` before DISCONNECT — fact 40's ordering). Measured on `backend = "sim"`: `run` → start → `mode:"survey"`, `phase:"scanning"`, `until` set, `POST /api/send` `409 code=survey`, double start `409 scanning`; a 1-minute window closed itself and the log came back with the relay banner and `mode:"run"`; `POST /api/scan/stop` from a 10-minute window returned to `run` in ~5 s. A file with no `[survey]` is handled the way `/slots` handles a plan: the route writes the default grid through `config_api::write_toml` (`.bak` at `0600`, `moved`/`written`/`diff` in the answer) — **only the keys the request named**, so `{}` against a file that already walks a grid writes nothing. The page's Start/Stop lives in a card above the table, holds its pending state until `mode` moves *away from the mode the request was made in* (the view lags a dwell — clearing on the awaited mode was the first version and it dropped the message early), and counts the window down from the daemon's `until`. A signal still **ends** the process rather than resuming: `docker stop` on a scanning run must not leave a repeater the supervisor asked to kill. |

## UI audit round — 2026-12-03 (operator-driven)

The operator read the whole dashboard and named the defects. Each ask and where it
landed; the design rule every item obeys is unchanged — *the page may only claim
what the daemon told it*, and a control is the daemon's parked request, never the
page's own action.

| Ask | Landing |
|---|---|
| "Scheduled identity" is a bad name | overview row renamed **Configured identity**; the card's open paragraph became one line + a `?` disclosure |
| tile sizes/placement inconsistent, overlapping on Transmit | `.stat-grid` moved to the app's one 240 px rail; `.two-col` gets `align-items:start`; `/tx` rebuilt as one card (form) + one run strip — the 554 px right column with the shutdown card is gone |
| excessively long help, collapse it | every page head keeps `PageTitle`'s single `?`; `/nodes`, `/channels`, `/snoop`, `/metrics`, `/map` paragraphs collapsed into `<details class="help-note">` |
| RX-only mode | `POST /api/mode {target:"monitor"\|"run"}` parks `restart::Target::Mode`; `run_mode` on the config views states what *this run* is |
| first-run experience | `FirstRun.tsx`: three-step card on the overview (channel key → scan plan → not RX-only) read from `/api/config/effective`; gone once all three are true. The gate no longer blocks a daemon that configures no credential (`effective.authenticated === false`) |
| shutdown belongs in the sidebar | `RunControls` in the sidebar: mode badge, **Go RX only / Start relaying**, `Stop daemon…` with a confirm step. Removed from `/tx` |
| map panel cramped, labels wordy | `/map` panel re-shaped: short keys (`Position heard`, `Carried by`, `Last level`), stacked facts, prose moved into one disclosure |
| metrics too busy | charts deduplicated, captions one line, caveats collapsed, summary tiles cut from six to four |
| scan should help find presets in use | `GET /api/scan` gains `presets[]`: every firmware/MeshCore preset joined to the survey rows, with `verdict` (`heard`/`detected`/`quiet`/`unsampled`) and the join rule in `presets_note` |
| "Stop scan" was a checkmark-looking glyph | Scan page rewritten: plain **Look for airs for N min** / **Stop and resume relaying**, airs-found tile rows with **Use in a slot** (writes `rustrepeater.slots.prefill`, cleared by `/slots`) |

**A bug this round exposed, fixed with it:** `web/config_api.rs::summary()` hardcoded
`"monitor_only": false`, so every config view claimed "relay run" in monitor mode —
the one mode the operator is being asked to trust. It is now derived from `Shared`,
beside the new `run_mode`.

## Overview / disclosure pass — 2026-12-03 (after the round above)

Four operator-read defects, all in the same card and the same control vocabulary:

| Ask | Landing |
|---|---|
| live-activity card split by whitespace | one strip: lamps, then the page's counts, then the trail, then the stream badge. The counted band that used to sit under the lamps is gone |
| help glyphs "floating" | every card-level disclosure is a **word** (`About this card`, `About these numbers`, `How this works`) in a bordered 32 px row with a `+`/`−` marker — the bare `?` that sat on its own line under a value is not used anywhere any more; the page head keeps a disc but adds the word `Help` beside it |
| noise lines unreadable | the brief is a six-column table (`Slot · Floor · Gap · Frames · Use · Floor spread`) with `table-layout: fixed`, a numeric column flush right, and the spark filling its cell — the four-fact run-on sentence was what made the card feel like loose whitespace |
| "Full panel" wording | the footer link is **See more →** and `About these numbers` folded into the card's one disclosure |
| "admin password in this tab" | the sidebar footer no longer restates the credential kind (kind is in the gate and the footer's own *Logout*); `held:` in the gate says **admin password** without the tab clause |

Two content fixes the pass found, not cosmetic: the published-default-keys table
rendered both "what it can open" descriptions **in uppercase** (the sentence was
inside `.hist-label`, which uppercases and letter-spaces — a paragraph in a label's
face), and `/tx`'s `Signs with` caption was `justify-content: space-between`, which
put the hash a full card's width from the label that owns it.

Verification: `tsc -b && vite build`, `cargo build -p rr-daemon --release`,
`cargo clippy --workspace` clean, and every route captured in a real browser over
CDP at 1440 px (`captureScreenshot`, not `--screenshot`, which races hydration and
photographs a blank page).

## Dashboard truth and copy — 2026-12-03 (after the UI pass)

| Ask | Landing |
|---|---|
| Sidebar showed "Asking the daemon what it is doing…" and refused every mode button, on a run that was relaying | `status` never carried a *mode*: `RunControls` read `live.monitor`, got `undefined`, fell back to `null`. The socket's `status` now publishes **`mode`** (`server::mode_name()`: `run`/`monitor`/`survey`), `api.ts` types it as `RunMode`, and the sidebar reads that one field — the flags stay as the fallback for a daemon older than it |
| `[nodeinfo]` refused with "no `[channel]` is configured … no key for its payload" although LongFast was armed | the refusal was wrong twice: a file with no `[channel]` is legal while `[relay] default_channel` arms firmware's own LongFast (the default), and its wording implied the broadcast could not be encrypted. `validate` now refuses only when *no* channel exists at all, names both fixes in words, and the test that pinned the old rule became two: refuse-with-flag-off, accept-with-flag-on |
| `[nodeinfo]` derived its channel hash a second time, from `cfg.channel` directly | it goes through `engine::mt_egress` — the same resolver a socket send uses — so an advert can never leave under a channel a send would refuse, and `channel_name`/`channel_hash` are the frame's own |
| Configured identity was "too wordy again" | intro cut from four clauses to one sentence (`The name this radio broadcasts, and when it says it next`); "Enabled in the config, the engine armed no scheduler…" → "On in the file. Not armed on this run."; the outcome notice no longer recites `restart_required` |
| Transport jargon in cards | "MeshCore sends no separate key field: the node id is the public key's leading bytes and the key travels inside every advert" → **"carried by the id above"**; "published in the `User`" → `· role 0`; "older daemon" / "not reported by this run" / "serves no identity block" → "not known yet"; `/channels` and `/config` copy states the fact (*takes effect at the next restart*) instead of the field name `restart_required` |

Verified: `cargo test -p rr-daemon` **505 passed**, `cargo clippy --workspace` clean,
`tsc -b && vite build` green, the new strings present in the shipped bundle and the old
jargon gone (`no separate key field` absent), and `GET /api/status` on the live hardware
run answers `{"mode":"run","monitor":false,"survey":false}` beside real decoded LongFast
frames (`dec portnum=70 route via …`, `GEM EDC 6`).

## Message-bus copy and the theme split — 2026-12-06

The operator's two asks this round, and what each one had to respect.

| Ask | Landing |
|---|---|
| **The message-bus section is too wordy — and "slop", not "slot"** | Every sentence in `/config`'s bus card was cut to the fact it carried: the live strip no longer explains itself (`one publisher` / `no bus` / `not connected` and one short note), a session the file does not configure now shows **only** its badge and its note instead of `no broker` + `no client id` + `qos 0` + `0 written` (four ways of saying nothing), every field hint is <= 6 words ("seconds", "0 = off", "no password in the URL", "blank = derived"), the write outcome is one clause (`[mqtt] written.` / `restart_required — the running bus keeps publishing.`), and `About this card` is two sentences instead of two paragraphs. The `POST /api/config/mqtt` route line is gone (the API reference keeps it) and `mqtt-route` with it. The daemon's own `bus_view_off` sentences were also shortened (`[mqtt] absent or enabled = false`, `[mqtt] enabled, no broker url to publish to`), with the test that pinned the old wording updated to match. |
| **A light mode plus an automatic one (dark/light by the browser's own preference)** | `ui/src/styles.css` is now two palettes over one token contract (`:root` dark, `[data-theme="light"]`), with the derived roles a literal audit found missing as real tokens (`--well`, `--sidebar-bg`, `--hover`, `--chrome-bg[-2]`, `--scrim [-soft]`, `--accent-*`, `--on-accent`, `--ok-ink`/`--warn-ink`/`--err-ink` + dims, `--log-ink`, `--diff-*-ink`, `--blue-*`, `--violet-*`, `--map-mt`/`--map-mc`, `--shadow-up`, and a `--line` alias the tree referenced but never defined). Every page sheet was migrated onto those tokens and `npm run check:tokens` fails on a raw hex outside the palette block. Three-way control: **Auto / Dark / Light** per browser, `rustrepeater.theme` in `localStorage`, sidebar foot + More sheet; `public/theme-init.js` sets `data-theme` before first paint (blocking `<head>` script, `script-src 'self'` needs no allowance for a file), `src/theme.ts` owns every change after load incl. `color-scheme` and the `theme-color` bar. The AA sweep over all eleven routes (every text node vs. its nearest opaque background, both themes) moved `--teal`/`--amber` darker to clear 4.5:1 on the tinted cards — and in the **dark** palette raised `--muted`/`--dim` from 5.3/3.2:1 to 6.6/4.8:1 on `--surface-2` (6.2 on `--bg`), because the dimmest chrome labels were below AA and a literal audit did not catch it. |

Verified: `cargo test --workspace` 495 in `rr-daemon` + the rest green, `cargo clippy
--workspace` clean, `npm run build` green, `npm run check:tokens` green (and red on a
planted hex), the live hardware run restarted on the new binary, and CDP screenshots of
`/`, `/events`, `/snoop`, `/scan`, `/metrics`, `/nodes`, `/map`, `/tx`, `/slots`,
`/channels`, `/config` in both themes (1440x900 and 390x844, sheet open). Auto was
verified both ways: with the OS media override set to dark the page resolved `dark`;
switching the emulated OS to light flipped the open page without a reload and the
picker still reported `Auto` pressed.

---

# Round of 2026-12-05 — on-demand advert, advert times, fixed position

## Status

| # | Ask | Status |
|---|---|---|
| 1 | On-demand "send advert" from Overview | **done** — `POST /api/advert` parks a request (`protocol: "meshcore" \| "meshtastic" \| "both"`), each identity half on `/` has a **Send now** button, and `rmesh ctl advert --protocol …` does it from the shell |
| 2 | Overview: when the last advert went out, and when the next is due | **done** — `IdentitySide.last_epoch` beside `next_epoch`; each half prints `last sent 12 s ago` / `next in 3 h 59 min`, and `sent N this run` remains the run's own counter |
| 3 | Fixed position: configure lat/lon/alt, publish it | **done** — `[position]` table, `POST /api/config/position` (preview/rewrite, `.bak`, `restart_required`), and a **Fixed position** card on `/` |

### What the two airframes actually carry

- **Meshtastic**: a separate signed `POSITION_APP` (port 3) frame, fresh packet id
  every send. Firmware's own cadence applies — 3600 s client / 12 h router — and a
  *stationary* position is raised to `default_position_stationary_broadcast_secs`
  (21 960 s = 6 h + one dedup tick), which this daemon applies as
  `FixedPosition::effective_interval_s` instead of refusing the file's smaller number.
- **MeshCore**: there is no position packet. The pair travels *inside* the signed
  advert's `app_data` (`createSelfAdvert(name, lat, lon)`), deg×1e6, **no altitude
  field** — stated in the API note rather than invented.
- A publicly-decryptable channel caps precision at 15 bits
  (`MAX_POSITION_PRECISION_PUBLIC_KEY`), applied per channel, not to the run.

### Two bugs the verification found (both fixed)

1. A successful position transmit never wrote `run.pos_state`, so `flush_state`
   persisted `sent: 0` and the *same* packet id survived — a peer dedups ids, so a
   restart would have re-sent an id it had already dropped. Same class as the
   `[mc_advertise]` omission behind fact 38; the on-demand advert hook had the mirror
   bug (it pushed an identity row with no position).
2. The boot push ran `push_identity(…, position: None)`, so the card only appeared
   after the first frame a run happened to send — a table that is on for the first
   30 s reads as "not configured". The boot push is now `push_identity_with`, and the
   position-less `push_identity` was deleted rather than left as a trap.

### A third gap, found by restarting the bench

`last sent` answered an em dash for the whole interval after a restart, because the
send stamp lived only in memory. On a 6.1 h position and a 12 h nodeinfo that is most
of a run's visible life, so the stamp is now **persisted** (`NodeInfoState::last_epoch`
/ `PositionState::last_epoch`; the advert already had `last_ts`) and restored through
`Restored::from_state`. Deliberately *not* inferred from `next_epoch − interval`: a
failed transmit also advances the interval, so that arithmetic would report an attempt
as a send. The on-demand advert hook had the same omission the scheduled branch was
fixed for — `note_sent()` then forgetting `last_epoch` — so the branch that moved
`sent: 0 → 1` still wrote `"last_epoch": null`. `docs/TODO.md`'s own bench showed it:
`sent 6` with `last: null` in one payload.

Regression test: `a_position_that_went_out_keeps_its_stamp_in_the_state_file` runs a
sim board, waits for the frame on the medium, flushes, and reads the JSON back —
it fails with `{"sent":1,…,"last_epoch":null}` if the one line is removed (verified by
removing it), which is the whole point: the earlier tests graded the log, and the log
was always right.

Also fixed in the same pass: `survey_restore` loaded the advert and nodeinfo books but
not `pos_state`, so a survey run flushed `position: null` over a record it had just
read — a dropped packet id that peer dedup then silences.

### Graded on

- `cargo test --workspace`: 496 daemon + 87 meshtastic + 47 meshcore, all green;
  `cargo clippy --workspace` warning-free.
- Live sim (`/tmp/pos/bench.toml`): advert at t=0.0 s, 125 B signed position frame at
  t=1.93 s, both `mode=0x20 irq=0x0001` — a real burst, not an airtime guess. A peer
  on the medium decrypts the frame and reads the pair back. Meshtastic stores
  deg×1e-7 in the int32 (`lat_i`), so 48.8584° is `488584000` there and
  `48858400` at MeshCore's deg×1e6 — the two scales are why the API answers `lat`
  in degrees beside both integers.
- Browser (CDP, real click): **Send now** → `sent 1 → 2`, `last sent 12 s ago`, a real
  burst in the daemon log; five refusals (half a pair, `0,0`, out-of-range, precision
  33, interval 0) each leave the file byte-identical, and `disable`/`enable` write one
  hunk apiece with the coordinates preserved.

## 2026-12-11 — four yayrf reliability gaps (subagent round)

Requested by the operator after the MeshCore "secondary air" diagnosis: port
the four levers `yaymesh-firmware`/`yayrf` has that this daemon does not.
Source of truth is `~/Projects/yaymesh-firmware` at `e359a11`.
Each gap is implemented in an isolated worktree by one subagent
(`litellm/llm3/fastasfuck-qwen4-35b-a3b`), then merged here.

| # | Task | Worktree | Status |
|---|---|---|---|
| 0 | Set up four isolated git worktrees + task register | — | **done** 2026-12-11 |
| 1 | Wake-slot / idle-probe mode: `[relay] wake_slot` + `wake_probe_ms` / `wake_timeout_s` / `wake_active_ms`; one air received continuously, the other CAD-probed | `gap-wake` | **running** |
| 2 | Adaptive CAD detection peak: per-slot `peak_adj` (`0..=8`) raised on >5 % false hits per 10 s window, stepped down after 6 windows <1 %; feed `detPeak = sf + 13 + peak_adj` | `gap-peak` | **running** |
| 3 | False-alarm accounting: per-slot `false_hits` / `false_pre` / `late` + `peak_adj` in `ScanStat`, `/api/noise`, `/api/status`, and the dashboard | `gap-false` | **running** |
| 4 | Relay retries / overhear: echo-window retry (`retry` modes `off`/`keymind`/`heard`/`backbone`/`auto`) and `retry.overhear` stand-ins for MeshCore directed packets | `gap-retry` | **running** |
| 5 | Merge the four branches, resolve conflicts, `cargo fmt` + `cargo clippy --workspace` + `cargo test --workspace` + UI build | — | **pending** |
| 6 | Cross-build `linux/arm64`, transfer to <bench-host>, load, retag, recreate container without building there | — | **pending** |
| 7 | Verify live: banner, `/api/config`, `/api/status`, relay counters; MeshCore on-air relay needs an operator send | — | **pending** |
| 8 | Update AGENTS.md / PLAN.md / docs and push the commits | — | **pending** |

**Design rules this round must respect**

- The scan loop owns the radio; every new knob is read from config on the
  loop's own thread. No HTTP route may touch the chip.
- A value the daemon did not measure stays absent (`null`), never `0`.
- A new relay/detection number that changes air behaviour is opt-in; the
  committed examples keep working unchanged.
- `yayrf` shape is the starting point, but the CH341/TCXO cost model is ours
  (`cad::VISIT_FIXED_MS`, fact 35) — do not copy their nRF52 constants blindly.
- A wake slot must not be added to a one-slot plan; validate it against the
  scan plan and refuse a name that does not exist.

## Dashboard round — 2026-12-11 (five operator asks)

Asked after the reliability round was deployed to the bench: two of the five
were the same complaint ("quick and simple confirmations, not wordy") in new
clothes, and one turned out to be a server bug wearing a UI costume. Each item
was built in a subagent round and merged here after review.

| # | Ask | Status |
|---|---|---|
| 1 | "I select MeshCore and I see Meshtastic" | **fixed server-side** — `GET /api/nodes`' `relays[]` ignored `?protocol=` while `nodes[]`, `/api/snoop` and the snoop stream honoured it, so the relay table printed every Meshtastic relay byte under one MeshCore node. `Airframe::matches_protocol` narrows it (a relay row carries the protocol as a **string**, not a node), the note names the protocol it counted, and `by_airframe` stays the whole-table split on purpose. The UI copy only ever names the protocol; it claims no filter it did not ask for. Pinned by `nodes_filters_by_airframe_and_breaks_the_table_down` and graded in a browser with three seeded neighbours and three relay bytes (3 rows → 1 MeshCore with its candidate → 2 Meshtastic → 3) |
| 2 | Rename "Airframe" → "Mesh protocol" | **done as copy, not vocabulary** — pages print *Mesh protocol* (field label), *Protocol* (table header / compact fact key) and *protocol* in prose; `AirframeRule`, the `airframe` JSON fields, the CSS classes and `rustrepeater.nodes.airframe` stay, because renaming a `localStorage` key resets every browser's saved view. Daemon strings printed **verbatim** moved with it (the sync-word refusal, `mqtt::start`'s no-slot note, the channels route's refusal), and the two `slots_api/tests.rs` assertions that quote them moved too |
| 3 | The mode-switch button is unclear, and it vanishes during a scan | **done** — **Switch to monitor mode** / **Switch to relay mode**, and in a survey the control becomes **Stop scan now** (`POST /api/scan/stop`) instead of disappearing: a control that vanishes answers nothing about the run the reader is looking at |
| 4 | "Move the less-used settings to Advanced" | **done** — `/config` is **Effective plan** (MeshCore relay toggle + `Broadcasts` pointer stay inside it), **Slots**, **Message bus**, **Admin credential** open, and one closed **Advanced — editor, plan detail, sockets**. The page's `Section` returns `null` when closed, so a closed section cannot paint the way a `<details>` does; hit-tested over the rendered DOM |
| 5 | "Set the MQTT broker password from the config screen — the bus refuses to start" | **done, and the refusal had two causes** — (a) the seed named `password_env = "RR_MQTT_PASSWORD"`, compose passed the bare name through, the host exported nothing, so the run had no credential and said so; (b) there was no way to put a password in the file from the browser. `POST /api/config/mqtt` now takes `password` (an empty string **removes** the stored one) and `password_env`, peer-gated by `[web] key_edits` **only when the body carries a secret**, never serves the value (`new_toml`/`diff` answer `password = "[redacted]"`), and a stored password removes a `password_env` naming a variable this daemon never saw. `Mqtt::resolve_password()` now **falls back to the file's password when the named variable is unset** — the variable wins while set, an *empty* one is still a hard refusal. See the round's paragraph in AGENTS.md |

**What the operator has to do** (nothing in code can): on the bench container,
either export `RR_MQTT_PASSWORD` in the checkout's `.env` beside
recreate, or set the password on the config screen — which writes
`[mqtt] password` at `0600` and drops the `password_env` line that was outranking it.

**Graded:** `cargo test --workspace` 885 green (625 in `rr-daemon`), clippy
`-D warnings` clean, `tsc -b` + `check:tokens` clean, `tools/ui-copy-lint.mjs`
at baseline (5 page footers 0, long strings 13), and a CDP pass on a
`backend = "sim"` run for the run card in all three modes, a real
scan start/stop, the `/nodes` and `/snoop` protocol filters' requests, the
closed-Advanced hit test, and a live `POST /api/config/mqtt {"password":…}`
whose response contained no password anywhere.

### Follow-up the same evening — the route existed, the control did not

> "I asked to build something so user can set the mqtt password from UI please,
> just as we can change the password today for the UI. Please fix this."

Item 5 shipped the *endpoint* and a password **input** — and the input belonged to
a form whose **Save button only became live after some other field had moved**. An
operator who typed a password into an untouched panel got a filled field and no
button, which is indistinguishable from "this feature does not exist".

* `ui/src/components/MqttPasswordCard.tsx` — the secret's own card, same shape as
  the admin credential's: summary names the state, badge says which credential the
  file holds, two masked fields + Show + mismatch guard, one write carrying
  `password` and nothing else, `Config updated` / `Config unchanged` with a
  **`Restart daemon`** button (the bus reads the credential at startup, so this one
  cannot be hot-swapped like the admin password can), removal behind
  `Remove the stored password` → `Remove it` / `Keep it`.
* `MqttPanel` keeps **no** password field — only the credential *state* line
  (`the password stored in the file` / `RR_MQTT_PASSWORD while it is set, the file's
  stored password otherwise` / `none, so the broker sees an anonymous connect`),
  which is not a secret and is what tells the operator whether the bus can dial.
  Its `not_loopback` remedy branch left with the field: a body with no secret is
  never gated, and the card prints the daemon's refusal verbatim anyway — that
  sentence already names `ssh -L` and `key_edits`.
* **Rule for the repo:** a secret needs its own button. A row in a grid whose Save
  belongs to other fields is not a control.

The live bench then caught the card's **verb**: the title keyed on
`pwStated || pwEnv`, so this bench's file — `password_env = "RR_MQTT_PASSWORD"`, no
`password`, and that variable never exported into the container — read *"Change the
broker password"* with a placeholder promising to *replace* a value nothing holds.
The summary's note was already honest ("names `RR_MQTT_PASSWORD` and holds no
password"), so the title contradicted its own card. The verb follows the file's own
`password` line now; the badge (`env var` / `password set` / `env + file` / `no
password`) carries where a credential would come from, which is all the card can
know — it cannot see the daemon's environment. The placeholder says `store one here`
while nothing is stored, and the removal control is not offered then.

**Graded** over CDP on a `backend = "sim"` run against mosquitto 2.0.22 with
`allow_anonymous false`: password-only write → `Config updated`, file gains
`password` and loses the dead `password_env`, both sessions `publishing` after the
card's restart, and the typed value in no response and nowhere in the DOM; mismatch
disables Save; re-typing the same value answers `Config unchanged` and offers no
restart; `Keep it` writes nothing; removing it leaves the bus honestly reporting
`broker refused the connection: credentials are valid but not allowed to connect`
until it is typed back. No horizontal overflow at 360 px. Copy-lint improved to
**footers 0, long strings 11**.

## Relay-policy gaps accepted at the 2026-12-11 meshmonitor audit — deferred, not scheduled

The operator asked to keep these **on the record** after the meshmonitor/MQTT
investigation. The relay copy itself is conformant (`same to/from/id`,
`hop_limit − 1` on the TX copy, `hop_start` untouched, `relay_node` = our low
byte, `next_hop = 0` on the flood path, ciphertext verbatim, firmware's
eligibility set), and the meshmonitor split was the uplink channel identity now fixed
in `presets::channel_name_for_hash`. The items below are **firmware features this
daemon does not implement**, not malformed frames; none is known to waste air on
this bench today. They are deliberately outside the current round's scope.

| # | Gap | Firmware reference | Observable effect today | Effort | Trigger / priority |
|---|---|---|---|---|---|
| G1 | **No favourite-router hop preservation.** We always decrement `hop_limit`; firmware's first hop always decrements, but a ROUTER / ROUTER_LATE / CLIENT_BASE whose previous relay resolves unambiguously to a favourited router-like node keeps the hop budget. | `Router::shouldDecrementHopLimit` (`Router.cpp:255-298`); `NextHopRouter::perhapsRebroadcast` (`:283-285`) | On a favourite chain we spend one hop firmware would keep, shortening a trace/relay's reach by one hop. | 2–3 h once a favourites store exists | low — needs a favourites config; not needed for this bench |
| G2 | **No directed-unicast next-hop re-resolution or ACK-tracked retransmission.** For `next_hop == our last byte` we relay with `next_hop = 0` (flood); firmware re-resolves a next hop for the destination and starts retransmissions until ACK/heard delivery. | `NextHopRouter::sendWithNextHop` (`NextHopRouter.cpp:116-128`), dispatch (`:293-294`), `getNextHop` (`:315-378`), `doRetransmissions` (`:455-562`) | A directed unicast may take a flood path instead of the sender's requested next hop, and a lost relayed unicast is not retried by us. | ~1 day (needs a next-hop/route table + per-relay state) | medium only if deployments need next-hop routing or reliable relayed DMs; otherwise low |
| G3 | **No `rebroadcast_mode = NONE`.** `isRebroadcaster()` is false for `CLIENT_MUTE` **or** `rebroadcast_mode == NONE`; we only model the role, so `CLIENT_MUTE` is the only “never rebroadcast” spelling and it also keeps relay state. | `FloodingRouter::isRebroadcaster` (`FloodingRouter.cpp:167-171`) | A file cannot express “decode and observe but never repeat” except as `client_mute`; a decodes-but-never-relays switch is missing. | ~2 h (key + validate + role/slot resolver + test) | low — no operator ask yet |
| G4 | **No CLIENT_BASE role or favourited-node dupe rules.** Firmware’s CLIENT_BASE cancels a queued relay on a dupe *unless* the packet is from/to a favourited node, in which case it clamps to the late window. | `FloodingRouter::roleAllowsCancelingDupe` / `perhapsCancelDupe` (`FloodingRouter.cpp:128-146`, `:158-164`) | A client-base-like deployment cannot be expressed, and “keep the pending relay only for favourites” has no input. | ~½ day with a favourites store | low — belongs with G1’s favourites model |
| G5 | **Relay-byte edge `0x00 → 0xFF`.** Firmware’s `getLastByteOfNodeNum` maps a node id whose low byte is `0x00` to `0xFF`; we use plain `id as u8`, so a 0x00 low byte collides with `NO_RELAY_NODE`. The same mapped byte feeds `next_hop == our byte`. | `NodeDB.h:443` (`getLastByteOfNodeNum`); `NextHopRouter.cpp:273` | For ~1/256 node ids our relay copy carries `relay_node = 0` (unattributable) instead of `0xFF`, and a `next_hop` comparison against that node misses. No airtime difference. | ~1 h (one helper in `rustmesh-meshtastic`; use in `queue_mt_relay`, `relay_requested_elsewhere`, nodeinfo/position/`txtest` stamps) | low–medium — correctness edge; our id (`…4e`) is unaffected |
| G6 | **No routing-auth gate on the hop-upgrade path.** Firmware verifies the replacement before deleting the queued copy; we have no PKI/routing-auth cache, so an upgraded copy replaces the relay without a gate. | `FloodingRouter.cpp:78-80` (`passesRoutingAuthGate`), `:74` | A malicious/forged “upgrade” copy can pull a queued relay we would otherwise send. | high (PKI + auth cache) | low — tracked already under `docs/protocol-adherence.md` gap 5 |
| G7 | **No `transport_mechanism` gate on dupe cancellation.** Only a LoRa duplicate proves another station relayed over RF; an MQTT-injected copy must not cancel. | `FloodingRouter.cpp:149-151` | None today — this daemon has no downlink/injection path; if a listener/injector is added, cancel must consult it. | small once such a path exists | low |
| G8 | **No traffic-management / event-mode hop controls.** Optional firmware builds can force `hop_limit = 0` (`exhaustHops`) or shrink `hop_start`/`hop_limit` for event mode to bound airtime. | `NextHopRouter.cpp:277-282` (`exhaustHops`), `:15-26` (`capEventRelayHops`) | None on stock defaults; only nets running those compile-gated options. | small feature if asked | low |
| G9 | **No opaque-relay identity gating.** An undecryptable frame is repeated whenever eligible; firmware’s LOCAL_ONLY / KNOWN_ONLY policies can refuse to relay an opaque packet whose sender/dest is unknown or not local. | `NextHopRouter::relayOpaquePacket` (`NextHopRouter.cpp:34-50`) | We may repeat some opaque traffic a stock LOCAL_ONLY/KNOWN_ONLY node would drop; small airtime on distant unknown senders. | ~½ day (policy input + known-node set) | low–medium; the item closest to “wasting airtime” |

**Where these would land:** G1/G3/G4/G8 touch `rustmesh-meshtastic::role`, `config.rs` (new `[relay]`/role keys) and the `engine.rs` dupe/relay path, with sim tests beside `a_relayed_broadcast_strips_want_ack_and_keeps_the_hop_shape`; G2 wants a new next-hop/routing-table module (and a `[state]` or in-memory route store); G5 is one helper in `rustmesh-meshtastic` used by every stamp/comparison; G6 needs the PKI work already priced in `docs/protocol-adherence.md`; G7 is cheap only if an MQTT/downlink injection path is ever added; G9 needs a known/local policy input (the neighbours store is the natural home).

**Not gaps:** the `want_ack` strip on a relayed broadcast and the channel-name resolution landed 2026-12-11 (`e95d24b`); a relayed broadcast no longer asks for an ACK, and a published-default hearing now names `LongFast`, not `0x08`.

## Two brokers, and a copy sweep — 2026-12-12 (operator round)

Asked: *"separate mqtt broker for meshtastic vs meshcore — url, advanced settings,
password … one field for each protocol, not three. and qos/advanced inside a collapsed
menu. also: remove 'Credential: the password stored in the file — never read back. Set
it in the card above.' snoop: 'Encrypted on channel …'. channels: shorten the RX-only
sentence. and I don't see a way to set the broadcast name — intervals: no need for less
than 3 hours, defaults 12 h. remove 'set by this block', 'a type, not a role'. MeshCore
show the key if available, else remove the row. audit everything and shorten everything:
I prefer words instead of sentences."*

**A broker is a protocol, and the tunables travel with it.** `[mqtt.meshtastic]` and
`[mqtt.meshcore]` each carry `url`, `username`, `password` / `password_env`, `qos`,
`keepalive_s`, `status_interval_s`, `metrics_interval_s` (and their `[.<air>.air]`
sub-table keeps `topic_root` / `client_id`). The top-level `[mqtt]` keys stay honoured
as **defaults both sessions inherit** — the deployed files say `qos = 1` at the table
level, and refusing that would stop a working daemon at startup — but the route refuses
the eight moved keys **by name** and names the object that takes them, so the API has
one spelling and a hand-edit learns where it belongs in the error, not in a warning
nobody reads. `*_for(air)` on `Mqtt` are the only resolvers: `Session::new`, the startup
banner, `bus_view_off` and `bus_effective` all go through them, so a form field and the
socket that gets dialed cannot disagree. Password **shadowing is per chain**: a slice
holding a `password` or `password_env` resolves its own chain alone and the table's
never leaks into it, because a credential typed for broker A must not be offered to B.

**The two brokers are two cards, and each one writes itself.** `/config`'s bus panel is
`Publish to a broker` + `MeshCore plaintext` (both genuinely one decision for two
sessions), then `Defaults both inherit` collapsed with the shared values as chips, then
one `.mqtt-air` section per protocol: its own Broker URL, credential card, tree, live
strip from `/api/status`, and **Advanced** collapsed over the four tunables. There are
exactly two URL inputs on the page and no third "shared" one. `MqttPasswordCard` lost
its Default/Meshtastic/MeshCore target picker — a secret keeps its own card, its own
button and one key per body.

**The cadence menu is not the route.** `interval_min_s` is what the dashboard may offer
(3 h, `BROADCAST_MIN_PICKER_S`); the route still accepts from its own floor, and that
floor is now served as `interval_route_min_s` (60 s / 3600 s / 1 s) so the picker's
typed field validates against **it**. Both numbers matter: the bench advertises every
900 s, and a picker rule that became a validation rule would grey out Write over the
daemon's own working number — the same dead-button failure the operator has now reported
twice. A file faster than the menu is not an error to fix, so the note says
`File says 15 m — faster than this picker.` beside `This run is on 6 h.`

**Names are editable where the schedule is.** `nodeinfo names` and `advert name` are
closed disclosures beside the interval pickers, seeded from the file when they open; a
Meshtastic write posts `{long_name, short_name}`, a MeshCore one posts `{name}`, and
client-side rules mirror the route's (31 / 24 / 4 bytes, MeshCore's banned `[] \ : , ? *`)
so the button explains a refusal before the server answers. MeshCore's Curve25519
`public_key` is now served on both identity halves and prints beside the node id like
Meshtastic's; when a daemon answers none, the row is absent.

**Copy, and the one place a "sentence" was the daemon's.** The RX-only default-key
sentence the operator asked to shorten lives in `config_api::default_channel_view`, not
in the page, so shortening it is a Rust change: Meshtastic `Tried on any hash no row
covers. Receive only.` and MeshCore `One hash. …`. The pair is asserted **together**
because their difference is the fact — one key is tried on any unclaimed hash, the other
answers exactly one. Removed outright: the credential-line under the bus fields,
`set by this block`, ` — a type, not a role`, `carried by the id above`, `blank = the
shared broker`, `the floor this route refuses`, and the page footers. `/snoop` now says
`Encrypted on channel LongFast`. Copy-lint: **footers 0, strings over 25 words 10**
(from 37 at the start of the audit round), and the remaining hits are pre-existing regex
false positives on `=== "meshtastic"` expressions.

**Graded** on a `backend = "sim"` run against a mosquitto that requires credentials, in
Chrome for Testing over CDP: the two cards and their served values, both Advanced
disclosures, `keepalive_s = 40` written into `[mqtt.meshcore]` alone, a Meshtastic broker
password written and **absent** from every response and the DOM, `Restart daemon` offered
after a write, `nodeinfo names` moving both fields and `advert name` moving one (file
verified after each), a preset click writing `interval_s = 21600`, a typed `3600` below
the menu accepted, `closedDetailsPainting: []` over every disclosure, no horizontal
overflow at 360 or 1440 px on `/` `/channels` `/snoop` `/config` `/nodes` `/slots`, and
the shipped bundle carrying the new strings and none of the deleted ones. Rust:
`cargo test --workspace` **901 green**, `cargo clippy --workspace --all-targets
-D warnings` clean.

**Deployed 2026-12-12 12:5xZ** (`rustrepeater:arm64-20261212`, image
`ccdf10d60b4d`, built on this host with `docker build --platform linux/arm64`,
loaded on the bench host, previous `local` retagged `rustrepeater:prev` as the
rollback). The recreated container is `healthy` on `0.0.0.0:8081→8080`, restored
`[state]` (160 seen, 256 neighbours, advert #69), and both identities are
unchanged: the container's own Meshtastic and MeshCore identities, created in its volume.

What the live run proves, none of it read off a test:

* the banner now prints **one line per session** — `mqtt[meshtastic]: publishing
  to <broker-host>:1883 as "rustrepeater-a-mt"` and
  `mqtt[meshcore]: … as "rustrepeater-a-mc"` — and the companion socket answers
  `meshtastic` and `meshcore` rows, each `connected: true`, each its own
  `publishes` (24 and 16 in the first minutes), `qos 1` for both;
* **`identity.meshcore.public_key` starts with the node id** (the deployment's
  own, created in its volume), so the row the dashboard now prints is the fact that makes the
  flood stamp resolvable (fact 29), and Meshtastic's ed25519 key rides beside it;
* a broker capture on the host's own credentials took
  `msh/US/NY/2/e/LongFast/!<node-id>` (a binary `ServiceEnvelope`, the named
  channel the 2026-12-12 uplink fix requires) plus `rustrepeater/meshcore/status`
  and `rustrepeater/meshcore/tx` carrying `{"irq":"0x0001","mode":"0x20"}` —
  fact 32's receipt, on the wire;
* the served dashboard is byte-identical to the locally built one
  (`assets/index-D_fIIT9Z.js`, sha256 `e9063f5a16ef…`): it carries `Defaults both
  inherit`, `faster than this picker`, `Encrypted on channel`, `nodeinfo names`,
  `advert name`, and **none** of `never read back`, `set by this block`,
  `a type, not a role`;
* `/api/*` still refuses without the credential and prints
  `auth_methods: ["Basic"]`, and the assets do not require one — which is how the
  bundle above was read.

Two build lessons for `docs/containerization.md`, both measured today:
`docker buildx build` cannot be used on this host (it bootstraps a builder image
and Docker Hub answers `toomanyrequests`), and **two concurrent `docker build`
runs of the same Dockerfile share BuildKit vertices**, so killing one client
cancels the other's solve — the first "successful" build log ended in
`#19 CANCELED` while its client still reported exit 0.

## "Everything should be just words, or max two/three words" — 2026-12-12 (same round, second ask)

Asked: *"audit the entire UI and the copy the daemon serves and shorten it: button
labels, notes, caveats, refusals. everything including notes."* The first pass of the
round had touched the pages; this one went after the strings **the daemon** writes,
because a dashboard that prints a daemon sentence verbatim cannot shorten it locally —
and every one of those sentences is asserted by a test or quoted in a doc, so the sweep
had to move all three together.

**A label names what the write does.** A per-protocol surface cannot be labelled with
the generic word: `Save Meshtastic` is what the operator objected to. So every broker
control carries the protocol and the noun — `Save Meshtastic broker info`,
`Set the MeshCore broker password`, `Save Meshtastic broker password` — and the verb
still follows the file's own `password` line (`Set` when nothing is stored, `Change`
when something is), not whether some other credential exists.

**What was trimmed, and what was not.** Only strings that can reach a browser: API
`note`s, `caveats`, `caveat`s, preset notes and table caveats, refusal messages. What
stayed long is a decision, not an omission: the startup `WARN:`s (21 in `config.rs`,
plus `engine.rs`/`mqtt.rs`/`cad.rs` lines) are read once in a terminal, and a refusal
that names a config key is worth its words. Log-only prose is now measured in its own
bucket, so the ratchet cannot be satisfied by shortening a startup warning.

**Every honesty fact survived the shortening**, including the ones that are easy to
lose because they read as filler: silence is never evidence that an air is quiet (in
both preset caveats and the survey note), `floor_pct` is this run's own CAD false-arm
rate, `verified: false` means *this bench never received it* (so the 16 MeshCore notes
that ended `Never received by this bench.` lost that sentence and kept the flag), the
name and the position of a node are claims, `MeshCore's SF/BW/CR are owner settings`,
and a wrong frequency reads as silence rather than an error. `docs/web-api.md`'s
verbatim quotes moved with the strings.

**Shortening caught one wrong claim.** The note a `/noise` slot answers when *every*
`GetRssiInst` read was rejected used to say the rejections "point at the clone not
implementing opcode 0x15". Fact 43 proved that opcode live on this chip (30 of 30
plausible reads from `rspike --noise`), and fact 44's open item is that the 62.5 kHz
arms answer `0xff`. The note now says the read failed, not the air — which is what the
bench actually measured, and is shorter. A word-count sweep alone would have kept the
sentence.

**The copy budget is a ratchet, in four numbers now** (`tools/ui-copy-lint.mjs`):
footers **0**, UI strings over 25 words **9** (was 15), daemon literals over 30 words
split into **served 4** (was ~40) and **log 33** (was ~45) — measured on the same tree
with the tool that now exists to measure it. `UI_LINT_DETAIL=1` prints every one of
them, and the served five are the noise floor's `no floor:` caveat, the TLS refusal,
the survey join rule, and the two preset-table caveats. The backlog with the most words
left is `config.rs`: 21 startup warnings, log-only, not scheduled.

**Graded** on a `backend = "sim"` run: every read endpoint walked for strings over 10
words and re-read by eye; ten write refusals and six write confirmations exercised
(`advert`/`nodeinfo`/`position`/`mc_relay`/`mqtt`/`channels`/`slots`) and their notes
and `warnings` read as served; eleven routes rendered in Chrome for Testing at 1440 and
360 px — `scrollWidth == clientWidth` on all eleven, nothing painted inside a closed
`<details>`, and only two rendered strings over 25 words, both daemon notes. Rust
901 tests green, clippy `-D warnings` clean, `tsc`/`check:tokens` clean.

**Deployed 2026-12-12 15:44Z** as `rustrepeater:arm64-20261212b`, retagged `local`,
container recreated on the bench host (`healthy`). The deploy is proved by the **served
bundle**, not by the tag: `sha256` of `ui/dist/assets/index-*.js`, `index-*.css` and
`index.html` equals what `curl http://127.0.0.1:8081/…` answers (three for three).
`docker save | docker load` gives the same content a **different image id on each host**
(here `c890689c70dd` on the dev host, `6c57e8921f1e` on the bench host), which is exactly why
an id is not the check. Live: both MQTT sessions connected as `rustrepeater-a-mt` and
`rustrepeater-a-mc` with the new banner line (`… one it could not open publishes nothing,
as firmware does`), the retained `msh/US/NY/status` document is present and carries this
run's counters, and an unauthenticated `/api/status` answers the swept 401 body with
`x-auth-methods: Basic` and **no** `WWW-Authenticate` (fact 47). A 150 s broker capture on
`msh/US/NY/2/e/+/!<node-id>` took one row, named `LongFast`; the 230 s capture after it took
none, which is the air being quiet and not the uplink being broken (fact 21) — the
one-envelope-per-id rule stays verified by the 04:40–04:44Z window.

## Identity generation and one Live screen — 2026-12-13

The operator's asks in one round: *"Revamp the identity section. I want it to be
easy to generate an identity from UI (airframes should be renamed to Mesh
Protocol also). Also I think we can merge snoop and events, can we do this so
functionally works for both on one consolidated screen? Also no too wordy
descriptions, short and to the point in UI."*

### Generate an identity

`/identities` opens with one **Generate identity** card. Pick **Mesh protocol**
(`Meshtastic nodeinfo` / `MeshCore advert`), give it the protocol's names, press
the button. The route behind it is still the single `POST
/api/config/identities` writer, with `"action":"generate"`:

- it creates or **adopts** the key through the schedulers' own
  `advertise::load_or_create_keys` / `nodeinfo::load_or_create_key` — no second
  key format, no second directory rule;
- an existing invalid key refuses with the daemon's own reason and leaves both
  files alone; a nameless MeshCore advert and a position (no key) are refused
  before a key exists;
- the row is written **enabled**, through `check` → `write_toml` → `.bak`, the
  same path every config write uses;
- the answer carries `identity {node_id, public_key, path_hash, key_path,
  created}`. MeshCore's `path_hash` is its flood stamp; Meshtastic's is null.
  `key_path` is a path, never a seed.

`GET /api/config/effective` now answers read-only `node_id` / `public_key` per
`mc_advertise` / `nodeinfo` entity **only while the key file exists**. A GET
never creates a key; the page shows `no key yet` when it does not. The key path
moved under a closed **Advanced — key path** disclosure, with the same
`details:not([open])` rule the pickers use.

A generated row is **dormant** until `/slots` assigns it. The success box carries
the node id, key path and `Assign on Slots`; the page's help is one sentence.
Visible "airframe" wording was renamed **Mesh protocol** (the
`rustrepeater.nodes.airframe` storage key and the JSON `airframe*` fields stay,
because renaming storage silently resets every browser's saved view).

Notifications were deliberately **not** changed: the shared `Config updated` /
`No changes` box remains the confirmation for every config write, per the
operator's correction.

### One Live screen

`ui/src/components/LivePage.tsx` owns one page head and a **Packets / Raw log**
switch. `SnoopBody` is the heard-traffic view and is the default; `EventsConsoleBody`
is the raw daemon log. `EventsConsoleBody` and `SnoopBody` are the old bodies
without their heads; the old wrappers remain for standalone mounts. `/events` is
the canonical Packets route, `/snoop` is the old deep link and also opens
Packets, and `/log` opens Raw log. `tabOf()` in `nav.ts` lights the single
**Live** nav item and phone tab for all three. Every control survived: the event
strip and kind chips; follow-scroll; clear and re-sync; snoop protocol/kind/
decrypted filters; retention; ring facts; packet viewer. The tab bar is now
Overview / Live / Nodes plus More.

### Slots carry identities in their own card

The Overview no longer has a separate **Configured identity** card. `SlotCard`
renders the identities assigned to that slot: status chip (`off`, `not armed`,
`on`), kind label, name and node id. A configured identity that no slot carries
appears in a **Not on a slot** card beside the slot cards, so removing the old
card did not make it disappear. `GET /api/config/effective` supplies the
configured slot and key-derived node id; `/api/status`'s `identity.items`
supplies the armed truth.

On `/slots`, the identity picker keeps the carried entities as removable chips
and adds another through a **select** (`Add identity…`) instead of rendering one
toggle per entity. That keeps a plan with many identities readable; each id is
still carried by at most one slot.

### Remove was failing on a slot-carried identity

The new Identities UI's **Remove** looked broken because removing an entity that
a slot still named left a dangling `identities = ["…"]` reference: validation
refused the candidate, and the card stayed. The route now detaches the id from
`[slot]`/`[[slots]]` before validating. The page also no longer falls back to
the legacy table cards when `/api/config/effective` answers an empty
`identities` array — an empty array is a real "none left", not an old daemon.
Verified in the browser: generate → Remove makes the generated card disappear.

### Graded

`cargo test --workspace` **943 passed, 0 failed**; clippy `-D warnings` clean;
`npm run check:tokens` and `npm run build` clean. CDP on a `backend = "sim"` run
at 1440×900 and 390×844: generate → remove round-trip, the slot identity select
adds `nodeinfo-1`, Apply, and the Overview slot card reads
`Meshtastic nodeinfo · … · !…`. `/events` opens Packets, `/log` opens Raw log,
`/snoop` opens Packets; all three light Live; no horizontal overflow.
Screenshots: `/tmp/ui-identities-after.png`, `ui-overview-identities.png`,
`ui-live-events.png`, `ui-live-frames.png`, `ui-live-frames-phone.png`.


## Publishing as two repositories, and the licence that forced it (2026-12-14, operator decision)

The question came from the operator: licence the reusable crates permissively
("MIT/Apache for the libs") and keep the application copyleft ("rr-daemon and ui
gpl3"). That is not a comment change. A `MIT OR Apache-2.0` crate may not depend
on a GPL-3.0-or-later crate — the GPL's downstream terms are incompatible with
the permissive licences' upstream freedom to sublicense — and this workspace had
exactly that: `rr-meshtastic` depended on a crate whose tree was GPL-default, and
every crate inherited `[workspace.package] license = "GPL-3.0-or-later"`.

### Where the line fell, and why it is a provenance line

Not "drivers good, application bad": what each file was **read against**.

| Permissive, `MIT OR Apache-2.0` | GPL-3.0-or-later |
| --- | --- |
| Chip and transport: `rustmesh-ch341`, `-sx1262`, `-spidev`, `-radio`, `-sim`; the timing math `rustmesh-airtime`; both codecs `rustmesh-meshtastic`, `-meshcore`; the tools `rustmesh-cli` (bin `rmesh`), `rustmesh-spike` (bin `rspike`) | `crates/rr-daemon` (bin `rustrepeater`) and `ui/`, with `docs/`, `examples/`, `container/`, `tools/` |

The five modules that made that line real were **moved, not relicensed**, because
each is cited line-by-line to GPL firmware or YayRF and moving is the honest
option — a file whose comments say `fw:src/mesh/FloodingRouter.cpp:52` cannot
travel under a licence that grants more than its source's terms allowed:

| From | To | Read against |
| --- | --- | --- |
| `rr-core::queue` | `rr-daemon/src/queue.rs` | `fw:src/mesh/ReliableRouter.cpp:171`, `Queue.h` |
| `rr-core::dedup` | `rr-daemon/src/dedup.rs` | `fw:src/mesh/PacketHistory.cpp` |
| `rr-meshcore::links` | `rr-daemon/src/mc_links.rs` | `yayrf/src/meshcore/MeshCorePhoneClient.cpp` |
| `rr-meshcore::routes` | `rr-daemon/src/mc_routes.rs` | same |
| `rr-meshtastic::presets` | `rr-daemon/src/mt_presets.rs` | `fw:src/mesh/PhoneAPI.cpp` + `RegionInfo.pb.h` |

`rr-core`'s remaining content became `rustmesh-airtime`, because LoRa symbol and
on-air time math is datasheet arithmetic with no firmware in it — and that is the
same distinction in the other direction. Two things were checked rather than
assumed: `rustmesh-radio`'s TX receipt cites **RadioLib** (MIT) and **openhop**
(MIT), and its framing bytes were read off a **meshtasticd** (GPL) USB trace — a
transcript of a chip's SPI responses, re-implemented, recorded in the library
tree's `NOTICE.md` rather than quietly filed under "measurements".

`rustmesh-meshtastic`'s per-crate `license` was **already** dual when the
workspace default moved to GPL on 2026-12-14, so it had a dependency on GPL
crates for a week without anyone noticing. Cargo does not check licences and
`cargo deny` is not in this tree. That is the reason for this section: the
constraint is real and nothing in the build enforces it.

### What changed in the tree

- Renamed: `crates/rr-*` → `crates/rustmesh-*`; package names `rustmesh-cli` and
  `rustmesh-spike`. **Library crates take the prefix; tool binaries are the short
  `rmesh` / `rspike`** (operator decision), declared as `[[bin]] name`, so the
  shipped binary names did not move at all: `rustrepeater`, `rmesh`, `rspike`.
- New files that exist only in the published trees, kept next to each other in
  `publish/` so they cannot drift from their subject:
  `publish/libs/{README,NOTICE,CONTRIBUTING,.gitignore,.github/workflows/ci.yml}`
  and `publish/app/{README-workspace,README-license}.md` + `.github/workflows/ci.yml`.
- `README.md`'s workspace and licence sections are now marked regions
  (`<!-- workspace:begin -->` … `end`, `<!-- license:begin -->` … `end`) that the
  app generator swaps. A published tree cannot then claim a directory it does not
  contain, or name a licence file it dropped.
- `Dockerfile` takes `ARG LIBS_URL` / `ARG LIBS_TAG` and the builder stage runs
  `tools/build-bins.sh`, which asks `cargo metadata` which tree it is in:
  build `rustmesh-cli` from the workspace, or `cargo install --git … --tag …
  --bin rmesh`. `cargo build -p` cannot reach a **dependency's** binary, and
  `rmesh` is load-bearing — the compose healthcheck runs `rmesh ctl`. The script
  then requires both binaries to answer `--help`, because a missing `rmesh`
  marks a healthy daemon unhealthy forever. `.dockerignore` no longer excludes
  `tools/`, which is why the build can run that script at all.
- Two `web/assets.rs` tests now **skip with a note** when `build.rs` embedded its
  placeholder page. A missing `ui/dist` is a supported build (`build.rs` writes a
  "UI not built" page and the API works), so those tests may only grade the
  bundle when a bundle is there; they still run in full here, where `ui/dist` is
  built. `bundle_is_built()` is the one answer they ask for.

### Two trees, generated, never hand-maintained

```sh
tools/make-libs-tree.py . ../rustmesh        # --repository / --mirror / --tag default to puburl
tools/make-app-tree.py  . ../rustrepeater    # --git / --tag / --self-url likewise
```

Every published URL lives in **`tools/puburl.py`** and nowhere else: the same
value lands in A's `Cargo.toml` `repository`, in A's README install lines, in B's
`[workspace.dependencies]`, in B's `Dockerfile` `ARG LIBS_URL` and in both
READMEs' "where this lives" paragraphs. **GitLab is the primary** for both
repositories and GitHub is a read-only mirror (operator decision, 2026-12-14) —
so nothing resolves a dependency from the mirror, because a mirror's freshness is
a property of a job. `--repository ""` / `--git <UNPUBLISHED>` generate a tree
that claims no URL at all, which is the honest shape before a remote exists.

The app generator rewrites the path dependencies to one git dep **for the eight
libraries only** — `rustmesh-cli` and `rustmesh-spike` are binaries, nothing here
links them, so they are absent from `[workspace.dependencies]` and arrive through
`cargo install --git … --tag … rustmesh-cli`, which is also what
`tools/build-bins.sh` does for the image. It bakes the same URL and tag into the
`Dockerfile`, swaps both README regions, banners `AGENTS.md` and `PLAN.md` (they
name crates that are a dependency over there), drops `publish/`, and **refuses to
run** if a `{{TOKEN}}` or a library crate survived in the output. It then deletes
the workspace `Cargo.lock` (which pins the libraries by path and has no git source
at all), runs cargo far enough to resolve the URL it just wrote, and asserts that
the resulting lock names that source — so **B cannot be generated before A is
pushed and tagged**, and the lock it writes is what makes the image's `--locked`
build mean "this source".

### CI is one script, not two pipelines

`tools/ci.sh` holds the step list — the dashboard first when `ui/` is present
(the bundle tests skip without a bundle, and a skipped test says nothing), then
`fmt --check`, `clippy --all-targets -D warnings`, `test --workspace`, `doc` with
`RUSTDOCFLAGS=-D warnings`. It is what the development workspace runs, and both
shipped pipelines are thin callers: `.gitlab-ci.yml` on the primary,
`.github/workflows/ci.yml` on the mirror. A container-build job exists on the
mirror only, because that is where a Docker runner is configured, and the file
says so rather than pretending to parity. Writing the same four steps out twice
is how one host ends up green on a check the other deleted.

The harness got the same lesson. The script that grades this split used to end
each step with `| grep` or `| tail`, so it printed **`ALL STEPS PASSED`** over a
run in which clippy had failed with two errors and `cargo install` had refused
outright: a pipeline reports its last command's status. This is the trap this
file already names, caught in the grading harness rather than in the code. Every
step now runs unpiped through a `run` helper that checks the status itself and
dies with the log tail. Graded that way: the source workspace, then the library
tree committed, tagged and bare-cloned, then the application tree **built and
tested against that tag as a git dependency** — an rsync path dependency would
have proven nothing about a clone — then `tools/build-bins.sh` on the install
path, producing both binaries.
`rustdoc` links are graded with `RUSTDOCFLAGS=-D rustdoc::broken_intra_doc_links
cargo doc --no-deps --workspace`, and repo A's CI runs `cargo doc` so a public
documentation page cannot ship an unresolvable link.

### Deferred to the operator, not to this tree

- Creating the two GitLab projects (the primary) and the two GitHub mirrors, and
  in which order to announce them. Repo B's manifest, README and Dockerfile all
  name repo A's URL, so **A first, tagged, then regenerate B and commit its
  `Cargo.lock`.** Then GitLab's *Mirror a repository* job to GitHub — done
  2026-12-14 with **GitLab's own generated SSH key as a write deploy key**, which
  is the route that needs no `workflow`-scoped token, because a token without that
  scope cannot push a commit carrying `.github/workflows/ci.yml`. The steps and the
  two ways it fails are in `docs/publishing.md`.
- The commit author for both initial commits.
- `rustmesh` and the whole `rustmesh-*` family are unclaimed on crates.io as of
  2026-12-14 (`meshstack` is taken). Nothing here publishes to the index: B
  consumes A as a git dependency, which is what keeps the tag the pin.

## Multi-arch container image — 2026-12-18 (operator ask: arm64 + riscv64)

The container image was amd64-only. The ask was to build it for arm64 and riscv64
too and publish one multi-arch image. Four pieces landed. The **build** is verified;
the **publish** has now run once, and its one failure — a platform-attribution bug in
the merged manifest — is fixed and recorded below.

### The three architectures, and why each is built its own way

| arch | runner | Dockerfile | emulation |
| --- | --- | --- | --- |
| amd64 | `ubuntu-latest` | `Dockerfile` | none |
| arm64 | `ubuntu-24.04-arm` (free for public repos) | `Dockerfile` | none |
| riscv64 | `ubuntu-latest` (cross) | `Dockerfile.riscv64` | none to build; qemu only to run the smoke test |

The plain `Dockerfile` already needed no change for arm64: it pins no platform, all
three bases (`node:26-bookworm-slim`, `rust:1.99.1-slim-bookworm`,
`debian:bookworm-slim`) publish multi-arch manifests, and the `ldd` assertion in the
runtime stage resolves per architecture. An arm64 runner therefore builds an arm64
image with no `--platform` flag. This was confirmed by reading the Dockerfile, not
assumed.

### riscv64: cross-compiled, built without emulation

`Dockerfile.riscv64` is a new file, and its shape is the whole design:

- **Stages 1–2 pinned `--platform=$BUILDPLATFORM`** — npm and cargo run natively on
  the amd64 build host; stage 2 cross-compiles both binaries for
  `riscv64gc-unknown-linux-musl`.
- **Stage 3 is `debian:trixie-slim` pinned to `linux/riscv64` and holds no `RUN`**
  — only `COPY`. A COPY-only stage needs no emulation, so the image builds on any
  Docker host with BuildKit and **no binfmt/qemu registered**. Verified on the dev
  host (docker 29.9.3, zero qemu handlers) with a bare `docker build -f
  Dockerfile.riscv64`: `arch=riscv64`, both binaries `UCB RISC-V … static-pie linked,
  stripped`, seeds and directories present. qemu is needed only to *run* the result,
  which is what CI's smoke step registers it for.

Three forced choices, each documented in the file:

- **trixie, not bookworm** — Debian made riscv64 official in trixie (13);
  `debian:trixie-slim` has a riscv64 manifest, bookworm has none. The version skew
  across the three images is forced, not chosen.
- **not `scratch`** — the compose healthcheck is `CMD-SHELL rmesh ctl … status`,
  which needs `/bin/sh`; trixie-slim carries one, so the riscv64 image keeps the
  same healthcheck as the other two.
- **static musl binaries** — the cross target has no system libusb, so libusb1-sys
  compiles its vendored copy; the runtime stage installs no packages, runs no ldd
  assertion, and needs no ca-certificates (nothing in the graph makes an outbound
  TLS connection). The one caveat recorded: musl's own resolver reads
  `/etc/resolv.conf` directly, fine in a container, but no nsswitch.conf and no TCP
  fallback for truncated answers.

### zig is the cross toolchain, and the wrapper is a rewriter

`zig cc -target riscv64-linux-musl` is a complete clang + bundled musl toolchain, so
no distro cross-gcc (glibc-only anyway) is needed. Version and checksum are pinned
(`ZIG_VERSION=0.17.1`, `ZIG_SHA256=3581863e…`) — a linker is part of the build. The
wrapper `cross/riscv64-linux-musl-gcc.sh` is a **rewriter, not a prepend**: cc-rs
and rustc pass the Rust-style triple (`riscv64-unknown-linux-musl`), zig's parser
rejects it (`UnknownOperatingSystem` — no `unknown` vendor position), and zig honours
the **last** `--target`, so a prepended `-target riscv64-linux-musl` would be
silently overridden. The wrapper rewrites every `riscv64*` `--target` (both
`--target=X` and `--target X` forms) to zig's `riscv64-linux-musl`, and adds one when
none is present (rustc's link step need not pass a target). `tools/build-bins.sh`
wires it in via cargo's `CARGO_TARGET_<TRIPLE>_LINKER` (`RR_CROSS_LINKER`), and its
cross check asserts each artifact is an ELF **of the machine the target implies**
(`file`'s `RISC-V`), not merely an ELF — a cross build that silently produced a host
binary would be ELF too. A piped test once masked zig's exit code and produced a
false pass; the real exit codes are what the rebuild log carries.

One BuildKit advisory is expected and **documented, not silenced**: the constant
`FROM --platform=linux/riscv64` trips `FromPlatformFlagConstDisallowed` (a lint
*preference*, not an error). The constant is the point — this Dockerfile exists to
produce a riscv64 image on any host, so the platform must not be overridable by
accident — and silencing it would need a `# syntax=` directive (this repo ships none,
on purpose). The build exits 0.

### The generator bakes both Dockerfiles

`tools/make-app-tree.py`'s ARG-baking loop now covers **both** `Dockerfile` and
`Dockerfile.riscv64` (it asserts per file), because the published tree takes
`build-bins.sh`'s `cargo install --git` branch and both images must resolve the
library from the published tag. `cross/` is git-tracked (mode 755) so the generator
copies it — it copies tracked files only. Dry-run verified: both Dockerfiles land
with baked `ARG LIBS_URL=`/`ARG LIBS_TAG=`, `cross/` and the workflow land, and the
workflow's `APP_REGISTRY`/`REGISTRY_HOST` tokens resolve to
`ghcr.io/dblaber/rustrepeater`/`ghcr.io`.

### The workflow: plan → image matrix → manifest

`.github/workflows/ci.yml` (GitHub mirror only) was restructured from a single
`image` job into four: a `plan` job decides **once** what the ref publishes (the
single source of truth — `latest` for `main`, the `v*` tag for a tag push, nothing
for a PR/dispatch, and the empty output gates every push and the manifest job); the
`image` matrix builds each architecture and pushes `<tag>-<arch>` when the plan
publishes; the `image-manifest` job runs `docker buildx imagetools create` to merge
the three per-arch tags into `<tag>`, then reads the manifest back and fails if any
of `linux/amd64`, `linux/arm64`, `linux/riscv64` is missing. `imagetools create` is
registry metadata, so it runs no image and needs no qemu. Building natively/cross and
merging afterwards is what keeps this fast and emulation-free — a single
`buildx --platform` build would run every `RUN` under qemu, minutes slower, and would
need qemu for amd64 and arm64 as well. `packages: write` is scoped to the two pushing
jobs only. GitLab CI is untouched (no Docker executor).

### The first publish run, and the platform fix (2026-12-18)

The first run of the restructured workflow got further than any before it: `plan`
resolved to `latest`, **all three `image` matrix jobs built and pushed** (amd64, arm64
and the cross-built riscv64), and `image-manifest` created the merged manifest — then
**failed its own verify step**. The registry said why: `latest` held two
`linux/amd64` entries and no `linux/riscv64`.

The build and the binaries were not at fault. The pushed riscv64 image's own config
carried `architecture: riscv64` and the right label; what was wrong was the *manifest
list* the default docker-driver builder publishes alongside the image. With
attestation/provenance on, that builder wraps a foreign-arch build in an index whose
entry is attributed to the **build host's** platform — so a riscv64 image built on an
amd64 runner was pushed as `linux/amd64`, and `imagetools create` merged that wrong
attribution into `latest`. amd64 and arm64 build on their own architecture, where
host == image, so they were never affected; only the cross-built riscv64 was.

The fix is `--provenance=false` on the `image` job's build step: the image is
published as a plain single manifest, and `imagetools create` reads each platform from
the image config, which was already correct. A local throwaway-registry test could not
reproduce the index — the local docker driver pushes a single manifest either way — so
the diagnosis rests on the registry ground truth from the real run, not on a local
repro. The workflow's own verify step is the re-check: it fails again if any of the
three platforms is still missing.

### Graded, and what is still not proven

Verified: the riscv64 image builds on the dev host end to end (both `build-bins.sh`
branches — workspace `cargo build` and published-tree `cargo install --git` — produce
static-pie RISC-V ELFs); the generator dry-run lands every new file with baked args;
the workflow YAML parses and the generated workflow parses. The first publish run
confirmed the arm64 and riscv64 jobs build and push on the mirror, that the
`GITHUB_TOKEN` authenticates, and that the manifest merge runs — its verify step is
what caught the platform-attribution bug above. **Not yet proven**: that the
`--provenance=false` fix lands all three platforms in the merged manifest (the next
run's verify step is the check), and that `docker pull` resolves per architecture from
outside the repository. A run on **real riscv64 hardware** is not claimed at all: no
such board is on this bench, and CI's smoke run executes the binaries under qemu,
which is not the same as a board.

## LoRa PHY failure viewer and trends — 2026-12-20

The overview's **CRC/header failures** card is now a button that opens a recent
failure dialog. `GET /api/phy/failures` reads a separate 500-row, per-process
ring populated by the scan loop's existing CRC/header IRQ branch. It carries the
slot, protocol, IRQ, buffer-status length/offset, RSSI/SNR, raw FIFO hex, and
best-effort protocol framing. Meshtastic header fields are labelled unverified;
known-neighbour names are claims, and MeshCore unicast values remain hashes,
not node ids. Short frames, empty FIFOs, failed reads and malformed framing all
remain renderable with explicit caveats. The scan loop does not probe a
header-error FIFO unconditionally, because a stale previous frame could be read
(fact 18).

The daemon keeps the historical combined `crc_err` counter for the existing
`frames == mt + mc + crc` identity and adds `hdr_err` as the header-only subset.
`/api/metrics` carries `hdr` per bucket and in the summary. The Metrics page has
a dedicated **LoRa CRC/header failures** chart: CRC/combined and header-only
when the split is available, otherwise the total with an explicit unavailable
note. The dialog follows the packet viewer's modal contract (Escape, focus
trap, scrim close, body scroll lock), and its list keeps intrinsic row height
on narrow screens so the max-height scrolls instead of clipping rows.

Graded with `cargo test -p rr-daemon` (732 tests), `sh tools/ui-verify.sh`,
copy lint, and CDP checks at 1440×900 and 390×844 on a sim daemon plus a local
fixture: populated CRC/header rows, known neighbour and broadcast addressing,
short and empty captures, malformed MeshCore bytes, raw hex disclosure, metrics
trend, and no horizontal overflow. The phone geometry check also caught and
fixed flex shrinkage of the failure rows.

## The wizard walks identity → slot → association, and a slot always carries an identity — 2026-12-20 (operator ask: "there should be always a identity assigned to a slot, and getting started wizard after creating identity should have a section for creating slots and associating that identity")

The first-run checklist created the two halves of a working radio but never
joined them: the identity step was done as soon as both protocols *had* an
enabled entity, and the plan step as soon as slots *existed* — so an operator
who generated an identity and stopped there was told nothing about the step
that actually puts it on air. An identity that no slot carries is dormant (the
Overview's "Not assigned to a slot" card is the only surface that said so), and
the validator only accepts an identity on a slot of **its own protocol** with a
slot carrying **one** entity — so the association is the missing fact, not
another identity to create.

Three changes, all in `FirstRun.tsx`, all read off `/api/config/effective`
alone (no daemon change — each entity already carries the daemon-resolved
`slot`, legacy table-owned assignments included):

1. **Identity now precedes the plan**, the order the operator works in: create
   the identity, then create the slot and associate it.
2. **The plan step is the association section.** Its title and body follow the
   missing piece: no slots → "Set the receive plan"; slots that no identity
   carries → "Assign identities to slots" naming them; every slot carried →
   done, "... each carrying its identity." The done test is slot-centric
   (every slot carries an identity), per the ask — a dormant *extra* identity
   does not block it, and the Overview's unassigned card keeps showing that one.
3. **What counts as carrying**: an enabled `nodeinfo`/`mc_advertise` entity
   whose resolved `slot` is this slot **and** whose protocol matches the slot's
   — the same rule the slot writer enforces, so the checklist can never be
   finished by an assignment `/slots` would refuse. `position` is excluded: it
   is a broadcast schedule, not an attribution identity, and a slot carrying
   only a position still has nothing for peers to attribute its relays to.

No enforcement was added to `Config::validate`, deliberately: a monitor-only
run transmits nothing and needs no identity, and a checklist that can never be
finished is noise — the rule lives in the surface that guides, where finishing
it is the operator's choice.

Graded over CDP on a `backend = "sim"` run across three file states (17/17
checks): identities absent → identity step first and "next: Add an identity",
plan titled "Assign identities to slots" naming both slots; identities present
with explicit empty slot lists → identity done, plan still incomplete, "next:
Assign identities to slots"; each slot assigned its protocol's identity → plan
done with the frequency summary and "each carrying its identity", next moves to
the mode step. `check:tokens`, `tsc`/`vite` and the copy lint (footers 0, long
7 — unchanged baseline) clean; no Rust touched.

## The MQTT screen: per-protocol fields, an inline password, and no peer gate — 2026-12-20 (operator round: "mqtt is not showing pre existing set mqtt info" → "get rid of the shared broker concept … each should just be configured separately" → "password can just be input as a password field" → "the existing password flow doesn't even work … should not run into this")

Four asks, one screen, and the through-line is the operator reading the real
page. **(1) The fields did not show what the file held.** The deployed file
states its broker at the top level (`[mqtt] url`/`username`) with only
`[mqtt.<air>.air]` sub-tables below, and `seedAir` seeded the Broker URL and
Username fields *only* from a slice's own keys — so both fields rendered blank
over a fully configured bus, the values living only as chips inside the closed
"Shared defaults" disclosure, against the component's own promise that "a field
never sits empty while the connection will run at a value". The fields now seed
the value each session actually runs at: the slice's own key when the file
names one, the table's resolved value otherwise (`mqtt_file`'s sanitized
`url`/`username`, `mqtt_effective`'s `broker` as the last resort). A slice whose
own url is present but unparseable still seeds blank — showing the shared one
there would describe a connection the session does not make. **(2) The shared
concept is gone** (operator: "confusing and not useful"): the
`Defaults both inherit` disclosure, the `uses the shared default` notes and the
card's shared-vocabulary strings are deleted; each section reads as one complete
configuration. The daemon's runtime fallback is untouched — a file that still
holds a top-level url keeps working, and only a field the operator moves is
ever posted, so the fallback promotes to a slice key exactly when edited.
**(3) The password is a field, not a card** (operator: "simple and easy for
the user"): `MqttPasswordCard` is deleted and its write lives in the section
grid as a `type="password"` input — the value never comes back, cleared on
submit and unmount, `autoComplete="new-password"`, and the failure the card was
built to avoid is pinned instead of assumed: **a typed password alone enables
the section's Save** (`sliceBody` carries it), so a filled field can never sit
beside a dead button. Removal stays a one-key write (`""`) behind the two-step,
because a stored password is removed by writing, never by clearing the field.
**(4) The `not_loopback` refusal is gone for broker passwords** (operator hit
it from the LAN dashboard): `[web] key_edits` no longer gates
`POST /api/config/mqtt` — on a credentialed run the API's credential already
guards every write, and refusing the operator's own broker password behind
`ssh -L` or `key_edits = "any"` is a dead end. The gate keeps guarding the
channel key writer, the one secret that decrypts air traffic; this route's
secret rule is the write-only one (no answer ever carries the value, pinned by
`a_network_peer_may_write_a_broker_password_and_never_sees_it_back`, which
replaces the two tests that graded the refusal).

Graded: `cargo test -p rr-daemon` mqtt suite green (14) plus the full workspace
run, clippy `-D warnings` clean, `check:tokens` + `tsc`/`vite` clean, copy lint
at footers 0 / long 7. CDP over a `backend = "sim"` run whose file states the
broker top-level: both sections seeded (`mqtt://…` + username), no shared
disclosure, Save disabled until the password is typed, the write landing in
`[mqtt.meshtastic]`, the field clearing to `set — enter to replace` with Remove
offered, the removal leaving the file clean, and no horizontal overflow at
360 px — 11/11 checks.

## The create-identity dialog's field lost focus every poll — 2026-12-20 (operator report: "the text box keeps losing focus when trying to type identity info in")

The dialog's modal effect was keyed on the `onClose` prop and ended in
`closeRef.current?.focus()` (focus lands on the close button when the dialog
opens). Both call sites pass an inline arrow (`/identities`:
`() => setCreating(false)`, `/slots`: `() => setCreateFor(null)`), so every
parent re-render handed the effect a new identity — and `/identities`
re-renders on its 5 s `usePoll(getEffective)` tick. Each tick re-ran the
effect, and the close button stole focus from whatever field the operator was
typing in. The text survived; the caret did not, which reads exactly as "the
box keeps losing focus".

Fix: the latest `onClose` rides a ref (updated by an effect with no deps), and
the mount effect runs once — `[]` — so the initial focus happens on open and
never again. The dialog no longer depends on caller discipline; any parent
re-render is now invisible to it. The same `[onClose]`-keyed effect-plus-focus
shape exists in `MoreSheet`, `PacketViewerDialog` and `PhyFailureDialog`; none
of them holds a text field, so nothing typed is lost there, but they carry the
same latent focus-jump and were left alone in this round.

Graded both directions over CDP on a `backend = "sim"` daemon: on the old
build one `/api/config/effective` poll moved `document.activeElement` from
`INPUT.input` to `BUTTON.btn` (`aria-label="Close"`) — reproduced; on the fixed
build focus and the typed text survive the same poll, and Escape still closes
the dialog. `npm run check:tokens` and `npm run build` clean.

## Initial preview release — README and screenshots — 2026-12-20

The operator asked to prepare an initial preview release. The README now leads
with Meshtastic and MeshCore sharing one radio, describes CH341 USB/SX1262 and
SPI-hat support while naming the MeshToad V3 as the only hardware-tested board
(with the MtnMesh and Muzi Works links), and explains loopback versus LAN access
with `0.0.0.0` and `RR_WEB_BIND`. A separate CLI-tools section links the
[`rustmesh`](https://gitlab.com/corruptedstack/rustmesh) library/tool repository and
its `rmesh` and `rspike` packages. The library README template and the network
references were updated to match. All eight README images were recaptured from
the current dashboard in dark and light themes on a clean simulated two-slot
run; the Live images use the Raw log so both protocols' transmit receipts are
visible without implying real RF.

## "sendbroadcast now is not working anymore" — a dormant identity was told to enable itself — 2026-12-20 (operator report)

The report, verbatim: *"sendbroadcast now is not working anymore 'No MeshCore
advert broadcast is active in this run. Enable [mc_advertise] and restart, or
choose Meshtastic.' please fix, push to public"*.

**Diagnosis, from the deployed container's own state** (fadeface, the file
bind-mounted at `/etc/rustrepeater`): the legacy `[mc_advertise]` was off —
taken off the production airs the same day as the sender-name fix above — and
the operator's new identity (`[[identities]] mc_advertise-2`,
"corruptedstack rr fadeface", key `mc-identity-mc_advertise-2.key`, created by
the Generate flow at 19:11Z) was **carried by no slot**: the MeshCore slot
still named the legacy id `mc_advertise`, whose entity no longer exists while
the table is off. A declared row no slot names is **dormant by design**
(`identity_egress_id`: "a DECLARED entity with no slot referencing it is
dormant: it must not borrow the first slot of its kind"), so the run armed no
advertiser, `advert_sides()` answered `(false, false)`, and the route refused.

The refusal was honest that the run could not send, but it stated the **wrong
state**: "Enable [mc_advertise] and restart" told an operator whose identity
was already enabled to enable it, and a restart re-read the same file and
changed nothing. The dashboard compounded it: **Send Broadcast Now** was
gated only on `entity.enabled`, so a dormant identity's card offered a click
that could only earn a refusal — the dead-button failure this project has hit
before ("a control to change a setting must never be gated on that setting
already being on", inverted: a control that cannot work must say so).

**The fix, three parts:**

1. **The refusal names the run's actual state.** `Config::dormant_identity(kind)`
   returns the first **enabled** identity of a kind that no slot carries. The
   scan loop pushes it into `Shared` at startup (only while the scheduler list
   is empty — then there is something to explain), and the `not_armed` refusal
   answers one sentence per airframe asked for: dormant → *The MeshCore advert
   identity "mc_advertise-2" is enabled but no slot carries it — a dormant
   identity cannot transmit; assign it on /slots.*; nothing enabled → the old
   *Enable [mc_advertise] and restart*, with the "or choose X" hint only when
   the other airframe is armed, so the hint is always true. "both"
   against a run with neither answers both reasons at once.
2. **The dashboard gates the button on what the daemon resolved.** The card's
   `Send Broadcast Now` is disabled when no slot carries the identity
   (`carriedSlot(entity)` null), with *assign it to a slot first — a dormant
   identity cannot transmit* as the tooltip. The card's own carrier line
   ("No slot is assigned this identity — assign it on Slots.") already said
   the fact; the button now agrees with it.
3. **The bench was unblocked where it stood**: `mc_advertise-2` assigned to
   the MeshCore slot on the deployed container (the association the Generate
   flow leaves to `/slots`), verified by an on-demand advert leaving the air
   (`on air … irq=0x0001`) under the new identity.

**Graded:** five new tests — `a_dormant_identity_is_named_by_its_id` (config:
the dead-reference shape, the assigned shape, the off row, the legacy
fallback), the three `an_advert_request_*` dispatch tests (dormant named /
old advice kept / armed queued), and
`a_dormant_identity_is_pushed_at_startup_and_named_by_the_refusal` (a sim run
whose file enables a row no slot carries: the push happens, and the refusal
consumes it end to end). 743 `rr-daemon` tests green; `npm run build` clean.

## The repeater answers MeshCore unicast requests — 2026-12-20 (operator ask: behave like a stock MeshCore repeater for the non-admin request family; "no admin for now")

A client that knows our key can address us directly, and until now the daemon
just relayed whatever it could not open. It now answers the request family a
stock repeater answers, and nothing else:

| # | Request | Answer |
|---|---|---|
| 1 | ANON_REQ 0x03 clock+status | the 9-byte reply (sender's stamp echoed as a tag + our clock + one features byte), direct along a supplied reply path or flooded on `0xFF`, under `anon_limiter(4, 180)`; direct-routed only, as firmware gates it |
| 2 | REQ 0x01 get status | the 56-byte `RepeaterStats` at firmware's offsets — real values for queue/heard/sent/airtime/uptime/flood-sends/recv-errors/last RSSI+SNR, documented zeros for what this node does not measure |
| 3 | REQ 0x03 get telemetry | the stamp and an **empty** LPP buffer — no sensors here; an unsourced entry is no entry |
| 4 | REQ 0x06 neighbours v0 | rows heard **directly** at least once, `order_by`/`count`/`offset` honoured, firmware's 130-byte cap; the deviation from firmware's repeater-only list is written down in `mc_requests` |

Deliberately **not** answered (operator: "no admin for now", and firmware
gates each of these behind its own auth anyway): login/password, ACL 0x05,
owner 0x07, region config, CLI commands, DM ACKs.

**Where the work lives** (each layer cited to `mc:src/Mesh.cpp` and
`simple_repeater/MyMesh.cpp` in its module header):

- `rustmesh_meshcore::unicast` — the `encryptThenMAC`/`MACThenDecrypt`
  envelope (the group channel's AES-128-ECB + HMAC primitives widened to a
  32-byte secret), the request/reply codecs at firmware's byte offsets, and
  the flood/direct/path-return frame builders.
- `Keys::shared_secret` — the ECDH over Ed25519 keys: scalar
  `clamp(SHA-512(seed)[..32])`, peer Edwards→Montgomery with bit 255 masked
  (firmware's `validatePrivateKey` shape). Graded against firmware's **own C**
  by `tools/mc-ecdh-oracle` (compiles `lib/ed25519`'s `keypair.c` +
  `key_exchange.c` at build time; four pinned vectors including a sign-bit
  peer and firmware's test-client key, plus the symmetry check).
- `rr-daemon::mc_requests` — the orchestration: `ReplayGuard` (firmware's
  `timestamp > last_timestamp` per sender, capped at 1024, **run-local** —
  the benign direction of forgetting is documented, not papered over with a
  state file), the anon rate limiter, the answer builders, and the reply
  queued at `Priority::Direct` with firmware's `SERVER_RESPONSE_DELAY`
  300 ms through the duty-budgeted `TxQueue`, marked seen at push the way
  `sendFlood` does.
- `neighbours.rs` — `NodeExtra::mc_pubkey` (set from every advert, replayed
  ones included, since the key is a fact about the sender) and
  `mc_pubkey_candidates`/`mc_direct_rows`.
- The engine hook: one call in `handle_mc` after the
  `monitor || !cfg.mc_relay.enabled` gate, so monitor runs and a relay-disabled
  file silence the responder along with the forwarder. `run.mc_keys` is the
  primary advertiser's private key, set beside `adv_pubkey`.

**The safety rules** (module header's five; the load-bearing one is that **the
MAC is the authentication**): a REQ's 1-byte `src_hash` resolves to up to four
candidate full keys (firmware's "max 4 matches supported ATM"), each one's
ECDH secret tried until the truncated HMAC verifies; no candidate means no
answer *and no suppression* — the frame still takes the relay path, firmware's
own `found` shape — while an **opened** request is never reforwarded
(`markDoNotRetransmit`). Self-echo is skipped (a request whose sender is us).

**Graded:** four new sim tests (anon direct+flood+rate-limit with the fifth
refused; flood status → PATH return bundling `PT_RESPONSE` + stats, replay
refused, neighbours listing the injected peer; stranger → silence;
`[mc_relay]` off → silence), the oracle green, `cargo test --workspace` 900+
green, clippy/doc clean. **The on-air witness needs the operator's app to
originate a request** — a node never repeats its own frames and we cannot
originate one ourselves (AGENTS facts 21, 29); silence after a real request is
not yet evidence of anything.

Two sim lessons worth keeping, both found by the first failing run: the sim's
RX buffer holds **one** frame, so two injections arriving inside one poll
cycle overwrite each other there (the test helper `mc_inject_heard` waits for
each frame to be heard before the next lands — real silicon loses back-to-back
arrivals the same way), and `mac_then_decrypt` returns firmware's
**zero-padded** tail, so a test asserting an exact decrypted length asserts
the padding too.

## A fresh deploy starts in monitor until relaying is confirmed — and the confirmation sticks — 2026-12-21 (operator round: regulatorily safe defaults; "i want the ui to be able to put it in relay mode and for it stick. fix this")

Four things, one deploy. **(1) The default mode is `monitor`** (`bdbbabe`): the
CLI, the image `CMD`, the compose comment and the systemd unit all start RX-only —
this drives a transmitter, and a fresh deploy should not key it on a frequency the
operator has not confirmed is legal where they are. **(2) The README's legal
blurb** (`e000231`): "know and abide by your country's/region's radio laws" at the
top of Getting started, pointing at `docs/legal.md`. **(3) The MQTT client id is
unique per box** (`5858a4c`): the default derivation appends a short per-run token
(`rustrepeater-a-mt-<6hex>`, drawn once per process through a `OnceLock` so the
status view and the live session never disagree), because two boxes that never set
a `client_id` derived the same name and MQTT-3.1.4-2 makes the broker drop them in
a loop — observed live between fadeface and a neighbour box. An explicit
`client_id` is used exactly as written. **(4) The mode memory** (this commit): the
dashboard's flip is remembered. `main::remember_mode` writes the restart target's
mode (`run`/`monitor` only — never `survey`/`tx-test`) into the `[state]` file
beside a mode-changing exec; a wordless boot recalls it (`standing_mode` filters
to the two standing modes, so a corrupt or hand-edited file cannot boot a box into
a one-shot mode) and prints `mode: resuming \`run\`` when the memory decided. The
flip is needed **once**: restarts, recreates and crash restarts resume the
confirmed mode until it is flipped back. Three invariants make it safe. An
**explicit mode word never rewrites the memory** — a one-off `monitor` capture
cannot downgrade a confirmed relay box, and a deployment pin (fadeface's
`command: ["run", …]` override) always wins, by design. **`flush_state`
round-trips the mode through `Run.restored_mode`** — a flush writes what `Run`
holds (the same rule the identity books live by: `survey_restore`'s comment), and
a run that dropped it would erase the confirmation on its first 30 s flush. And
**`remember_mode` runs after the final flush and before the exec**, so the two
never fight over the file. The flip's note claims "remembered across restarts"
only when a `[state]` path exists (`Shared::mode_memory_on`, pushed by the engine
beside `note_survey_grid`) — a run without a state file has nowhere to remember,
and a note that promised it there would be a lie. The image `CMD` names **no mode
word** so a wordless boot is the daemon's decision, not the image's;
`restart::rewrite` already inserted a missing word, so the mode switch is
unaffected. Smoke-tested end to end on `backend = "sim"`: fresh box → monitor →
`POST /api/mode {"target":"run"}` flips, persists (`mode: run` in the file,
`run` in the re-exec argv) → SIGTERM flush keeps it → a wordless restart resumes
`run` with zero monitor banners. Tests: the `standing_mode` recall filter, the
state round trip (`mode` rides the file; a corrupt file reads as none), and the
conditional note clause; `cargo test --workspace` green, clippy `-D warnings`
clean. **Deploy note:** fadeface keeps relaying through its own
`docker-compose.override.yml` pin (`command: ["run", …]`, written by the operator
citing these commits) — an explicit word beats the memory by design; fresh boxes
(deadcode) get the confirm-once flow.

## The /slots identity select healed stale drafts — and the ping/traceroute report was stale client ids — 2026-12-21 (operator rounds: "no 'none' value, no dead entry"; "traceroutes are still not working")

**(1) The `/slots` identity select** (`737e3fb`): a prompt until a choice — no
"none" value, no "no longer available" dead entry. The root cause of what the
operator saw was a **stale `localStorage` draft**: a stored draft carrying an id
the daemon no longer offers for that slot's airframe is **healed on load** (to the
file's own assignment for the slot when that is offered, to unassigned otherwise),
and a carried id an open page stopped offering shows the prompt while the draft
keeps it — so the write's refusal ("…it was removed or renamed; pick another for
this slot, or add it again on /identities") still names the fix. Graded over CDP:
fresh load, stale-draft heal, dead-id prompt, clear-all. **(2) Ping and
traceroute: no code defect.** The forensics found **zero requests addressed to
the deployment's current ids** — the MeshCore unicast responders are implemented
and deployed, but the operator's apps were targeting the identities from **before
the 2026-12-20 19:33Z switch** (fadeface is now Meshtastic `!698b5bcb`, MeshCore
`788344`). A visible trace (phone → attic) *was* relayed by fadeface on both legs
with fadeface in the returned route — the repeater side works. Re-test: re-add
the contacts from the current ids, force an advert ("Send Broadcast Now" — the
armed cadence is ~47 h), then ping (the first may flood: firmware answers an
ANON only when direct-routed, `simple_repeater/MyMesh.cpp:584-590`) and trace
`!698b5bcb`.

## Is chutil Meshtastic's? Plus the Overview's channel-use card and a rail that fits a laptop — 2026-12-23 (operator asks: "are we calculating chutil same way that meshtastic does? Please check meshtastic firmware"; "Chutil should show on overpage as well"; "The left is quite crowded, can we move some things elseware? … trying to make this still work ok on standard resolutions less than my own")

**The answer to the first question is no — it was not, and now it is where the
difference was ours to close.** Firmware's figure is `AirTime::channelUtilizationPercent()`
(`fw:src/airtime.cpp`): the airtime of the last **six 10 s buckets** divided by a
**fixed 60 000 ms**, where the numerator counts TX *and* every received airtime —
`processAirtime(isTx=false, …)` is called for a well-formed RX **and** for a
CRC-failed or unparseable one (`RadioLibInterface.cpp`'s `RX_ERROR_HEADER` /
`RX_ALL_LOG` arms). The buckets advance lazily in `syncNow()`, so a minute's
denominator is always the full minute. Ours divided *occupied* ms by *watched* ms
(a CAD run's watched window is the whole period, a dwell run's the RX dwells), and
the scan loop recorded **no TX airtime at all** in that window — the TX half of
the number did not exist. Firmware has two more figures that are not this one: a
~21-minute **EMA** (`airtime_channel_window_ch1`) and a **TX-only** hourly
`utilizationTXPercent()`.

What landed, in that order:
- The scan loop records TX airtime beside heard-frame airtime;
  `/api/noise`'s usage block answers `tx_ms`, **`channel_util_pct`** (firmware's
  `occupied + tx` numerator, with CRC-failed air credited when the buffer status
  supplies a length, over **the window the request asked for** — firmware's own
  denominator is a fixed 60 000 ms), **`tx_util_pct`** (the same requested window
  in `/api/noise`, and one minute in `/api/metrics`) and **`lower_bound`**. The
  per-minute denominator is 60 000 even for a partial running minute; probes alone
  do not create a utilization value, and an unmeasured row has a null floor flag.
- **The CAD arm was wrong, and it was ours to fix rather than document around.**
  It returned the *probe fraction* (`busy_probes / probes`) as
  `busy_pct` **and** `channel_util_pct`, so a CAD plan reported *how often we looked*
  as *how busy the air was*, and the airtime sum the dwell arm used (`note_frame` on
  each heard frame, `note_tx` on each burst) played no part in it. `usage_row` and
  `CondMinute::minute` now share one rule — **the utilization is the airtime sum
  under both scan bases**, so a CAD row and a dwell row mean the same thing. The
  probe fraction stays where it belongs, in `busy_pct`: a CAD visit is a *try*, and
  folding its cost into channel use would inflate the duty estimate every caller
  already warns about. A measured CAD row answers `lower_bound: true` by rule,
  including the zero-probe fallback; a probe-only or otherwise unmeasured row has
  no utilization value and a null floor flag rather than a fabricated 0 %. The
  minute path receives the scan mode explicitly, so it cannot confuse that fallback
  with a probe-bearing CAD minute. Tests pin the split
  (`cad_utilization_keeps_the_airtime_and_the_probe_fraction_apart`: busy 50 %
  against channel use 1 % on the same 60 s window), plus probe-only, boundary-frame,
  and unmeasured-row regressions. The API descriptions, `api.ts`, `NoisePanel.tsx`,
  `docs/web-api.md`, and `docs/INTEGRATE-noise.md` name the same arithmetic.

**The Overview card.** A second `/api/noise` poll (10 s, the same cadence the card's other reads keep;
the daemon's default 300 s window) feeds `busiestAir()` and one `StatCard`:
**the busiest slot's** `channel_util_pct`, its name and the caveat beside it. The
busiest, not a plan-wide sum, because a slot is a different air — a plan that
visits three of them is not listening to three channels at once, and a sum would
describe a receiver this daemon is not. A slot with no figure is skipped, never
read as 0 %. The figure is the **whole occupied air** (RX + TX, plus CRC airtime
when its length is known), matching firmware's channel number and the `/metrics`
chart's `use` line, not `busy + tx`,
which would double-count a dwell plan's RX. A lower-bound figure prints as
`≥ 1.3 %`, including `≥ 0.0 %` when the flag is true: the `≥` is the only way a
floor reads as a floor on a card with no sentence, and the em-dash rule still
holds when the daemon answers nothing. The
poll lives in `Dashboard` rather than inside `AirActivity` so the card and the
noise brief are **one read of one window** — `AirActivity` now takes the rows as a
prop, and the two surfaces on one page cannot describe two different windows.

**The rail gives its foot back.** The four session rows (`Theme`, `Install app`,
`Logout`, the build line) moved into a new **session bar** — a sticky row at the
top of `<main>`, right-aligned, above every page: `live` · **Theme** Auto/Dark/Light ·
**Install** · **Logout** · the build chip (hidden ≤1120 px). It is a session bar,
not a page header: the page head keeps owning the page's title and its controls,
which is why it sits *outside* `.main-inner` and the existing 62 px sticky
`.page-sticky` still pins under it. What is left in the rail is the run — brand,
nav, the mode control, the six counters — which is the rule the sidebar has been
held to since the last slimming, now carried to its end: a rail with a theme
picker in it is an app's chrome, and the operator's phone shape already had the
answer (the More sheet carries theme, Install, Logout, restart and stop). The bar
is **not rendered at the phone breakpoint**: a phone already gets the 54 px header
row and the More sheet, and a second copy would be two places to look. `Install`
answers only what a row can say — it renders when the browser offered a prompt and
otherwise says nothing, because the Safari/`http` explanation needs room to be
read and that room is the sheet. The build chip's click still opens **About this
build**, so no surface lost a feature.

Measured over CDP on a `backend = "sim"` run at 1440×900, 1366×768, 1280×720 and
1024×768: no horizontal overflow anywhere; the bar's own box is **69 px at 900 px
of height and 61 px at ≤800 px** (the density rule moves its own padding, never a
control), its inner row 52 px, and every clickable thing inside it exactly **44 px**
— the only shorter child is the `live` dot, which is a readout. `position: sticky`
with `top: 0` is verified by scrolling the page 1200 px: the bar stays at `y: 0`
with the page head gone past it. The rail's own fit, measured as its `scrollHeight`
and the bottom of its last block against the viewport: at **1440×900** nothing is
clipped (900 against 900, run card ending at 743 px, the live strip shown); at
**1366×768** and **1280×720** the short-height rule matches, so the strip is hidden
there too. At 1280×720 the shipped rail measures **720 against a 720 viewport —
overflow 0**, blocks summing to 687 px, the run card's bottom edge at **711 px**.
Reverting only the four padding/gap overrides puts it back to **753 px — 33 px of
overflow**, which is what the rule in `styles.css` takes back, chrome only; showing
the strip as well measures 879 px, so the strip's 114 px is the other half. What the
round did *not* do is shrink a control to buy room: every nav link and both run
buttons measure **44 px** at all three sizes. `live`, `Theme`, `Install` and `Logout`
are shown at every desk width and the version chip is the one item dropped under
1120 px; and no `.sidebar-foot` survives in the DOM or in a stylesheet. The live
figures came from **three rigs**, not a stub, each a different
honest answer at `/api/noise?window_s=60` read at one instant after four sends on
`LongFast` in each window: a **two-slot dwell** plan answered `longfast chutil 4.98,
tx_ms 2988, listened_ms 41 158, lower_bound true`, because ~31 % of the window
belonged to the other slot; the **same plan with `[relay] scan = "cad"`** answered
`chutil 4.98, tx_ms 2988, lower_bound true` as well — the airtime sum, not the probe
fraction, which stayed `busy_pct 0.0` over `115 141` probes because that is what
those probes found — while its `listened_ms` read tens of milliseconds rather than a
span: the CAD arm does credit each visit's tick, but at `speed = 20` one visit is
under a millisecond and the credit is whole ms. (CAD's floor marker is set by rule,
not read from that field.) A **one-slot** plan with
`rx_timeout_s = 0` — a radio that never left its air — answered
`chutil 4.98, lower_bound false, listened_ms 60 452`.

**The floor marker had to be made rare, or it meant nothing.** The first version
called a dwell row a floor whenever `watched + tx < window`, and on a real run
that was **always**: the condition store is bucketed per daemon second and a loop
tick longer than `WATCH_TICK_MAX` (250 ms) is dropped rather than truncated, so the
single-slot rig reported 119 620 of 120 000 ms and was still marked a floor.
`USAGE_EDGE_SLACK_MS` (1 000 ms — one bucket) is the tolerance: a larger gap is
unaccounted time (another slot's turn, an unattributable tick, or a radio gap),
and a smaller one only suppresses the marker; it is not proof of complete coverage.
That is what makes the plain-number case exist at all. A measured CAD row is a
floor by rule and ignores the tolerance: a probe cycle samples the air, so its RX
term is a floor whatever the accounting says. An unmeasured row has a null flag.

**A one-slot plan must not be told about a scan cycle it does not run.** Once the
slack made single-slot runs answer `lb false`, their *caveats* were still the
multi-slot sentences — "a time-sliced scan … a packet that starts while another
slot is being listened to", "this plan switches between slots" — on a file with one
slot. `ChannelCondition::view_plan` therefore takes `shared`, whether the **plan**
visits more than one air, and `Shared::condition_view` passes `slots.len() > 1`: it
cannot be inferred from the ring, because a one-slot plan and a radio whose adapter
went quiet both simply fail to accumulate time. A one-slot usage caveat now says
*this slot is the plan's only air; unwatched time is still unmeasured*, and the
cadence block prints the ring's actual watched percentage rather than claiming a
fixed 100 %. Pinned by `a_single_slot_plan_does_not_blame_a_scan_cycle_it_does_not_run`.

**Not claimed.** The lower-bound form is proven on `scan = "cad"` and dwell **sim**
runs — a CAD plan's RX half still has no on-air witness, because in the sim one node
cannot hear its own transmissions, so `occupied_ms` stays 0 and only the TX term
moves the number (the arithmetic itself is graded by the unit tests, not by this
rig). fadeface runs CAD, so its card is that witness once it has the image:
`channel_util_pct` is absent from an older daemon, in which case the Overview card
says `—`, because an unmeasured value is never 0 %.

**Follow-up — channel use is slot level only (operator: "the box with chutil …
an aggregated total of all the chutil? … best to keep that at the slot level").**
The top card was never an aggregate — `busiestAir()` picked the single busiest
slot and named it in the caption — but a plan-level card was not wanted. It is
gone from the Overview's stat grid. Channel use now lives **on each slot card**
under "Slots & identities" (a `channel use` line beside the duty-cycle line,
`≥` floor marker and em dash as everywhere else, the window and floor sentence
on hover), and the Live activity brief keeps its own per-slot column. The
`/slots` editor does not show it: a draft plan has no measurements, and the
card renders that line only when a caller supplies a usage row. On **Metrics**,
the Slots table gained a per-slot **Channel util** column reading the same
`/api/noise` answer the Channel conditions panel prints, over that panel's own
window (printed in the column header); the panel itself was already per-slot.
`utilWhy()` moved to `format.ts` so every surface prints the same floor sentence.
