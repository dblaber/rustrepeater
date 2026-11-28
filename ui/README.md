# rustrepeater UI

The dashboard that rides on the daemon's HTTP API: a dark navy / teal / amber
SPA served by the daemon itself — `cargo run -p rr-daemon` serves the built
bundle directly, with no web server to run.

## Stack

Vite + React + TypeScript, hand-rolled CSS design system (`src/styles.css`),
`lucide-react` icons. No component kit, no router library — the shell is six
routes (`/`, `/events`, `/nodes`, `/tx`, `/slots`, `/config`) over a hashless
history API.

## Build

```sh
cd ui
npm ci
npm run build     # tsc -b && vite build → ui/dist/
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
`[web] listen` above. The token is read from `localStorage` (or pasted into the
gate) as usual.

## Frontend rules

- All radio access is through the daemon's API (`/api/*`, `/api/events` WS).
  The page never touches a radio, never opens the companion socket, and never
  reads a config file directly.
- Secrets never leave the API: `/api/config` redacts by key-name substring; the
  editor is a paste-candidate TOML box, never a round-trip of the redacted file.
- The token is kept in `localStorage` (`rustrepeater.token`) and only sent to
  the same-origin daemon — it is never sent anywhere else.
- `/api/config/apply` rewrites the file on disk; it never claims a live reload.
  The scan loop keeps the config it armed with until restart (`restart_required`).

## The slot editor (`/slots`)

The one edit surface. It holds the scan plan as structured drafts — the
twelve slot keys (`name`, `protocol`, `freq_hz`, `bw_khz`, `sf`, `cr`,
`preamble`, `sync_word`, `ldro`, `dwell_ms`, `radio`, `duty_pct`), with absent
optional keys staying absent — in browser `localStorage` (`rustrepeater.slots`),
then previews the whole plan with `POST /api/config/slots` and applies it with
`POST /api/config/apply`. The preview is server-computed (a surgical rewrite of
the `[slot]`/`[[slots]]` region of the file, nothing else) and carries the
diff, the candidate TOML and the per-slot derived view; an invalid plan gets a
400 whose body still carries that text. Nothing is written until the apply, and
the draft is dropped on success because the file on disk is then the draft.

Per-slot fields: name and protocol up top (the protocol drives the default
sync word and the preamble); frequency, bandwidth, SF and CR in one row; an
advanced section holds the preamble/sync word/LDRO/dwell/duty-budget/radio
optionals, each labelled where it is derived when empty. Next to each slot the
page shows what the file derives to (preamble, sync word, LDRO, dwell, RX window, coverage) while the draft still matches the file — and nothing at all
once the drafts drift, because stale numbers on screen are worse than none.
