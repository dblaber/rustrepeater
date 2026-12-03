# The map's tiles: what we fetch, and under whose terms

`/map` is the **one place in this project where the browser asks somebody else
for data**. Everything else the dashboard shows comes from the daemon on the same
origin — including `/api/config`, which is the file, and `/api/nodes`, which is
the neighbour store. This document records what that one exception is, what
OpenStreetMap's terms require of us, and what it would take to remove it.

Read it before changing `img-src` in `crates/rr-daemon/src/web/assets.rs`, the
tile URL in `ui/src/components/MapPage.tsx`, or before adding any other external
origin to the CSP.

---

## 1. What is fetched, exactly

| | |
|---|---|
| **Host** | `https://tile.openstreetmap.org` — the only foreign origin in the CSP |
| **URL** | `https://tile.openstreetmap.org/{z}/{x}/{y}.png` (Leaflet's template) |
| **What** | 256 px raster PNG tiles, OpenStreetMap's own standard slippy map, zoom capped at **19**, which is what their servers serve |
| **Who asks** | The **operator's browser**, never the daemon. The daemon's HTTP stack makes no outbound request for the map's sake, and a host with no route to the internet loses the background and nothing else |
| **How much** | One viewport: on the order of a dozen tiles when the page opens or the operator pans or zooms. The 5 s poll moves markers; it does not ask for tiles again, and the browser's cache covers a viewport that comes back |

`Content-Security-Policy` on every page (see `web/assets.rs`):

```
img-src 'self' data: https://tile.openstreetmap.org
```

`script-src 'self'` (no `'unsafe-inline'`), `connect-src 'self'`, `style-src
'self' 'unsafe-inline'`, `object-src 'none'`, `base-uri 'none'`,
`default-src 'self'`. In other words: the tiles are the single deliberate hole,
it is an image hole, and no script or fetch of any kind can come from outside.

The same responses carry `Referrer-Policy: origin-when-cross-origin`, and that
value is **load-bearing for the map**, not hygiene: their CDN refuses a tile
request that arrives with no `Referer` —

```
x-blocked: No referer sent. Access denied.
```

— and answers it with **HTTP 200 and a valid 256 px placeholder PNG** that says
*Access blocked*. A 200 with a decodable image is not an error to a browser, so
Leaflet's `tileerror` never fires and the page's own "the tiles did not load"
notice stays silent while the map fills with grey tiles. `no-referrer` was the
first value here and it is what produced that symptom on the operator's screen.
`origin-when-cross-origin` is the least their filter accepts: a cross-origin
tile request carries `http://<daemon host>:<port>/` and nothing else — no path,
no query, so a `?auth=`/`?token=` page URL cannot reach them — while same-origin
requests keep the browser's normal full-URL referrer, which stays inside the
same daemon. Measured against their servers: no referer → 6.7 kB blocked tile;
origin referer → the real tile, repeatably.

Leaflet is loaded from **`/assets/` on our own origin** — it is bundled into
`ui/dist` and embedded in the daemon binary. Nothing about the map reaches a
CDN.

## 2. What their terms require, and where the page does it

The tile usage policy
(<https://operations.osmfoundation.org/policies/tiles/>) requires that
OpenStreetMap be **attributed visibly** wherever the tiles are displayed, and the
copyright page (<https://www.openstreetmap.org/copyright>) is what that
attribution links to. So:

- the map carries a permanent attribution control, rendered as
  **`© OpenStreetMap contributors`** with the word linked to the copyright page;
- the panel below the map repeats it in prose — *The map · OpenStreetMap tiles ·
  © OpenStreetMap contributors* — so the attribution survives a window too small
  for the control;
- the attribution is **not** behind the tiles toggle. With tiles off, the page
  says *Tiles off — no external requests* in that same line, because the
  attribution obligation ends exactly where the tile use ends.

The policy also forbids **bulk or automated tile fetching** and asks
high-traffic applications to render their own tiles or use a commercial
provider. This is a single operator's browser loading one viewport of one small
page on a LAN daemon — the smallest honest case there is — so:

- tiles are fetched **only** while a human has `/map` open, and only on a
  viewport change;
- there is no prefetch, no preload, no offline-tile export, no zoom sweep, no
  scraper, nothing that walks `{z}/{x}/{y}`. A second fetcher of this kind would
  be exactly what their policy prohibits, and this project must not grow one
  without the same care;
- the same rule applies to the *other* OSM services, which are more load-sensitive
  than the tile server and which we do **not** touch: **no Nominatim geocoding or
  reverse geocoding, no routing API, no Overpass queries**. Adding one of those is
  a change to this document first — their policies carry rate limits and
  attribution rules of their own, and they are the ones that get people blocked.

The map is therefore **not** a geocoder: it plots coordinates a node already
stated on air (fact 19 — a claim, with `pos_via` naming the message it arrived
in). Nothing in this project turns a place name into a coordinate or the other
way around, so nothing here needs Nominatim.

## 3. What the operator should know, and where the page says it

- **The tiles come from OpenStreetMap and are bound by their terms** — in the
  page's own note, in its footer, and in `/config` and `/slots`, which say what
  the CSP allows and why.
- **No node, name, position or message is ever sent to OpenStreetMap.** The
  request is for tile images, so what their servers see is what any tile request
  reveals: the operator's IP address, the viewport, and — because their filter
  requires a `Referer` (§1) — the **origin** of the page that asked for it,
  `http://<daemon host>:<port>/`. Nothing more of the daemon's URL leaves the
  machine, no query string carries anything from it, and the URL template has no
  room for it — `{z}`, `{x}`, `{y}` only.
- **Tiles are a toggle** (`rustrepeater.map.tiles`, in `localStorage`). Off, the
  map still works: the same markers, the same click-through, on a plain grid.
  Asked for and not delivered, the page says *The tiles did not load* and names
  `tile.openstreetmap.org`, and keeps the markers — because an empty box reads as
  *"no nodes"*, which is a different statement than the truth.

## 4. Removing the dependency, if the operator wants to

Three changes, all small, and none of them changes what the map shows:

1. point `TILE_URL` at a private or commercial tile server — a self-hosted
   tile cache (`tiler`, `mod_tile`, a `renderd` box, or a LAN proxy that holds a
   region's worth of tiles) is the version of this that stays entirely on the
   network;
2. replace `https://tile.openstreetmap.org` in `img-src` with that host, **and
   only that host** — the reason this document exists is that the CSP has one
   foreign origin and anyone reading it can see that;
3. keep or replace the attribution string with whatever the new provider's terms
   require. A self-rendered planet from OSM data is still **OSM data**, so the
   ODbL attribution still applies to the *map*; what changes is the tile server's
   load on the public project.

A private server will not demand a `Referer`, so `Referrer-Policy` can stay as it
is: `origin-when-cross-origin` is the value browsers default to anyway, and it
costs the daemon nothing it did not already send to its own origin.

What must not happen is leaving the public tile server in the CSP *and* pointing
the map somewhere else, or adding a second tile host "just in case": a hole
nobody uses is a hole someone will find.

## 5. Where the code is

| What | Where |
|---|---|
| The CSP and the referrer policy, and the tests that keep both honest | `crates/rr-daemon/src/web/assets.rs` |
| The tile URL, the attribution, the toggle, the offline grid, the tile-failure notice | `ui/src/components/MapPage.tsx` (its header comment is the short form of this document) |
| The map's own section in the API/UI reference | `docs/web-api.md`, *The map (`/map`)* |
| Where the positions come from and why they are claims | `docs/INTEGRATE-neighbours.md`, fact 19 |
| The operator round this came out of | `docs/TODO.md`, §5 |
