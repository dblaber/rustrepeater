# rustrepeater UI

The dashboard that rides on the daemon's HTTP API: a dark navy / teal / amber
SPA served by the daemon itself — `cargo run -p rr-daemon` serves the built
bundle directly, with no web server to run.

## Stack

Vite + React + TypeScript, hand-rolled CSS design system (`src/styles.css`),
`lucide-react` icons. No component kit, no router library — the shell is five
routes (`/`, `/events`, `/nodes`, `/tx`, `/config`) over a hashless history API.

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
