# UI audit — wording, UX, pleasingness

**Date:** 2026-12-09 · **Scope:** every routed page (`/`, `/events`, `/snoop`, `/scan`, `/metrics`, `/nodes`, `/map`, `/tx`, `/slots`, `/channels`, `/config`) and the shell (sidebar, tab bar, More sheet, auth gate) — all 35 components, plus the API shapes behind them.
**Method:** full-string inventory of every user-facing string (JSX text, placeholders, `title`/`aria-label`/help bodies), cross-checks against `docs/web-api.md`, rendered against a live `backend = "sim"` run (`http://127.0.0.1:8099`, 1440×900 and 390×844), screenshots of all 11 routes, and a check for horizontal overflow (none found on either width).

## Verdict

**Status (2026-12-09): implemented.** All P1 items and the P2 sweep landed the same day; `tools/ui-copy-lint.mjs` measures the result (footers 5→0, >25-word strings 37→13, all remaining ones are multi-clause data readouts that earned their length). P1 fixes: null `server_port` row, `msTrim` on the CAD preamble, radio word omitted ≤2 chars, zero-collapsed funnel captions (Overview + Metrics). The per-page table below is the **as-audited** state, kept as the before-record; the contract the sweep applied is restated in AGENTS.md ("The wording sweep landed 2026-12-09").

**Follow-up (2026-12-11): `/config` regrouped.** Operator ask: show only the
settings they touch, fold the rest. Open: the plan rows they read (device,
scan, channels, MeshCore relay, broadcasts), the Slots table, the bus, the
credential — every control that is the only writer of its setting stays in
the open group. One `Advanced — editor, plan detail, sockets` disclosure,
closed by default, holds the paste-TOML editor, the tuning and model rows,
the state path and the socket row. Nothing removed, no route moved; jump
buttons now point at the pages that own slots and channels. Copy-lint holds
at 13 long strings; the closed disclosure paints nothing and the page is
overflow-free at 320/360/390 px (CDP, 2026-12-11).

**Two bugs are confirmed and worth fixing first** (see P1). Everything else is copy discipline plus a few layout/usability wins.

---

## P1 — fix now (confirmed)

### 1. Config page prints `127.0.0.1:null`
`ConfigPage.tsx` → `Server` row: `127.0.0.1:${eff.server_port} · web ${eff.web_listen ?? "disabled"}`.
`/api/config/effective` answers `server_port: null` (this bench, and presumably any run without a companion socket), so the page reads **"127.0.0.1:null · web 0.0.0.0:8099"** — confirmed on screen.
**Fix:** render `server_port == null` as `"—"` / "no companion socket"; same for the `/api/status` `radio` side if absent. **Effort: S.**

### 2. Config page prints a raw float preamble
`ConfigPage.tsx` → `CAD plan` row: `fits (${eff.cad.shortest_preamble_ms} ms preamble)`.
Live answer: **`fits (131.1000010351562 ms preamble)`** — confirmed on screen. The daemon answers an unrounded float.
**Fix:** round to 1 decimal client-side (`Math.round(… * 10) / 10`, or `.toFixed(1)`). **Effort: S.**

### 3. Overview summary truncates to a 1-character radio name
`Dashboard.tsx` → subtitle `{data.radio} · {mode} · up …`. This bench answers `radio: "a"` (config has no `[radio] name`), so the page head reads **"a · relaying · up 3 h 6 min"** — confirmed on screen and at 390 px. Not a code bug; the page just presents an empty-ish fact badly.
**Fix:** if `data.radio` is empty or ≤2 chars, omit it (e.g. `relaying · up 3 h 6 min`). **Effort: S.**

### 4. Home-page captions read as filler when the numbers are zero
The TX stat caption is `"0 failed · 0 yielded to another node · 0 duplicates · 0 not ours to repeat"` — a four-term funnel that is impressive *with* traffic and is, at zero, an empty sentence. `Airframes` at Metrics shows `"Meshtastic / MeshCore · 0 never parsed"` for the same reason.
**Fix:** when every term is 0, collapse the caption to one short line ("nothing transmitted yet"); keep the funnel only once there is something to funnel. **Effort: S–M.**

---

## P2 — the wordiness sweep (the actual ask)

### Structural causes

