# rustrepeater UI

The dashboard that rides on the daemon's HTTP API: a dark/light teal-amber SPA
served by the daemon itself — `cargo run -p rr-daemon` serves the built
bundle directly, with no web server to run.

## Stack

Vite + React + TypeScript, hand-rolled CSS design system (`src/styles.css` for
the desktop shell, `src/styles/shell.css` for the phone one), `lucide-react`
icons. No component kit, no router library — eleven routes over a hashless
history API, all defined in `src/nav.ts` so the sidebar, the phone tab bar and
the More sheet cannot disagree about them.

## Shell: desktop and phone

Above 760 px the shell is the familiar 240 px sidebar beside a scrolling
`.main`. At or below 760 px it becomes the **phone shape**: a 54 px sticky header
row (mark, wordmark, one status dot, one `…` button) over the page, a painted
bottom **tab bar** with four sections — Overview, Events, Snoop, Nodes — plus
More, and a **More sheet** holding the other seven sections, `RunControls` and
the credential line. `--tabbar-h` is reserved as the page's bottom padding, so
no page's last card sits under the bar, and a route outside the four tabs lights
More rather than no tab at all.

## Installable app (PWA)

`public/manifest.webmanifest` + `public/sw.js` + `src/pwa.ts` make it
installable. `display: standalone`, icons generated from `favicon.svg` (192 and
512 `any`, one 512 maskable), four shortcuts; the worker is registered after
hydration and dev builds skip it.

The worker **never touches `/api/*`**: a cached status document read as "now" is
the one lie this UI forbids, so the API is always the network's. It is
network-first on navigations, cache-first on hashed `/assets/*`,
stale-while-revalidate on the named static files, and answers a readable 503 for
a navigation with no shell. The daemon serves both PWA files `no-cache`, and the
manifest as `application/manifest+json` (`crates/rr-daemon/src/web/assets.rs`,
pinned by tests that parse the manifest and resolve every icon it names).

