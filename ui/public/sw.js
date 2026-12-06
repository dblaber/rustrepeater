/* rustrepeater service worker — the half of the PWA that makes an installed
 * window open without a round trip and keeps working when the daemon is not
 * reachable.
 *
 * What it does NOT do, deliberately:
 *  - it never touches `/api/*` (network-only, and no offline answer of its own):
 *     the page is honest that a daemon which is not answering has no data, and a
 *     cached status document read as "now" is the exact lie this project's UI
 *     rules forbid;
 *  - it never serves one origin's response to another: only same-origin GETs are
 *     looked at, everything else goes to the network untouched.
 *
 * What it does:
 *  - shell (install): `/` plus the icons and the manifest, so an installed window
 *    paints the app frame from cache while the network answers the API;
 *  - navigations: network-first (the daemon sends `no-cache` on `index.html`, so
 *    an update is never invisible), falling back to the cached shell offline;
 *  - `/assets/*`: cache-first — Vite hashes the file name and the daemon serves
 *    those `immutable`, so a cached copy is the right copy for that name;
 *  - any other same-origin GET: stale-while-revalidate.
 *
 * Bump `VERSION` on a shell change; the activate handler deletes every older
 * cache, and the page is re-fetched on the next navigation anyway.
 */

const VERSION = "rr-shell-v3";
const SHELL = [
  "/",
  "/manifest.webmanifest",
  "/favicon.svg",
  "/favicon-32.png",
  "/favicon-16.png",
  "/apple-touch-icon.png",
  "/icon-192.png",
  "/icon-512.png",
  "/icon-maskable-512.png",
  "/logo.svg",
  // The pre-paint theme script is in the document's critical path, so a shell
  // that did not cache it would come back from a cache miss on every cold load.
  "/theme-init.js",
];

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(VERSION)
      // One URL the daemon answers but whose body the shell never needs must not
      // fail the whole install: add them one by one and keep what worked.
      .then((cache) => Promise.all(SHELL.map((url) => cache.add(url).catch(() => undefined))))
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      const keys = await caches.keys();
      await Promise.all(keys.filter((k) => k !== VERSION).map((k) => caches.delete(k)));
      await self.clients.claim();
    })(),
  );
});

/** A tiny 503 with a body a person can read, for a navigation with no shell.
 *
 * Its palette follows the **OS**, not the operator's stored preference: a
 * service worker cannot read a page's `localStorage`, so this shell does not
 * know the override and must not pretend to. In the default state (`auto`) the
 * two are the same query, so the common case is exact; a page pinned to the
 * other theme differs for one screen whose own text says the daemon is gone. */
function offlineShell() {
  return new Response(
    "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">" +
      "<title>rustrepeater</title><style>" +
      ":root{color-scheme:dark;--bg:#0b0f16;--text:#e6ebf5;--muted:#8a94a8}" +
      "@media (prefers-color-scheme: light){" +
      ":root{color-scheme:light;--bg:#f4f6fa;--text:#131a26;--muted:#4d5a70}}" +
      "body{background:var(--bg);color:var(--text);font:16px/1.6 -apple-system,Segoe UI,Roboto,sans-serif;" +
      "display:grid;place-items:center;height:100vh;margin:0}" +
      "p{max-width:36ch;text-align:center;color:var(--muted)}b{color:var(--text)}" +
      "</style><body><p>This is <b>rustrepeater</b>, installed as an app, and its daemon is not " +
      "answering. Start the daemon and reload, or drop the app.</p></body>",
    { status: 503, headers: { "Content-Type": "text/html; charset=utf-8" } },
  );
}

/** True for one of this app's own static files, the ones the shell rules cover. */
function isShellAsset(url) {
  return /\/(?:manifest\.webmanifest|theme-init\.js|favicon\.svg|favicon-\d+\.png|apple-touch-icon\.png|icon-\d+\.png|icon-maskable-\d+\.png|logo\.svg)$/.test(
    url.pathname,
  );
}

self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") return;

  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;

  // The one hard rule: the API is the network's, always. An offline answer would
  // be this worker inventing what a daemon did not say.
  if (url.pathname === "/api" || url.pathname.startsWith("/api/")) return;

  if (req.mode === "navigate") {
    event.respondWith(
      (async () => {
        try {
          return await fetch(req);
        } catch {
          const shell = await caches.match("/");
          return shell ?? offlineShell();
        }
      })(),
    );
    return;
  }

  if (url.pathname.startsWith("/assets/")) {
    event.respondWith(
      (async () => {
        const hit = await caches.match(req);
        if (hit) return hit;
        const res = await fetch(req);
        if (res.ok && res.type === "basic") {
          const cache = await caches.open(VERSION);
          await cache.put(req, res.clone());
        }
        return res;
      })(),
    );
    return;
  }

  if (req.mode === "same-origin" && isShellAsset(url)) {
    event.respondWith(
      (async () => {
        const cache = await caches.open(VERSION);
        const hit = await cache.match(req);
        const net = fetch(req)
          .then(async (res) => {
            if (res.ok) await cache.put(req, res.clone());
            return res;
          })
          .catch(() => hit ?? Response.error());
        return hit ?? net;
      })(),
    );
  }
});

/* A page update that needs the new worker at once (the daemon re-execs and the
 * bundle name moved) can ask; the install already skips waiting. */
self.addEventListener("message", (event) => {
  if (event.data === "rr:skip-waiting") {
    self.skipWaiting();
  }
});