**(a) Null-as-sentence.** The design rule "a null is always given a sentence, never a dash" (`IdentityCard.tsx`: `nodeIdAbsence`, `slotAbsence`, `nextAbsence`, `publicKeyAbsence`, `slotAbsence`; `NodesPage`: `count`, `level`, `agoOrNever`) is defensible for data cells, but it is applied to *badges and chips*, so an empty card fills with prose. The page's zero state is 6–10 sentences long.

**(b) Help disclosure on every page.** 10 of 11 routes have a `Help` `<details>` in the head, and most carry 1–3 long paragraphs (`SnoopPage` help ¶2 is 3 sentences; `NodesPage` p1 + `DIRECT_VS_EVER` + `CLAIM_NOTE` is ~5 sentences; `MapPage` help + note is ~8 sentences across head and footer; `MetricsPage` `PAGE_HELP` is 2 paragraphs; `TxPage` `pubNote()` is 4 disclosure bodies).

**(c) Footer reader-note paragraph.** Every page ends with "reader note" prose: SlotsPage (`slots are the only keys this page rewrites…`), channelsPage (`Every action here is POST … it writes the file …`), MapPage (`Tiles are fetched by this browser…`), ScanPage (`A quiet result is this run's sampling…`), SnoopPage (empty-state paragraph + notices), EventsConsole (help ¶2), MetricsPage (footer: `Since the run started: …`), ConfigPage (placeholder example is good, but the editor intro is 3 lines), NodesPage (footer), ChannelsPage (footer), TxPage (receipt tail). In total ~35 sentences of footer prose across 11 pages.

**(d) The same rule repeated in head, help, empty state and footer.** E.g. SlotsPage says "nothing is written until you apply" in the head help, the empty hint, the `LIMIT_NOTE`, the sticky-bar caption and the footer — five times. ChannelsPage says key-is-never-read-back in the help ¶2, the empty state, the Add panel ¶, the Key dialog, the `Set key…` title and the row `title` attributes — at least seven times.

**(e) 11-word and longer sentences with semicolons.** Samples of the worst:
- `ScanPage`: "Which presets show activity near this radio, and what could you try? A scan is receiver-only: nothing transmits." (28 words, two questions)
- `MapPage` tile-failure notice: "The browser could not fetch tiles from tile.openstreetmap.org. The markers are still there — the map, not the tiles, is what the daemon answers — so this is a route to that host from *the machine showing this page*, not a problem with the radio. Tiles can be switched off below." (~70 words)
- `NodesPage` empty state: "Before concluding the air is silent, ask for All nodes — and remember silence on one side of a link is not evidence." (~30 words)
- `MetricsPage` short-ring notice: "The ring holds N of the M minutes asked for (capacity C). The rest of the window is drawn as zeros — that is a young run, not an hour that was quiet." (~45 words)
- `FirstRun` credential step: "This listener answers on 0.0.0.0:8099, so anyone who can reach that port can put a carrier on this radio. The password is the only credential it has." (~40 words)
- `IdentityCard` not-armed reason: "On in the file. Not armed: this radio in the fabric is not the one that slot schedules." (~30 words, jargon)
- `ConfigPage` candidate intro: "Paste candidate TOML to check or apply it. Applying rewrites the file on disk; the running loop keeps what it armed until it is restarted (the Run card switches mode; the Slots page offers the restart after a write)." (~50 words)

### Recommended copy rules (the sweep)

1. **One sentence per element.** Head summary = what this page shows; help = how to read it; footer = nothing (the footer rule is deleted).
2. **Null = one short tag, never a sentence.** "not measured" / "no key" / "off" — a chip, never a sentence. The one place a sentence is earned is a *why* a reader is blocked on.
3. **Drop the reader-note footer** on all 11 pages; keep at most the 1–2 rules that are genuinely load-bearing (e.g. "A key is write-only here"), moved into the help disclosure.
4. **Kill duplicated rules.** Key-is-write-only once (help), restart-is-required once (outcome notice), "silence is not evidence" once (empty state).
5. **Answers-first.** Sentences should read "what this is / where it goes / what's missing" in that order, not "because the rule is".

**Priority: P2. Effort: L** (mostly copy edits — but ~35 distinct strings across 11 pages; realistic 2–3 days with verification passes, or ~1 day for the worst 5 pages).

---

## P3 — per-page observations

