/* Pre-paint theme. Read `theme.ts` for the runtime contract; this is the same
 * three steps, reduced to what a render-blocking script may do:
 *
 *   1. the operator's stored choice, if any (`rustrepeater.theme`),
 *   2. otherwise the OS answer — `auto` is the default state, not "dark",
 *   3. one attribute on `<html>`, which is what the token block keys on.
 *
 * It has to be a separate file: the daemon's CSP is `script-src 'self'`, and an
 * inline block would need a hash that must be recomputed on every edit and
 * fails closed to a dark flash. Served `no-cache`, so an edit is never stale.
 *
 * Do not add a framework, a polyfill or a callback here. One synchronous
 * IIFE, no network, no storage write. */
(function () {
  var key = "rustrepeater.theme";
  var pick = null;
  try {
    pick = window.localStorage.getItem(key);
  } catch (e) {
    /* storage refused (private mode, partitioned origin): follow the OS */
  }
  if (pick !== "dark" && pick !== "light") pick = "auto";
  var light = false;
  try {
    light = window.matchMedia("(prefers-color-scheme: light)").matches;
  } catch (e) {
    /* no query: dark, the palette this dashboard was built on */
  }
  var theme = pick === "auto" ? (light ? "light" : "dark") : pick;
  var root = document.documentElement;
  root.setAttribute("data-theme", theme);
  root.style.colorScheme = theme;
})();
