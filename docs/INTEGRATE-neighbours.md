# Neighbour store → API/UI: the wiring hand-off

`crates/rr-daemon/src/neighbours.rs` is a stateful neighbour store: collected
nodeinfo/advert names, a relay (path-byte) table with metrics, candidate
resolution, a direct-only view, and restart persistence. This file records the
store's contract, what is **already wired**, what is **left**, and the semantics a
caller must not break. Written against the tree on 2026-11-29; line numbers move,
so each anchor is quoted too.

Scope of the store work: `neighbours.rs`, `crates/rustmesh-cli/src/ctl.rs`, and this
document. The wiring in `server.rs`/`web.rs`/`engine.rs`/`state.rs` landed
alongside it (another session) and is described here as it now stands.

**Status (2026-11-29, later the same day): the store, the engine feed,
persistence, the companion-socket `nodes` verb and `GET /api/nodes?direct_only=`
are done and green, and so is the SPA: `/nodes` (filter, relay table, candidate
wording, detail dialog) and the new `/map` page (its own reference is
`docs/web-api.md`, *The map*). §5's separate per-node route was deliberately **not**
built — the reason is recorded there — and §8 is the round's status against this
document's checklist.**

---

## 1. What is wired

| Where | Anchor | What it does |
| --- | --- | --- |
| `engine.rs` | `use crate::neighbours::{mc_id, mt_id, Table as Neighbours};` | `Table` is `pub type Table = Store`, so the pre-store call sites compiled unchanged. |
| `engine.rs` | `neighbours: Neighbours::new(cfg.neighbours.capacity, cfg.neighbours.ttl_s)` | One store per `Run`, owned by the scan loop. |
| `engine.rs` | `run.neighbours.note_mt(h.from, rssi, snr4, mt_hops(...), unix_now())` (in `handle_rx`, right after `RadioHeader::decode`) | The hearing: counters, `hops`, `rssi`/`snr4`/`snr_last4`. |
| `engine.rs` | `run.neighbours.note_mt_path(&h, rssi, snr4, unix_now())` (two lines below) | The header's `relay_node` byte → relay table + the sender's `via`. |
| `engine.rs` | `note_frame_cursor(run, id, seq, user)` → `note_seq` + `note_mt_name` | The snoop cursor of the frame, and the `User` name claim when the frame carried one. Called *after* the hearing, so a name never counts as a second frame. |
| `engine.rs` | `note_mc_advert(&key, &a, rssi, snr4, f.path_hops()…, now)` (`handle_mc`, `PT_ADVERT`) | Advert → row: name, kind, position, `advert_ts`, hops. Returns `fresh_node` for the log's `NEW`. |
| `engine.rs` | `run.neighbours.note_mc_path(&f, mc_origin.as_deref(), rssi, snr4, now)` | Every flood-path entry, at its position; attached to the origin only when the frame carried an identity (only an advert does — fact 19). |
| `engine.rs` | `s.set_neighbours(run.neighbours.rows())`, `s.set_relays(run.neighbours.relay_views())` in `push_views` | Both read halves, from one walk, each iteration. |
| `engine.rs` | `flush_state` → `neighbours: run.neighbours.snapshot(), store: run.neighbours.state()` | Both halves of persistence: the legacy array and the whole-table one. |
| `engine.rs` | `run.neighbours.load(st.neighbours, unix)` then `run.neighbours.restore(&st.store, unix)` | Restore order matters and is right: `load` first, `restore` merges over it by max/min, never sums, so reading the same facts twice is idempotent. |
| `state.rs` | `pub store: crate::neighbours::StoreState` (`#[serde(default)]`) | The one new state field; the old `neighbours` array is untouched. |
| `server.rs` | `neighbours: Mutex<Vec<NodeRow>>`, `relays: Mutex<Vec<RelayView>>`, `packet_cursor_for(seq) -> Option<PacketRef>` | The read view is the merged row, and a cursor is resolved against the ring that exists *now*. |
| `server.rs` | `"nodes"`: `direct_only` (bool **or** string, via `Direct::from_query`), `n`, then `name_packet`/`last_packet` per row, plus `relays[]` | One verb, extended rather than duplicated. |
| `web.rs` | `NodesQ { n, direct_only }`, 400 on an unparseable filter | `GET /api/nodes?direct_only=1\|ever\|0`. |
| `web/openapi.rs` | `Neighbour` (with `short_name`, `name_packet`, …), `Relay`, `Candidate` | The contract, checked against `ROUTES` by a test. |
| `rmesh` | `ctl nodes --table` | Column view; every field is read out of the reply, so it printed `short_name`/`via` the day the daemon answered them and `-` before. |

