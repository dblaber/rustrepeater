import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

/**
 * One scroll behaviour for both live lists (`/events`, `/snoop`).
 *
 * A live view has exactly one honest mode: while the reader is at the edge new
 * rows arrive, the view stays pinned there; the moment they scroll away from it,
 * the view holds still *and holds position* — a row inserted above the viewport
 * must not push the line they are reading down. Scrolling back to the edge
 * resumes.
 *
 * There is deliberately no frozen snapshot here. The old console "Pause" kept its
 * own copy of the buffer, so the page could show a list that differed from what
 * the daemon logged: two truths. This parks the scroll anchor and hides nothing;
 * the unseen count is the only thing a parked view withholds.
 *
 * Two mechanisms, because two things happen:
 *  - **pinning is scroll-derived** — a trusted scroll event answers "is the view
 *    at the edge?", so our own programmatic moves are marked (`ours`) and read as
 *    nothing at all. A jump-to-bottom that was mistaken for the reader scrolling
 *    away un-follows itself, which is how this hook first failed in a browser.
 *  - **holding position is layout-derived** — rows arriving does *not* fire a
 *    scroll event, so the anchor can only be re-applied from a layout effect that
 *    compares `scrollHeight` across renders. It matters for a newest-first feed
 *    (`edge: "top"`), where new rows land above the viewport; an oldest-first feed
 *    grows below it and moves nothing by itself.
 *
 * The edge differs per feed — the console is oldest-first (bottom), the snoop feed
 * newest-first (top).
 *
 * The scroller is resolved, not declared: the element in `ref` when it scrolls
 * itself, otherwise the nearest ancestor that does. A page-length feed like
 * `/snoop` has no scroll box of its own. On a desk that ancestor is the shell's
 * `.main` (`.app` clips at 100vh, so the document never scrolls); on a phone the
 * shell scrolls the document instead, `.main` measures `overflow: visible` and
 * the walk falls through to the scrolling element. Either way the hook reads
 * what the layout does rather than being told, which is why the same call works
 * in both shells.
 */
export interface FollowScroll<T extends Element = HTMLElement> {
  /** Attach this to the scroll container (`ref={follow.ref}`). */
  ref: React.RefObject<T | null>;
  /** True while the view is pinned to the edge new rows arrive at. */
  following: boolean;
  /** Highest row id seen *while following* — the baseline for `countUnseen`. */
  seen: number;
  /** Re-pin and jump to the newest row. */
  resume: () => void;
  /** Un-pin, holding the current position. */
  park: () => void;
  /** Toggle — this is the button's `onClick`. */
  toggle: () => void;
  /** Distance from the edge, in px; for copy like "3 events below the view". */
  away: () => number;
}

interface Options<T extends Element = HTMLElement> {
  edge: "top" | "bottom";
  /** Newest row id currently in the list (highest seq for either feed). */
  newest: number;
  /** Scroll container; omit to track the document (a page-length list). */
  ref?: React.RefObject<T | null>;
}

const AT_EDGE_PX = 6;

/**
 * Whether the browser holds a parked view's position itself when rows appear above
 * it (scroll anchoring). Chromium and WebKit answer yes; asking is what keeps the
 * compensation below from becoming a second, additive shift.
 */
const nativeAnchoring =
  typeof CSS !== "undefined" && typeof CSS.supports === "function" && CSS.supports("overflow-anchor", "auto");

const isAtEdge = (el: Element, edge: "top" | "bottom") =>
  edge === "top"
    ? el.scrollTop <= AT_EDGE_PX
    : el.scrollHeight - el.scrollTop - el.clientHeight <= AT_EDGE_PX;

/** Whether this element can be scrolled by the reader. `hidden` and `clip` are
 * deliberately not candidates: they scroll only when written to, so pinning one
 * would move a view the reader cannot reach. */
const scrolls = (el: Element) => {
  const y = getComputedStyle(el).overflowY;
  return y === "auto" || y === "scroll" || y === "overlay";
};

const fallback = () => document.scrollingElement ?? document.documentElement;

/** The element that actually moves this list: itself if it scrolls, else the
 * nearest ancestor that does, else the document. The page does not get to name
 * `.main` — that would be the layout knowledge this rule exists to avoid. */
const resolveScroller = (node: Element): Element => {
  if (scrolls(node)) return node;
  for (let el = node.parentElement; el; el = el.parentElement) {
    if (scrolls(el)) return el;
  }
  return fallback();
};