**The install boundary is the browser's, not this page's.** Chromium offers
`beforeinstallprompt` only on a **secure context**, so a dashboard opened from a
LAN as `http://192.0.2.10:8099/` cannot be installed however complete the manifest
is — put it behind `https` (a TLS proxy or the container's terminator) or open it
on `localhost`. Safari has no prompt event at all: iOS is Share ▸ Add to Home
Screen, mac Safari is File ▸ Add to Dock. The sheet says which case applies
instead of rendering a button that does nothing.

To exercise the PWA locally (installable, and the service worker registers):

```sh
cd ui && npm run build
cd .. && cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.web.toml
# http://localhost:8080/  — installable: Chrome menu ▸ Install rustrepeater
```

`npm run dev` deliberately does not register the worker: Vite serves modules one
at a time, and a caching worker would pin a module graph the dev server did not
write.

## Theme: dark, light, auto

One preference per browser, stored in `localStorage` `rustrepeater.theme`:
`auto` (default — follow the OS), `dark`, `light`. The control lives in the
sidebar foot (`ThemePicker compact`: three words, always visible) and in the
More sheet on a phone (the full card, which also prints what `auto` resolved
to *now*). Nothing about it touches the daemon: the theme is the browser's, so
it never appears in `/api/*` and is not part of the config file.

Two halves, one attribute. `public/theme-init.js` is a blocking `<head>`
script that sets `<html data-theme>` before the first paint — it has to be
before the bundle, because a deferred module would paint the dark palette for
one frame on a light machine, which is the flash a light theme exists to
avoid. It is a file rather than an inline block because the daemon's CSP is
`script-src 'self'`; an inline script would need a hash recomputed on every
edit and would fail closed to a dark flash. `src/theme.ts` then owns every
change (`setTheme`), the `color-scheme` the browser's own scrollbars and form
controls follow, and the `theme-color` bar tint.

A theme is a **token swap**, not a second stylesheet: `src/styles.css` defines
the same token names in `:root` (dark) and `[data-theme="light"]`, and each
page sheet reads only `var(--token)`. `npm run check:tokens` fails on a raw hex
outside the palette block, so a page cannot quietly keep one theme's colour.
Two exceptions are documented in place: Leaflet writes SVG attributes, not CSS,
so `/map`'s marker colours are read off the document per rebuild and re-read on
a theme change; and the service worker's offline 503 plus `build.rs`'s
"UI not built" page follow `prefers-color-scheme` because neither can read the
stored preference — they say so rather than pretend.

The light values are measured, not eyeballed: an AA sweep over every rendered
text node on all eleven routes moved `--teal`, `--amber` and `--dim` darker
until they cleared 4.5:1 on the tinted cards.

## Build

```sh
cd ui
npm ci
npm run check:tokens  # no raw colours outside src/styles.css
npm run build         # tsc -b && vite build → ui/dist/
```

`ui/dist` and `ui/node_modules` are build artifacts and are never committed.
The daemon (`crates/rr-daemon/build.rs`) copies `ui/dist` into `OUT_DIR` and
embinds it via `rust-embed`, so a `cargo run -p rr-daemon` serves the SPA with
zero extra files. If `ui/dist` is absent, the build emits a placeholder page
instead — the API stays fully functional, just without the frontend.

For development: run the daemon with `[web] listen` (e.g.
`cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.web.toml`),
then `cd ui && npm run dev` and open `http://localhost:5173`. Vite proxies
`/api` (including the websocket) to `http://127.0.0.1:8080` — the default
`[web] listen` above. The admin password is read from storage (or typed into the
gate) as usual.

## Frontend rules

- All radio access is through the daemon's API (`/api/*`, `/api/events` WS).
  The page never touches a radio, never opens the companion socket, and never
  reads a config file directly.
- Secrets never leave the API: `/api/config` redacts by key-name substring; the
  editor is a paste-candidate TOML box, never a round-trip of the redacted file.
- There is **one credential: the admin password** (`[web] admin_password_hash`,
  checked with HTTP Basic as user `admin` or an empty user). It lives in
  `sessionStorage` under `rustrepeater.auth` and is only ever sent to the
  same-origin daemon — as `Authorization: Basic` over REST, and as `?auth=` on the
  websocket handshake, where a header cannot be set and a URL gets logged anyway.
  A closed tab forgets it, so a shared browser profile never holds a login for a
  radio that can put a carrier on the air. It is never logged or rendered back.
  The bearer token that used to sit beside it, and the `localStorage` key that
  held it, are gone: two credentials meant two ways to be turned away and one
  field to offer them in, and a machine that scripts this daemon uses the same
  password with `curl -u admin:…`. See `src/authStore.ts`.
- The gate opens on **one** fact: this browser was refused. A listener with no
  password set answers every request and asks for nothing, so "nothing stored"
  would wall off a loopback bench that has no credential to type. A refusal never
  carries `WWW-Authenticate`, so the browser cannot open its own credentials box
  on top of the page's sign-in. The password is set from the dashboard itself
  (`POST /api/config/password`, `PasswordCard` on `/config`): no restart, and
  `current` is required once one exists. Where the file names
  `[web] admin_password_env` the environment provides it, and a dashboard write
  puts a hash in the file that **outranks** the variable at the next start.
- `/api/config/apply` rewrites the file on disk; it never claims a live reload.
  The scan loop keeps the config it armed with until restart (`restart_required`).

## The slot editor (`/slots`)

One of the two edit surfaces (the other is `/channels`, below). It holds the scan plan
as structured drafts — the thirteen slot keys (`name`, `protocol`, `freq_hz`, `bw_khz`,
`sf`, `cr`, `preamble`, `sync_word`, `ldro`, `dwell_ms`, `radio`, `duty_pct`, `role`),
with absent optional keys staying absent — in browser `localStorage`
(`rustrepeater.slots`), then previews the whole plan with
`POST /api/config/slots` and applies it with `POST /api/config/apply`. The preview
is server-computed (a surgical rewrite of the `[slot]`/`[[slots]]` region of the file,
nothing else) and carries the
diff, the candidate TOML and the per-slot derived view; an invalid plan gets a
400 whose body still carries that text. Nothing is written until the apply, and
the draft is dropped on success because the file on disk is then the draft.

Per-slot fields: name and protocol up top (the protocol drives the default
sync word and the preamble); frequency, bandwidth, SF and CR in one row; an
advanced section holds the preamble/sync word/LDRO/dwell/duty-budget/radio
optionals, each labelled where it is derived when empty, plus the `role` picker for
a Meshtastic air (its choices come from `role_choices` on `GET /api/config`, never a
copy of three strings kept here; a MeshCore slot gets no picker and a line saying
why). Next to each slot the
page shows what the file derives to (preamble, sync word, LDRO, dwell, RX window,
coverage) while the draft still matches the file — and nothing at all once the
drafts drift, because stale numbers on screen are worse than none.

## The channel editor (`/channels`)

The other edit surface, and the only page that ever handles a secret. It reads
`effective.channels_file` — the file's table of hash, `key.ok`, byte length and
`is_tx_default`, never a key — and offers five writes against
`POST /api/config/channels`: Add, Set key…, Generate (two-step, because it replaces
a key peers may be using), Rename… (name-only; the Meshtastic copy says the on-air
hash moves) and Remove (two-step, naming the successor egress). A key is asked for
once in a `password` field with no autofill, lives only inside the mounted dialog,
is cleared on submit and unmount, and is never rendered back — so this page does not
show `new_toml` or the diff either, because that text may contain the key line and
the page must not assume the server masked it. The published default keys are a
separate read-only card (`effective.default_channel`): armed for RX only, never a TX
egress, not editable here.