Verified by `timeout 900 cargo test -q -p rr-daemon --bin rustrepeater neighbours`
(21 tests) and the whole binary's suite.

---

## 2. The types, and what each field means to a reader

`Neighbour` is the **hearing** row, serialised as before — the `[state]` file's
`neighbours` array and `ctl nodes` read it unchanged.

```rust
pub struct Neighbour { id, proto, name, kind, heard, last_seen, rssi, snr4,
                       lat, lon, hops, direct_seen }
```

* `hops` — relays on the **most recent** frame. `Some(0)` = we heard it ourselves.
  `None` = no frame from it carried a hop pair we could interpret. The last
  frame's count, not the best ever, because "can I reach it now" is the question.
* `direct_seen` — last zero-relay hear (`0` = never).
* `rssi` — the **last** frame's level; `snr4` — the **best ever** (dB × 4).

Everything a *packet* announced lives in `NodeExtra` (all `#[serde(default)]`, so
a file written before it existed loads):

| Field | Meaning |
| --- | --- |
| `short_name` | `User.short_name`. MeshCore publishes none → stays absent. |
| `first_seen` | First hearing we can date. **`0` = "not observed"**, not 1970. |
| `name_source` | `"meshtastic-nodeinfo"` / `"meshcore-advert"` / absent. A name with no source is a name nobody can check. |
| `name_seq` | Snoop cursor of the packet the name came from. |
| `last_seq` | Snoop cursor of the last frame heard *from* this node. |
| `direct_heard` / `relayed_heard` / `hops_unknown_heard` | The split of `heard`. For hearings this store counted, `heard == direct + relayed + unknown`; a row restored from a file that predates the split keeps `heard` with the split at zero. |
| `hw_model`, `mt_role` | `User.hw_model` / `User.role`, as published. Spell `mt_role` with `rustmesh_meshtastic::nodeinfo::role_name`. |
| `via` | Relay/path bytes seen in front of this node's frames, order first seen, raw `u8`. |
| `snr_last4` | The **last** frame's SNR (dB × 4) — the contract's `snr`, where `Neighbour::snr4` is `best_snr`. A failed `GetPacketStatus` moves neither. |
| `advert_ts` | Newest MeshCore advert timestamp seen (peers drop a re-advert that is not strictly newer — fact 23). |

`NodeRow` is what a reader gets: `Neighbour` and `NodeExtra` **flattened into one
object** (`#[serde(flatten)]`), plus three values derived from them — `node` (the
hex id), `direct` (`hops == Some(0)`), `infrastructure` (the node calls itself a
router/repeater). They are recomputed whenever a row is built or restored, so a
state file cannot smuggle in a `direct` that disagrees with the row under it.

The relay side:

* `Relay` — one observed byte on one airframe: `byte`, `proto`, `heard`,
  `first_seen`, `last_seen`, `positions[]`, `rssi` (last frame that carried it),
  `snr4` (best).
* `RelayView` — a `Relay` with `candidates[]` resolved and `unnamed_matches`.
  This is the `relays[]` row of `/api/nodes`; `byte` is already two lowercase hex
  digits and the positions field is `hops_positions`.
* `Candidate` — `node`, `id`, `protocol`, `name`, `short_name`, `infrastructure`,
  `hops`, `rssi`, `snr4`, `last_seen`, `matched` (`"prefix"` / `"suffix"`).

---

## 3. Names at the boundary

`docs/TODO.md` §"API contract for tasks 1–4" is the operator's spelling; the
struct fields are the storage names, and `NodeRow`'s serialisation is the storage
one (the state file and `ctl nodes` use it). Where they differ:

| Contract | From | Note |
| --- | --- | --- |
| `protocol` | `Neighbour::proto` | renamed at the boundary |
| `node` | `NodeRow::node` | hex, no `mt:`/`mc:` |
| `first_seen` | `extra.first_seen` | `0` = not observed → answer `null` |
| `snr` | `extra.snr_last4` | last frame — this is why the field exists |
| `best_snr` | `snr4` | best ever |
| `rssi` | `rssi` | last frame |
| `last_seq` / `last_packet` | `extra.last_seq` → `Shared::packet_cursor_for` | the reply carries the resolved `PacketRef` |
| `name_seq` / `name_packet` | `extra.name_seq` → `packet_cursor_for` | ditto |
| `relays[].byte/protocol/heard/first_seen/last_seen/hops_positions/candidates/unnamed_matches` | `RelayView` | already the contract's names |