export function useFollowScroll<T extends Element = HTMLElement>({
  edge,
  newest,
  ref,
}: Options<T>): FollowScroll<T> {
  const [following, setFollowing] = useState(true);
  const [seen, setSeen] = useState(0);

  const own = useRef<T | null>(null);
  const listRef = ref ?? own;
  // A scroll event we caused: "edge" means put it back at the edge, "hold" means
  // the move only preserved position. Without this, our own scroll is read as the
  // reader's, and both moves would be misclassified.
  const ours = useRef<null | "edge" | "hold">(null);
  const layoutH = useRef<number | null>(null);
  // The resolved scroller, re-resolved only when it leaves the document: asking
  // `getComputedStyle` on every scroll event to catch a layout change nobody makes
  // is not worth it, but losing the element to a re-render is worth handling.
  const scroller = useRef<Element | null>(null);

  const target = useCallback((): Element | null => {
    const node = listRef.current;
    const held = scroller.current;
    if (node) {
      if (held && held.isConnected) return held;
      scroller.current = resolveScroller(node);
      return scroller.current;
    }
    // No list rendered yet: a resolution made here is not worth caching, because
    // the element it would have resolved from has not been mounted.
    return held && held.isConnected ? held : fallback();
  }, [listRef]);

  const move = useCallback(
    (to: number, kind: "edge" | "hold") => {
      const el = target();
      if (!el) return;
      const before = el.scrollTop;
      if (before === to) return; // no assignment, no scroll event, no marker to clear
      ours.current = kind;
      el.scrollTop = to;
    },
    [target],
  );

  const jump = useCallback(() => {
    const el = target();
    if (!el) return;
    move(edge === "top" ? 0 : el.scrollHeight, "edge");
  }, [edge, move, target]);

  // While following, the edge *is* the state to maintain: re-assert it on every
  // row that lands. Pinning only on mount missed the common case — the buffer is
  // empty when the view mounts, the REST seed arrives a moment later, and a view
  // pinned to nothing stays at the top while the newest row is off-screen.
  // `jump()` costs nothing when the edge is already in view.
  useEffect(() => {
    if (!following) return;
    setSeen(newest);
    jump();
  }, [following, newest, jump]);

  // A row that appears on the far side of the viewport shifts what the reader is
  // looking at without moving `scrollTop`, and without firing a scroll event. Only
  // a newest-first feed does this (`edge: "top"`): a bottom-edge feed grows
  // downward, which moves nothing under a parked view.
  //
  // Chromium and WebKit already do this themselves (scroll anchoring — the
  // computed `overflow-anchor: auto` the page reports), and doing it again would
  // push the reader's text down by a second row. So the compensation is for the
  // browsers that do not, and the feature is asked, not assumed.
  useLayoutEffect(() => {
    const el = target();
    if (!el || nativeAnchoring) return;
    const h = el.scrollHeight;
    const prev = layoutH.current;
    layoutH.current = h;
    if (prev === null || following || edge !== "top") return;
    const grew = h - prev;
    if (grew > 0) move(el.scrollTop + grew, "hold");
  }, [newest, following, edge, move, target]);

  useEffect(() => {
    if (!target()) return;
    let raf = 0;
    const onScroll = (e: Event) => {
      // Re-resolved per event: the listener is a global capture, so a scroll can
      // reach it before this effect's first resolution had a list to resolve from.
      const el = target();
      if (!el) return;
      if (ours.current && e.isTrusted !== false) {
        const kind = ours.current;
        ours.current = null;
        if (kind === "edge") {
          // A row can land between the click and this event, leaving us a row
          // short of the edge; go again rather than un-follow on the reader's
          // behalf.
          if (!isAtEdge(el, edge)) jump();
          setFollowing(true);
        }
        return;
      }
      // Only the reader's own scroll decides: a wheel, a drag, a keypress. A
      // programmatic write we did not mark, and a browser scroll-restoration
      // after navigation, are not evidence of intent.
      if (e.isTrusted === false) return;
      if (raf) return;
      raf = requestAnimationFrame(() => {
        raf = 0;
        setFollowing(isAtEdge(el, edge));
      });
    };
    addEventListener("scroll", onScroll, { capture: true, passive: true });
    return () => {
      if (raf) cancelAnimationFrame(raf);
      removeEventListener("scroll", onScroll, { capture: true } as EventListenerOptions);
    };
  }, [edge, jump, target]);

  return useMemo(
    () => ({
      ref: listRef,
      following,
      seen,
      resume: () => setFollowing(true),
      park: () => setFollowing(false),
      toggle: () => setFollowing((f) => !f),
      away: () => {
        const el = target();
        if (!el) return 0;
        return edge === "top"
          ? Math.round(el.scrollTop)
          : Math.round(el.scrollHeight - el.scrollTop - el.clientHeight);
      },
    }),
    [following, seen, edge, target, listRef],
  );
}

/**
 * Rows that arrived after the parked view last looked, counted over the rows
 * actually rendered (id descends with index in a newest-first feed, ascends in an
 * oldest-first one). Returns 0 for an empty or unnumbered list.
 */
export function countUnseen(rows: Array<{ seq: number }>, seen: number, newestFirst: boolean): number {
  if (!rows.length || !seen) return 0;
  const edgeId = newestFirst ? rows[0].seq : rows[rows.length - 1].seq;
  if (edgeId <= seen) return 0;
  return rows.filter((r) => r.seq > seen).length;
}