| Page | Observation | P | E |
|------|-------------|---|---|
| Overview | FirstRun checklist: 4 steps × 2-sentence bodies. First step "Set an admin password" body is 2 sentences incl. the listener address — move address to a chip. TX caption funnel collapses at 0 (see P1.4). | P2 | M |
| Overview | `IdentityCard`: intro + "How this works" + per-half chips + 6–7 facts + outcome notice. Information-rich but dense — collapse `advert type`, `role`, `channel` into chips; keep `node id`, `public key`, `key path` as lines. | P2 | M |
| Overview | Runtime policy table: `Role` row note is 2 sentences; `MeshCore adverts` note duplicates the card above. Shorten notes to fragments. | P2 | S |
| Live events | Live strip duplicates AirActivity's lamps (both pulse on the same kinds). Help ¶2 is 3 sentences; the strip is already self-explanatory. | P2 | S |
| Live events | Toolbar chips + follow button + Clear + Re-sync: 4 controls + 2 titles. The follow/clear titles at 130–160 chars are too long (they're tooltips for 4px font, but still read as blurbs). | P3 | S |
| Snoop | Help ¶2 (3 sentences), offline notice (2), lag notice (2), empty state (2 long), follow-button titles (up to 3 sentences). Heaviest copy page after Nodes. | P2 | M |
| Snoop | "newest first · N in view · M decrypted" sub-line: redundant with the section head's `<h2>Heard traffic</h2>` + filter bar. Fold into one line. | P3 | S |
| Scan | Summary 2 sentences; idle card + running card + notices + all-noise paragraph + empty-found (4 variants) + quiet disclosure + raw-combination disclosure + footer — 10 prose blocks. The 4-variant `emptyFound()` is over-engineered; 2 would do. | P2 | M |
| Scan | "Use in a slot" chip on every row + noise-floor badge title with 40-word tooltip. Move tooltip to help. | P3 | S |
| Metrics | Five sections (Heard / Sent / Why quiet / Slots / Channel condition) each with chart cards whose notes repeat their sibling cards' facts ("frames == mt + mc + crc · peak X · …"). Too many sections; merge "Why a chart is quiet" into the Heard/Sent cards. | P2 | M |
| Metrics | Stat-card `n` captions: "frames an armed channel opened", "0 of 60 min active" — repetitive nouns. "Airframes 0/0" row is meaningless at zero. | P3 | S |
| Nodes | Help p1 (`Direct` verdict) + `DIRECT_VS_EVER` + `CLAIM_NOTE` + `RELAY_NOTE` + 4 tally badges + filter note + truncation + direct-first-with-nothing note + empty state + footer — **the most wordy page**. | P1 | L |
| Nodes | Subtitle "ordered newest hear first, most hearings as the tie-break, direct nodes first" is a clause stack. Use "Newest hear first · direct first". | P2 | S |
| Nodes | 4-state direct verdict with full-sentence titles ("This daemon did not answer `direct`: it predates the field…") — too long. Shorten to "unknown — this daemon answered no `direct` field". | P2 | S |
| Nodes | NodeDetailDialog: 3 fact sections each with 5–8 lines + footnotes. The `no RSSI` line is 70 words. Collapse to chips; footnote once. | P2 | M |
| Map | Side panel "No node selected" + "Nothing to plot" + `NodePlace` with 12 rows + "How to read a position" disclosure + 4-sentence map note + tile-failure notice (70 words). Very chatty for a map. | P2 | M |
| Map | `nameShort`, `nameSourceText`, `nameSourceShort`, `matchedText`, `protoWord`: 5 separate spellings of the same name-source fact (see cross-file note). Single source. | P2 | M |
| Tx | Receipt notice is 3 paragraphs + 3 headline variants. The 200-char counter line ("· Ctrl/⌘ + Enter sends") is fine; the receipt tail "Queued is not sent yet: the queue drains between dwells, and TX flashes in the console when it does" is a 2-sentence disclosure. Shorten. | P2 | S |
| Tx | `pubNote()` 4 disclosure bodies with 60–90 words each. The `LongFast`/`Public` story is real but belongs in one disclosure, not per-config-branch. | P2 | M |
| Tx | Monitor notice duplicates the Run card + FirstRun: "Switch to relaying in the Run card (More ▸ Run on a phone)." | P3 | S |
| Slots | 5 different "nothing is written" statements (see structural cause d). The `head` help + `LIMIT_NOTE` + empty hint + sticky bar + footer all carry it. | P2 | S |
| Slots | 4-state `Diff`/`PerSlotDerived` + `as written` strip + `Advanced` disclosure (30+ fields with hints) — a 1000-line editor. Fine to keep, but the per-field `title` tooltips repeat the disclosure text. Trim to 1 hint per field. | P2 | M |
| Slots | "51 slot(s)" / "all regions — 51 presets" — `(s)` + `/` everywhere is fine but the count in the chip row is noise. | P3 | S |
| Channels | Help ¶2 (3 sentences) + empty state + restart banner + Add panel ¶ + KeyDialog note + ConfirmPanel 4 lines + footer + keynote — the key rule (`write-only`, `restart`) stated 7+ times. | P1 | M |
| Channels | `LOOPBACK_HINT` is a 40-word tooltip on a 403. Move to a 2-line error. | P2 | S |
| Channels | `BuiltInChannels` card: paragraph + table + disclosure = ~120 words. | P2 | S |
| Config | `SUMMARY` + help ¶1/¶2 + 5 section headers + 13 rows + candidate intro (50 words) + textarea example (good) + `Show the redacted file` disclosure. | P2 | M |
| Config | `MqttPanel` (on this page): 10+ fields with `not in file` tags + `About this card` + broker password confirm = dense. | P2 | M |
| Config | `NoisePanel` (on this page): 5 blocks (`Floor`, `Cadence`, `Use`, `slot blocks`, `NoiseBrief`) with h3 + readout + terms + caveats each. | P2 | M |
| First Run | 4 steps, 2-sentence bodies each. Override: 1 sentence per step + a chip-level status. Keep the credential step's listener address (it's the one risky one) but shorten to one sentence. | P2 | M |
| Shell / nav | Tabs: 4 tabs + More, fine. Sidebar: nav + RunControls + SidebarMetrics + ThemePicker + InstallApp + Logout + Live badge — 6+ zones. The live metrics strip duplicates /metrics and / — consider dropping the strip or moving it to a popover. | P3 | M |
| Shell / auth | Auth gate: 4 sentences + held-credential block. The held badge sentence "held: admin password" is fine. | OK | — |
| Shell / PWA | InstallApp manual path is 3 sentences + long https note. Shorten. | P2 | S |