`last_seq`/`name_seq` are **cursors, not links**. `Store::restore` clears both on
every row, because a cursor from a previous process names a packet this run's ring
never held; `packet_cursor_for` answers `None` when the ring has evicted it, which
is why the API fields are `name_packet`/`last_packet` and nullable.
`Shared::snoop_latest(|e| …)` is there for "the newest row this node was in" when
a caller has no cursor.

`direct_only` "says so in the row count": the reply carries `count` (rows
returned) and the total before the filter, and echoes the filter.

---

## 4. Persistence

* `StoreState { nodes, relays }` is a superset of the old `neighbours` array: an
  old file loads into it (every field defaults), and a new file still loads into
  the old array (serde ignores what it doesn't know). Both directions are tested
  (`an_old_shaped_state_payload_still_loads`).
* `restore` merges by max/min — never sums — so the same file read twice is a
  no-op (`restoring_the_same_file_twice_does_not_double_the_counts`), takes
  `hops`/`snr_last4` from whichever row saw the **newer** frame, `snr4` as a max,
  `first_seen` as the smaller nonzero, and keeps a name it already holds (this
  run may have heard a newer announcement than the file's).
* `restore` clears `last_seq`/`name_seq` (§3) and prunes. A row with
  `last_seen == 0` is kept: it is a restored row this run has not heard, and
  pruning it would delete the name it carries.

---

## 5. Closed instead of built: `GET /api/neighbours/node/<node>`

This section asked for a second route — one row by node id, for the detail page —
and it was **not** built, deliberately, once the detail page turned out to be a
dialog over a row the client is already holding. `/nodes`, `/snoop` and `/map` all
open the same `PacketViewerDialog`, and the row each of them opens it from already
carries `name_packet` and `last_packet`. A route that answers one row of a table the
same client just fetched would have to be kept byte-identical to that table by
discipline rather than by construction, and the two-shapes-slowly-drift problem is
the exact failure this project keeps documenting. So the row *is* the detail, and the
packet links in it are the detail page.

What is actually in the ring is decided once: `server` resolves both cursors against
the snoop ring when it builds the rows, so an evicted packet is `null` in the same
call that produced the row, and the page renders no button rather than pointing at
nothing. `GET /api/snoop/packet/<seq>` is the surface that reads a packet, and a
`404 aged_out` from it names the oldest cursor still held — which is the only place
"this frame is gone" can honestly be said.

Consequently `node_row`, `by_node`, `best_candidate` and `direct_rows` — the helpers
this document listed as "no caller in the binary yet" — are **gone**, and
`#![allow(dead_code)]` at the top of `neighbours.rs` with them. `candidates`,
`unnamed_matches`, `byte_matches` and `resolve` stayed, because `relay_views` calls
them: that is where `matched` (Meshtastic suffix / MeshCore prefix, fact 29) and
`unnamed_matches` come from, and both exist so a candidate list can say *how* it
guessed rather than presenting a one-byte match as an identity.

---

## 6. Rules a caller must not break

These are the store's invariants; a view that "helpfully" fixes them is the bug.

1. **A name is a claim.** Meshtastic `User` is not verified against the packet
   key; a MeshCore advert's signature is not verified on RX (facts 19/23). Print
   the name and its `name_source`; never render a name as an identity.
2. **A blank claim never overwrote a name**, and the store will not: a row's name
   only ever came from a non-blank announcement. `NameUpdate::mismatch` is the
   case where an announcement named a *different* node number than the header
   sent it from (`Some(0)` = the payload named no readable node number) — the
   name still went to the header's node, which is what every client does.
3. **`direct` is about the frame, not the node.** `hops == Some(0)` means *this
   antenna* heard the last frame with no relay in front of it. Label it "heard
   direct", never "in range". `Direct::EverHeard` (`direct_seen > 0`) is the
   historical question and a different set. `Direct::matches` is public because
   `server.rs`'s filter uses it — the predicate lives in one place on purpose.
4. **A relay byte is not a node.** MeshCore's byte is the **leading** byte of a
   node id (fact 29), Meshtastic's `relay_node` the **low** byte — hence
   `Match::Prefix`/`Suffix`, hence `candidates(byte, proto)` needs the airframe.
   A list is always *candidates*; empty `candidates` with `unnamed_matches > 0`
   means "N nodes match this byte and none has ever announced a name", which is
   an answer, not a gap. Never fill a relay row with a name the daemon did not
   observe.
5. **Unknown is not zero.** `hops: null` ≠ 0; a failed `GetPacketStatus` left
   `rssi`/`snr4`/`snr_last4` alone rather than writing 0 dBm; `first_seen == 0`
   means "not observed"; absent `advert_ts` means "no advert", not epoch.
6. **`heard` splits three ways**, and the third term is real: a header whose hop
   pair made no sense is neither direct nor relayed. A UI that computes
   `relayed = heard − direct` will disagree with the store.
7. **`infrastructure` is what the node published** (MT `User.role` ∈ ROUTER /
   REPEATER / ROUTER_LATE; MC a repeater advert — a `room` is deliberately not
   infrastructure). It is the first tie-break in the candidate ranking, then cost
   (`hops − snr_db/8`, unknown hops worst, unknown SNR 0 dB), then recency:
   ramble's `infraFirstComparator`, `RelayLabeling.kt:29-33`.

---

## 7. Tests in `neighbours.rs` and what each one pins

| Test | Pins |
| --- | --- |
| `a_name_survives_a_restart_through_the_state_file` | the operator's ask, literally: name + source + short name + `first_seen` across both persistence paths, and the cursors *not* surviving |
| `restoring_the_same_file_twice_does_not_double_the_counts` | merge is max/min, never sum |
| `an_old_shaped_state_payload_still_loads` | a pre-`NodeExtra` file, and `{}` / empty arrays |
| `a_blank_announcement_never_overwrites_a_name` | rules 1–2, including whitespace-only |
| `a_name_is_not_a_second_frame_heard` | `note_*_name` never bumps `heard` |
| `an_announcement_about_another_node_is_reported_not_adopted` | `NameUpdate::mismatch`, incl. `Some(0)` |
| `a_captured_repeater_byte_resolves_to_a_captured_node` | `0xb4` → `b40142` "🦊 Corruptedstack Rep", from the **real** frames in `examples/airframes-live.hexl`, plus `relay_views`, `best_candidate`, `by_node` |
| `a_meshtastic_relay_byte_is_the_low_byte_of_a_node_id` | suffix rule, `via`, named vs `unnamed_matches` |
| `a_shared_byte_prefers_the_node_that_calls_itself_infrastructure` | the three-level ranking, cost tie → recency |
| `the_direct_filter_partitions_exactly_on_zero_relays` | `heard == direct + relayed + unknown` for every row; `direct` is the row |
| `a_relayed_copy_does_not_erase_that_we_heard_the_node_itself` | `hops` is last-frame, `direct_seen` keeps the other half |
| `a_failed_radio_read_keeps_the_last_real_measurement` | rule 5 for `rssi`/`snr4` |
| `a_rows_last_snr_and_best_snr_are_two_different_facts` | `snr` vs `best_snr`, and which one a restore moves |
| `mt_and_mc_coexist_and_prune`, `cap_evicts_stalest`, `mc_rows_key_on_the_advertised_node`, `a_name_on_an_unknown_node_creates_a_row_that_claims_nothing_more` | capacity, TTL, MC keying |

Fixtures are captured air, not invented bytes: `CAPTURED_ADVERT` (`11 00 b4 …`),
`CAPTURED_STAMPED_TEXT` (`15 01 b4 4d …`), `CAPTURED_OURS_RELAYED`
(`11 01 b4 7d 1b 09 …`).

---

## 8. Status of this hand-off (2026-11-29)

1. **Not built, on purpose** — §5. `#![allow(dead_code)]` is gone from
   `neighbours.rs`, along with the four helpers that only that route would have
   called.
2. **Landed in the SPA.** `/nodes` filters on `direct_only=1` and prints the
   daemon's own `direct_rule` sentence rather than describing the filter itself;
   the relay table is `relays[]` with its `candidates[]`, each labelled with
   `matched`, and `candidates: []` with `unnamed_matches > 0` renders as
   "N more nodes match this byte, none has announced a name". The two packet links
   are `last_packet` / `name_packet` and a `null` renders as no button at all,
   because the daemon said it no longer holds that frame. Rows and map markers both
   open the same dialog.
3. **Left alone.** The four `..Default::default()` test literals are still there:
   `cargo clippy --workspace --all-targets` does not flag them (`needless_update`
   does not fire on those structs), so the note here was wrong about the lint, and
   an unnecessary-but-harmless literal in a test is not worth touching a file for.
4. **Already true.** `rmesh ctl nodes --table` reads fields out of the reply, so
   `hops`, `direct_seen` and `via` reached the table with no change — and an
   unreadable hop pair prints `?`, not `0`, because "we could not read it" is not
   "it was direct".
