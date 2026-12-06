import { useSyncExternalStore } from "react";

/**
 * The theme contract: one preference per browser (`auto` | `dark` | `light`),
 * the OS's live answer underneath it, and one place that writes the
 * `data-theme` attribute on `<html>`.
 *
 * Three values, not two. `auto` is a preference in its own right and the
 * default: a browser that has never been told otherwise follows the OS, which
 * is what an operator in a lit office and in a dark shack both expect. Dark or
 * light pins the page; auto hands it back to the OS. Precedence lives here and
 * not in a `prefers-color-scheme` stylesheet, because a media query cannot be
 * switched off by an explicit choice.
 *
 * The pre-paint half is not here. A module is deferred, so a bundle that painted
 * first would flash white-then-dark (or the reverse) for one frame.
 * `public/theme-init.js` — a blocking classic script in `<head>` — reads the
 * same key, asks the same query and sets the same attribute before `<body>`
 * exists. It is a file and not an inline block because the CSP is `script-src
 * 'self'`: an inline block would need a hash recomputed on every edit, and a
 * stale hash fails closed to a dark flash.
 *
 * The two halves read the same storage key and the same media query, so they
 * cannot disagree; this module is the only writer after load.
 */

export type ThemeChoice = "auto" | "dark" | "light";
export type ResolvedTheme = "dark" | "light";

/** Mirrors the literal in `public/theme-init.js`; grep both when renaming. */
const STORAGE_KEY = "rustrepeater.theme";

/** The OS query. Subscribed live: a machine on a sunset schedule flips this
 *  under an open page, and with `auto` selected that flip is the point. */
const OS_QUERY = "(prefers-color-scheme: light)";

/** Storage refused (private mode, a partitioned origin) reads as `auto`: the
 *  page still answers the OS, it just forgets a pinned choice on reload. */
function readChoice(): ThemeChoice {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (raw === "dark" || raw === "light" || raw === "auto") return raw;
  } catch {
    /* fall through */
  }
  return "auto";
}

/** What the attribute and the UA controls read: `auto` defers to the OS, the
 *  other two are what they say. A browser with no query (very old engine) reads
 *  as dark, the palette this dashboard had before the split. */
function resolve(choice: ThemeChoice): ResolvedTheme {
  if (choice === "light" || choice === "dark") return choice;
  try {
    return window.matchMedia(OS_QUERY).matches ? "light" : "dark";
  } catch {
    return "dark";
  }
}

let choice: ThemeChoice = typeof window === "undefined" ? "auto" : readChoice();
let current: ResolvedTheme = resolve(choice);
const listeners = new Set<() => void>();

/** The single writer of `data-theme`, on `<html>` because the token block is
 *  `:root`-level and the UA's own chrome (scrollbars, form controls, caret)
 *  follows `color-scheme`, which the stylesheet sets from the attribute. */
function paint(): void {
  const root = document.documentElement;
  root.dataset.theme = current;
  root.style.colorScheme = current;
  // The bar tint. `index.html` ships two media-tagged metas so the bar is right
  // before this bundle runs; after it, the page has a resolved theme and 
  // one value is enough, so the media-tagged pair is replaced rather than
  // duplicated. An installed window or a phone address bar then matches the
  // page rather than the OS.
  for (const meta of Array.from(document.querySelectorAll('meta[name="theme-color"]'))) {
    meta.remove();
  }
  const meta = document.createElement("meta");
  meta.name = "theme-color";
  meta.content = current === "light" ? "#f4f6fa" : "#0b0f16";
  document.head.appendChild(meta);
}

function notify(): void {
  listeners.forEach((l) => l());
}

/** One listener for the life of the tab, wired on first paint rather than at
 *  import: a pre-render must not open a media listener. A pinned choice never
 *  repaints when the OS moves — only the `auto` answer moving changes what this
 *  page shows. */
let wired = false;

/** Apply the stored preference over a page the pre-paint script already
 *  painted. Called once from `main.tsx`, after hydration starts. */
export function initTheme(): void {
  current = resolve(choice);
  paint();
  if (wired) return;
  wired = true;
  window.matchMedia(OS_QUERY).addEventListener("change", () => {
    if (choice !== "auto") return;
    const next = resolve(choice);
    if (next === current) return;
    current = next;
    paint();
    notify();
  });
}

/** Set and persist one preference. `auto` is stored like any other value — a
 *  preference a reload forgets is the browser deciding, not the operator. */
export function setTheme(next: ThemeChoice): void {
  // The write is the state change, not the click: two picks that resolve to the
  // same theme must not repaint the page for nothing.
  const resolved = resolve(next);
  const moved = next !== choice || resolved !== current;
  choice = next;
  try {
    window.localStorage.setItem(STORAGE_KEY, next);
  } catch {
    // Nothing to do: the page still moves, the reload forgets.
  }
  if (!moved) return;
  current = resolved;
  paint();
  notify();
}

function subscribe(fn: () => void): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

/** The theme a component that needs a *literal* colour must paint with (the
 *  map's markers: Leaflet writes SVG attributes, and `var()` is not resolved
 *  there). Same store as `useTheme`, subscribed separately so a component that
 *  only reads the colour does not re-render on a preference that resolves to
 *  the same palette — e.g. picking Dark on a dark machine moves no pixel. */
export function useResolvedTheme(): ResolvedTheme {
  return useSyncExternalStore(
    subscribe,
    () => current,
    () => "dark" as ResolvedTheme,
  );
}

/** The store's own snapshot: the preference, not the resolved theme, because
 *  the picker renders three states and only one of them is a function of the
 *  operating system. */
export function useTheme(): {
  choice: ThemeChoice;
  resolved: ResolvedTheme;
  setTheme: (t: ThemeChoice) => void;
} {
  const choiceNow = useSyncExternalStore(
    subscribe,
    () => choice,
    () => "auto" as ThemeChoice,
  );
  return { choice: choiceNow, resolved: resolve(choiceNow), setTheme };
}