---

## Priority & effort summary

| Priority | Item | Effort |
|----------|------|--------|
| **P1** | Config page: `127.0.0.1:null` | S |
| **P1** | Config page: CAD preamble float | S |
| **P1** | Overview: 1-char radio name in subtitle | S |
| **P1** | Overview/Metrics: zero-number captions read as filler | S–M |
| **P1** | Nodes page copy sweep (most wordy page) | L |
| **P1** | Channels page copy sweep (key rule repeated 7×) | M |
| **P2** | Structural rules (a)–(e): one sentence/element, null-as-chip, no footers, single-source rules, answers-first | L |
| **P2** | Page-by-page trim pass (12 pages, ~2 sentences each) | M–L |
| **P3** | Layout/info-architecture leftovers (live strip, section merges, 5 spellings of name-source) | M |

**Total estimate: ~1 week of copy editing + verification (2–3 days P1+P2, 1–2 days layout, 2–3 days QA pass).** Not a rewrite — no component redesign needed; every page is structurally sound.

---

## What works well (don't break)

- **Honest refusal handling** — refusals carry the daemon's own sentence verbatim and the page says what is missing; nothing is paraphrased away. This is the single best wording principle in the UI and the standard to hold the rest to.
- **"Written, not sent" semantics** — config writes say what they will arm (`Takes effect at the next restart`) — never "saved".
- **Empty states are never a blank** — every zero state carries *why* or *what to try* ("ask for All nodes", "this is this run's sampling, never proof a preset is unused"). Honest but over-long (P2).
- **Null-as-chip discipline in tables** — `—` with no number, `not measured`, `unknown` — consistent and honest.
- **The two-palette, token-contract design** — consistent, no overflow at 320/1440 px, no overlap at 390 px, measured and documented in `AGENTS.md`.
- **Mobile shell** — tab bar + More sheet, no wrapped rail, `--tabbar-h` reserved; verified at 390×844.
- **Help is always a collapsed `<details>`** — the page head stays clean when the help is closed. Keep this convention.

