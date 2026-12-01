import { useMemo, useRef, useState } from "react";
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
import { useNow } from "../hooks/useNow";
import { clock, formatNumber, relative, splitEventLine, uptime } from "../format";
import { cadence, liveRows, tally, type Cadence } from "../live";
import type { LogEvent } from "../api";
import { PageTitle } from "./PageTitle";
import "../styles/events.css";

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

  // Bumping this remounts the live strip, so Clear restarts its clock and tally
  // with the buffer it emptied: a counter that outlived the rows would claim
  // traffic the page no longer shows.
  const [sessionKey, setSessionKey] = useState(0);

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
              The strip above counts what has reached <em>this page</em> since it opened: counters,
              rate and the arrival plot include live rows only. The REST seed and the tail the daemon
              restored from <code>[state]</code> are history, so they stay out — the list below can
              carry rows the strip never counts.
            </p>
            <p>
              Following is scroll-derived: the view is pinned to the newest event while it is at the
              bottom and parks when you scroll up. Clear hides what is already here and restarts the
              strip&rsquo;s clock; re-sync pulls whatever the stream missed. The chip counts are the
              rows currently in the list, not the daemon&rsquo;s totals.
            </p>
          </>
        }
      />
      <ConsoleLive key={sessionKey} />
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
          <button
            type="button"
            className="btn sm ghost"
            onClick={() => {
              clear();
              setSessionKey((n) => n + 1);
            }}
            title="hide the buffer and restart the live strip"
          >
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

/**
 * What has reached this page since it opened, and what arrived when.
 *
 * This is deliberately *not* the daemon's totals: it is a reader's tally of the
 * live fan-out, so it starts empty on every open, drops the history the buffer
 * was seeded with, and is restarted by Clear. It exists because a log that only
 * appends gives no sense of cadence — the numbers and the arrival plot are the
 * honest way to show the page is still hearing the daemon.
 */
function ConsoleLive() {
  const { status, events, liveFrom } = useEvents();
  const now = useNow();
  const openedAt = useRef(Math.floor(Date.now() / 1000)).current;
  const live = useMemo(() => liveRows(events, liveFrom), [events, liveFrom]);
  const t = useMemo(() => tally(live), [live]);
  const cad = useMemo(() => cadence(live), [live]);
  const elapsed = Math.max(1, now - openedAt);
  const history = events.length - live.length;
  const perMin = Math.round((t.rows / elapsed) * 60 * 10) / 10;
  const streaming = status === "live";
  const link = streaming ? "live" : status === "connecting" ? "" : "offline";
  const word = streaming ? "listening" : status === "connecting" ? "connecting" : "reconnecting";
  const decodedNote = t.decoded
    ? `${formatNumber(t.decoded)} of ${formatNumber(t.heard)} heard`
    : t.heard
      ? "nothing read yet"
      : "no frames yet";

  return (
    <section className="console-live card" aria-label="Live totals since this page opened">
      <div className="live-bar">
        <span className={`live-dot${link ? ` ${link}` : ""}`}>
          <span className="pulse" aria-hidden="true" />
          {word}
        </span>
        <span className="live-since">
          counting since <b>{clock(openedAt)}</b> · {uptime(openedAt, now)}
        </span>
        <span className="live-seed">
          {history > 0
            ? `${formatNumber(history)} earlier row${history === 1 ? "" : "s"} in the list are history, not counted`
            : "no history in the list"}
        </span>
        <span className="live-last">
          {t.lastRow ? `last row ${relative(t.lastRow, now)}` : "waiting for the first live row"}
        </span>
      </div>

      <div className="live-body">
        <div className="live-cells">
          <Cell k="events" v={formatNumber(t.rows)} n={t.rows ? `${perMin} / min` : "none yet"} />
          <Cell
            k="heard"
            v={formatNumber(t.heard)}
            n={t.heard ? `last ${relative(t.lastHeard, now)}` : "none yet"}
          />
          <Cell k="decoded" v={formatNumber(t.decoded)} n={decodedNote} />
          <Cell
            k="on air"
            v={formatNumber(t.onAir)}
            tone="teal"
            n={t.onAir ? `last ${relative(t.lastOnAir, now)}` : "nothing sent yet"}
          />
          <Cell
            k="failed"
            v={formatNumber(t.failed)}
            tone={t.failed ? "red" : undefined}
            n={t.failed ? `last ${relative(t.lastFailed, now)}` : "no refused attempt"}
          />
        </div>

        <div className="live-cadence">
          <div className="live-cap">
            <span>arrivals since the page opened</span>
            <span className="live-cap-note">
              {cad
                ? `${formatNumber(t.rows)} row${t.rows === 1 ? "" : "s"} · each column ${columnWidth(cad.seconds)}`
                : "nothing to draw"}
            </span>
          </div>
          {cad ? (
            <>
              <Spark data={cad} />
              <div className="live-axis">
                <span>{clock(cad.from)}</span>
                <span>{clock(cad.from + cad.span - 1)}</span>
              </div>
            </>
          ) : (
            <div className="live-quiet">
              No live rows yet — everything in the list below is history the daemon had already logged.
            </div>
          )}
        </div>
      </div>
    </section>
  );
}

function Cell({ k, v, n, tone }: {
  k: string;
  v: string;
  n: string;
  tone?: "teal" | "red";
}) {
  return (
    <div className="live-cell">
      <span className="k">{k}</span>
      <span className={`v${tone ? ` ${tone}` : ""}`}>{v}</span>
      <span className="n">{n}</span>
    </div>
  );
}

const SPARK_W = 480;
const SPARK_H = 44;

function Spark({ data }: { data: Cadence }) {
  const n = data.counts.length;
  const colW = SPARK_W / n;
  const barW = Math.max(1, Math.min(colW, colW * 0.72));
  const usable = SPARK_H - 3;
  const barHeight = (v: number) => Math.max(1, Math.round((v / Math.max(1, data.peak)) * usable));
  const total = data.counts.reduce((a, b) => a + b, 0);

  return (
    <svg
      className="spark"
      viewBox={`0 0 ${SPARK_W} ${SPARK_H}`}
      preserveAspectRatio="none"
      role="img"
      aria-label={`${formatNumber(total)} live rows in ${n} columns, peak ${data.peak} per column`}
    >
      <line className="rule" x1="0" y1={SPARK_H - 1} x2={SPARK_W} y2={SPARK_H - 1} />
      {data.counts.map((count, i) => {
        if (!count) return null;
        const h = barHeight(count);
        return (
          <rect
            key={i}
            className="spark-bar"
            x={i * colW + (colW - barW) / 2}
            y={SPARK_H - 1 - h}
            width={barW}
            height={h}
          />
        );
      })}
    </svg>
  );
}

/** A column's width in the unit a human reads it in, not a raw second count. */
function columnWidth(seconds: number): string {
  if (seconds < 120) return `${seconds} s`;
  if (seconds < 7200) return `${(seconds / 60).toFixed(seconds % 60 ? 1 : 0)} min`;
  return `${(seconds / 3600).toFixed(1)} h`;
}
