/**
 * The PWA half of the dashboard: the service worker, and the one install state
 * the shell offers (`InstallApp` in the sidebar foot and the More sheet).
 *
 * Why bother: an installed window is the point — its own taskbar/dock icon with
 * no browser chrome, opened straight onto the console. Chromium only offers that
 * once the manifest, the icons and a fetch-handling worker are all in place, and
 * the browser — never this page — decides. So the worker below is registered on
 * load, and the install button is the browser's own prompt held open for one
 * control instead of a chrome banner over the header.
 */

import { useSyncExternalStore } from "react";

/** Register `public/sw.js` once the page has rendered. Dev builds skip it: Vite
 *  serves modules one at a time and a caching worker would pin a module graph
 *  that `npm run dev` did not write. */
export function registerServiceWorker() {
  if (import.meta.env.PROD === false || !("serviceWorker" in navigator)) return;
  window.addEventListener("load", () => {
    navigator.serviceWorker.register("/sw.js").catch(() => {
      // A browser that refuses the worker (private mode) still gets the console:
      // the API is the page's own fetches either way.
    });
  });
}

/** Chromium's install event, which the DOM lib has no type for. */
interface InstallPromptEvent extends Event {
  prompt: () => Promise<void>;
  userChoice: Promise<{ outcome: "accepted" | "dismissed" }>;
}

/** Only Safari's iOS build sets it; there is no other "already installed" fact. */
type IOSNavigator = Navigator & { standalone?: boolean };

/** True when this window is running as the installed app: Chromium reports its
 *  display mode, iOS Safari sets `navigator.standalone` after Add to Home Screen. */
function isStandaloneApp(): boolean {
  const modes = ["(display-mode: standalone)", "(display-mode: minimal-ui)", "(display-mode: window-controls-overlay)"];
  return modes.some((m) => window.matchMedia?.(m).matches === true) || (navigator as IOSNavigator).standalone === true;
}

/**
 * The install state is **one store**, not one copy per component: the browser's
 * `beforeinstallprompt` is a single event that fires once, and a per-hook copy
 * would leave the sheet holding nothing after the sidebar's copy took the event
 * (which is exactly what happened in the first build — the sheet said "no
 * prompt" while the daemon was installable). One module-level value, one
 * `beforeinstallprompt` listener, `useSyncExternalStore` to render it.
 */
let promptEvent: InstallPromptEvent | null = null;
/** `null` until the browser said anything; the display-mode answer is read live. */
let installed = false;
/** No prompt event exists in this browser (Safari) — the sheet's instruction. */
let manual = false;
const listeners = new Set<() => void>();

function snapshot(): string {
  // A primitive snapshot so `useSyncExternalStore` compares by value: the
  // components need "is there a prompt / is it installed / is it manual" and
  // nothing else, and the prompt itself is reached through `installPrompt()`.
  return `${promptEvent ? 1 : 0}${installed ? 1 : 0}${manual ? 1 : 0}`;
}

function notify() {
  listeners.forEach((l) => l());
}

function readDisplay(): boolean {
  return isStandaloneApp();
}

/** Wired once, eagerly at module load — **not** on the first subscriber.
 *  The phone's only InstallApp lives inside the More sheet, which is unmounted
 *  until opened; wiring lazily meant the one-shot `beforeinstallprompt` event
 *  fired while the sheet was closed and the store never saw it (the sheet then
 *  said "no install prompt yet" on a browser that had already offered one).
 *  The module loads before the page's `load` event, which is when Chromium
 *  checks installability, so this listener exists before the event can fire. */
function wireOnce() {
  if (wired) return;
  wired = true;
  window.addEventListener("beforeinstallprompt", (e) => {
    // Chrome's own install banner would cover the dashboard's header; the page
    // holds the event and offers the install from its own buttons instead.
    e.preventDefault();
    promptEvent = e as InstallPromptEvent;
    notify();
  });
  window.addEventListener("appinstalled", () => {
    installed = true;
    promptEvent = null;
    notify();
  });
  if (!("onbeforeinstallprompt" in window)) manual = true;
  window.matchMedia?.("(display-mode: standalone)").addEventListener?.("change", () => {
    installed = readDisplay();
    notify();
  });
  installed = readDisplay();
}

let wired = false;
function subscribe(fn: () => void): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

wireOnce();

/** Open the browser's prompt. Resolves to what the person chose, or `failed`
 *  when the browser refuses to prompt (a dismissed prompt cannot be re-shown). */
export async function installPrompt(): Promise<"accepted" | "dismissed" | "failed"> {
  if (!promptEvent) return "failed";
  const held = promptEvent;
  try {
    await held.prompt();
    const choice = await held.userChoice;
    promptEvent = null;
    if (choice.outcome === "accepted") installed = true;
    notify();
    return choice.outcome;
  } catch {
    return "failed";
  }
}

export interface InstallState {
  /** The browser offered a prompt this page can open. */
  installable: boolean;
  /** Already the installed app (or the person accepted a prompt). */
  installed: boolean;
  /** No prompt exists and nothing is installed: Safari (Share ▸ Add to Home
   *  Screen, or File ▸ Add to Dock), or a browser too old to offer one. */
  manual: boolean;
}

export function useInstall(): InstallState {
  const state = useSyncExternalStore(subscribe, snapshot, snapshot);
  return { installable: state[0] === "1", installed: state[1] === "1", manual: state[2] === "1" };
}
