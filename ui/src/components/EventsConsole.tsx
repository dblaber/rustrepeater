import { useMemo, useState } from "react";
import {
  Trash2,
  RefreshCw,
  AlertTriangle,
  Inbox,
  Radio,
  ArrowDownToLine,
} from "lucide-react";
import { useEvents } from "../hooks/useEvents";
import { useFollowScroll, countUnseen } from "../hooks/useFollowScroll";
import { clock, splitEventLine } from "../format";
import type { LogEvent } from "../api";
import { PageTitle } from "./PageTitle";

/**
 * Console event kinds, grouped the way the operator reads them: what came in,
 * what left, what we put on air as ourselves, and raw PHY/status noise. Chips
 * are per group, so fourteen kinds stay four controls.
 *
 * `id` is the identity group on purpose: a MeshCore advert and a signed
 * Meshtastic nodeinfo are the two broadcasts that carry *this* node, and both
 * have an `-err` kind that is an attempt, not a transmit.
 */
const KIND_GROUPS: Array<{ label: string; kinds: string[] }> = [
  { label: "rx", kinds: ["rx-mt", "rx-mc", "dec-mt", "dec-mc"] },
  { label: "tx", kinds: ["tx", "tx-mt", "tx-mc", "tx-refused", "tx-err"] },
  { label: "id", kinds: ["mc-adv", "mc-adv-err", "nodeinfo", "nodeinfo-err"] },
  { label: "phy", kinds: ["phy"] },
];
const KIND_GROUP = new Map(KIND_GROUPS.flatMap((g) => g.kinds.map((k) => [k, g.label])));
const groupOf = (kind: string) => KIND_GROUP.get(kind) ?? "phy";

/**
 * Live event console. The stream is owned by <EventsProvider>; this is a view
 * over it.
 *
 * There is deliberately no "freeze the list" control any more. Following is
 * scroll-derived instead (see useFollowScroll): the view is pinned to the newest
 * event while it is at the bottom, and parks the moment the reader scrolls up —
 * without hiding anything, because a frozen snapshot and a live buffer are two
 * truths and only one of them is the daemon's. Clear still hides what is
 * already here; re-sync pulls whatever the stream missed.
 */
export function EventsConsole() {
  const { status, events, lagged, truncated, resync, clear, cursor } = useEvents();
  const [activeGroups, setActiveGroups] = useState<Set<string>>(new Set());

  const groupCounts = useMemo(() => {
    const m = new Map<string, number>();
    for (const e of events) m.set(groupOf(e.kind), (m.get(groupOf(e.kind)) ?? 0) + 1);
    return m;
  }, [events]);

  const matches = (e: LogEvent) => !activeGroups.size || activeGroups.has(groupOf(e.kind));
  const shown = useMemo(() => events.filter(matches), [events, activeGroups]);

  // The console is oldest-first, so new events appear at the bottom edge. The
  // cursor is taken from the whole buffer, not the filtered view: a parked
  // reader wants to know how much of the run they are missing, and the count
  // below only shows the rows that filter in.
  const newest = events.length ? events[events.length - 1].seq : 0;
  const follow = useFollowScroll<HTMLDivElement>({ edge: "bottom", newest });
  const missed = follow.following
    ? 0
    : countUnseen(shown, follow.seen, false);

  const toggleGroup = (label: string) => {
    setActiveGroups((prev) => {
      const next = new Set(prev);
      if (next.has(label)) next.delete(label);
      else next.add(label);
      return next;
    });
  };

  const latest = shown.length ? shown[shown.length - 1] : null;

  return (
    <div className="console-wrap">
      <PageTitle
        title="Live events"
        summary="The daemon's event stream, oldest first."
        help={
          <>
            <p>
              Following is scroll-derived: the view is pinned to the newest event while it is at the
              bottom and parks when you scroll up.
            </p>
            <p>
              Clear hides what is already here; re-sync pulls whatever the stream missed. Counts
              below are the rows on screen, not the daemon's totals.
            </p>
          </>
        }
      />
      <div className="console-toolbar">
        <div className="kind-chips">
          {KIND_GROUPS.map((g) => (
            <button
              key={g.label}
              type="button"
              className={`kind-chip${activeGroups.has(g.label) ? " on" : ""}`}
              onClick={() => toggleGroup(g.label)}
              title={`${g.label}: ${g.kinds.join(", ")}`}
            >
              {g.label}
              <span className="n">{groupCounts.get(g.label) ?? 0}</span>
            </button>
          ))}
          {activeGroups.size > 0 ? (
            <button
              type="button"
              className="kind-chip"
              onClick={() => setActiveGroups(new Set())}
              title="show everything"
            >
              all
            </button>
          ) : null}
        </div>
        <div style={{ marginLeft: "auto", display: "flex", gap: 8 }}>
          <button
            type="button"
            className={`btn sm${follow.following ? " on" : ""}`}
            aria-pressed={follow.following}
            onClick={follow.toggle}
            title={
              follow.following
                ? "The view is pinned to the newest event. Scroll up to read without being moved, or click to park it here."
                : missed > 0
                  ? `${missed} event${missed === 1 ? "" : "s"} below the view — jump to the newest and follow it`
                  : "Follow the newest event"
            }
          >
            {follow.following ? <Radio size={14} /> : <ArrowDownToLine size={14} />}
            {follow.following ? "Following live" : "Follow live"}
            {missed > 0 ? <span className="cnt">{missed} new</span> : null}
          </button>
          <button
            type="button"
            className="btn sm ghost"
            onClick={() => void resync()}
            title="re-read from the cursor"
          >
            <RefreshCw size={14} />
          </button>
          <button type="button" className="btn sm ghost" onClick={clear} title="hide the buffer">
            <Trash2 size={14} />
          </button>
        </div>
      </div>

      {status === "offline" ? (
        <div className="notice warn">
          <AlertTriangle size={16} />
          <span>Live stream is reconnecting — events are buffered, nothing is lost silently.</span>
        </div>
      ) : null}

      {lagged > 0 || truncated > 0 ? (
        <div className="notice err">
          <AlertTriangle size={16} />
          <span>
            The stream fell behind ({lagged} lag, {truncated} truncation).{" "}
            <button type="button" className="btn sm ghost" onClick={() => void resync()}>
              Re-sync now
            </button>
          </span>
        </div>
      ) : null}

      <div className="event-list" ref={follow.ref}>
        {shown.length === 0 ? (
          <div className="empty">
            <div className="big">
              <Inbox size={30} strokeWidth={1.5} />
            </div>
            {events.length === 0 ? "Waiting for the first event…" : "No events match the filter."}
          </div>
        ) : (
          shown.map((ev) => {
            const { t, rest } = splitEventLine(ev.line);
            return (
              <div key={ev.seq} className={`event-row kind-${ev.kind}`}>
                <span className="t">{clock(ev.ts)}</span>
                <span className="k">{ev.kind}</span>
                <span className="line">
                  {t ? <span className="hist-label">{t}</span> : null}
                  {rest}
                </span>
              </div>
            );
          })
        )}
      </div>

      <div className="duty-label">
        <span>
          {shown.length} event{shown.length === 1 ? "" : "s"}
          {follow.following
            ? " · pinned to the newest"
            : missed
              ? ` · view parked, ${missed} below`
              : " · view parked"}
        </span>
        <span>{latest ? `last ${clock(latest.ts)} · cursor ${cursor}` : "no events yet"}</span>
      </div>
    </div>
  );
}