## Method / evidence

- Inventory: `ui/src/**` 35 components + hooks + `api.ts` + `nav.ts` + `router.tsx` + `live.ts` + `format.ts` + `theme.ts` + `authStore.ts` + `pwa.ts`.
- Rendered against live `backend = "sim"` daemon on `0.0.0.0:8099` (`rustrepeater bench (sim)`, 1 slot, 0 traffic). Screenshots of all 11 routes at 1440×900 and /, /events, /snoop, /nodes, /tx, /slots, /channels, /config, /scan, /metrics, /map.
- Confirmed-in-browser defects (P1.1–P1.3): `config` page Server row and CAD row, Overview subtitle.
- Known data quirks (not UI bugs): `radio: "a"`, `server_port: null`, `events: 10` (0 this run), `CAD shortest_preamble_ms: 131.1000010351562` — all reported as answers, not inferred.

## Round of 2026-12-12 — the rules the operator set by name

The ask was one sentence — *"audit everything and shorten everything: I prefer words
instead of sentences"* — plus five named strings to delete or rewrite. What it settled,
beyond the sweep rules above:

| Rule | Why it is a rule and not a taste |
| --- | --- |
| **A setting that belongs to a protocol is labelled with the protocol, once, in the heading** — `Meshtastic` / `MeshCore`, not `Mesh protocol` on ten fields inside one card | Two cards with the same five fields are only distinguishable by their title; a field label repeating the card's name is the sentence the reader already read |
| **A value the daemon is already using is shown, never blanked** — a field with no slice value is seeded from `mqtt_effective` | An empty input over a working value reads as "nothing is configured", which is the lie this UI's rules forbid; the *unset* case is shown in the chips of `Defaults both inherit` instead |
| **A chip beats a sentence where the reader is not blocked** — `Encrypted on channel LongFast`, `no password`, `unknown`, `off` | The 2026-12-09 rule extended: the snoop feed and the bus card were still writing full clauses for facts a word carries |
| **The daemon's own strings are copy too** — `default_channel.*.note` was the longest sentence on `/channels` and lives in `config_api.rs` | Shortening a page can end in a page that still prints the daemon's paragraph. The two notes are asserted **together** because their difference (tried on *any* unclaimed hash vs *one* hash) is the fact they exist to carry |
| **A menu is not a limit** — presets start at 3 h, the typed field accepts from `interval_route_min_s` | A picker that offers 3 h and then refuses 900 s is a dead button, and a file that says 900 s is a *working* file. A file faster than the menu is stated once (`File says 15 m — faster than this picker.`) and nothing is pre-selected |
| **Nothing on the page may imply a control exists that does not** — three URL fields became two, because the third wrote a key no protocol reads alone | The operator's "not three" was correct: the shared field was real, and its meaning ("both, unless a slice overrides") was a paragraph |

**Deleted outright** (each had a heading, a badge or the field's own `placeholder`
carrying the fact already): `Credential: the password stored in the file — never read
back. Set it in the card above.`, `set by this block`, ` — a type, not a role`,
`carried by the id above`, `blank = the shared broker`, `the floor this route refuses`,
`The defaults both protocols share…` as a paragraph.

**Grading traps worth repeating**: a page that renders nothing at `heard 0` cannot
grade its own copy — grep the **shipped bundle** (`assets/index-*.js` served by the
daemon) for the strings instead of the rendered DOM; and a screenshot taken with a CDP
`clip` outside the viewport photographs blank, so `scrollIntoView` first (a 676-byte PNG
is that bug, not a broken card).

**And one about *which* bundle.** Grepping a served bundle and concluding the deploy
shipped old copy is wrong twice over when the URL you used is not the one you think:
the first post-deploy check read a stale local file and then a truncated fetch, and
both "proved" the old strings were still there. The check that means something is a
**hash comparison** — `sha256sum ui/dist/assets/index-*.js` against the same bytes
fetched from the container — and then the string greps on those bytes. After the
2026-12-12 redeploy both hashes are `e9063f5a16ef…` and the new strings are present,
the deleted ones absent.

**Numbers**: `tools/ui-copy-lint.mjs` **footers 0, long strings 10** — from 5 footers
and 37 long strings when the 2026-12-09 audit began. The remaining ten are regex false
positives on `protocol === "meshtastic"`-style expressions, which the counter reads as
prose.
