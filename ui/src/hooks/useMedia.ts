import { useSyncExternalStore } from "react";

/**
 * One CSS media query as a boolean, subscribed, so a component can decide *what
 * to mount* rather than only what to paint.
 *
 * The reason it exists here: the shell shows one copy of `RunControls` in the
 * sidebar at desk width and one inside the More sheet on a phone. Hiding one
 * with CSS still mounts it, and this component polls `/api/status` — two live
 * pollers against one daemon for no fact either of them needs twice.
 */
function subscribe(query: string, fn: () => void): () => void {
  const mq = window.matchMedia(query);
  mq.addEventListener("change", fn);
  return () => mq.removeEventListener("change", fn);
}

export function useMedia(query: string): boolean {
  return useSyncExternalStore(
    (fn) => subscribe(query, fn),
    () => window.matchMedia(query).matches,
    // Server/pre-hydration snapshot: the desk shell is the wider default, and
    // the first client render corrects it.
    () => false,
  );
}
