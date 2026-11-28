import { useEffect, useMemo, useRef, useState } from "react";
import { Pause, Play, Trash2, RefreshCw, AlertTriangle, Inbox } from "lucide-react";
import { useEvents } from "../hooks/useEvents";
import { clock, splitEventLine } from "../format";
import type { LogEvent } from "../api";

/**
 * Console event kinds, grouped the way the operator reads them: what came in,
 * what left, what we advertised, and raw PHY/status noise. Chips are per group,
 * so twelve kinds stay four controls.
 */
const KIND_GROUPS: Array<{ label: string; kinds: string[] }> = [
  { label: "rx", kinds: ["rx-mt", "rx-mc", "dec-mt", "dec-mc"] },
  { label: "tx", kinds: ["tx", "tx-mt", "tx-mc", "tx-refused", "tx-err"] },
  { label: "adv", kinds: ["mc-adv", "mc-adv-err"] },
  { label: "phy", kinds: ["phy"] },
];
const KIND_GROUP = new Map(KIND_GROUPS.flatMap((g) => g.kinds.map((k) => [k, g.label])));
const groupOf = (kind: string) => KIND_GROUP.get(kind) ?? "phy";

/**
 * Live event console. The stream is owned by <EventsProvider>; this is a view
 * over it. "Pause" freezes the displayed list at the moment of the click — new
 * events keep buffering in the hook, so resume is a re-attach, never a re-sync.
 * Clear hides what is already here; re-sync pulls anything the stream missed.
 */
export function EventsConsole() {
  const { status, events, lagged, truncated, resync, clear, cursor } = useEvents();
  const [paused, setPaused] = useState(false);
  const [frozen, setFrozen] = useState<LogEvent[] | null>(null);
  const [activeGroups, setActiveGroups] = useState<Set<string>>(new Set());
  const listRef = useRef<HTMLDivElement>(null);
  const stick = useRef(true);

  const groupCounts = useMemo(() => {
    const m = new Map<string, number>();
    for (const e of events) m.set(groupOf(e.kind), (m.get(groupOf(e.kind)) ?? 0) + 1);
    return m;
  }, [events]);

  const matches = (e: LogEvent) => !activeGroups.size || activeGroups.has(groupOf(e.kind));
  const filtered = useMemo(() => events.filter(matches), [events, activeGroups]);
  const shown = paused && frozen ? frozen.filter(matches) : filtered;
  const frozenSeqs = useMemo(() => new Set((frozen ?? []).map((e) => e.seq)), [frozen]);
  const newSincePause = paused && frozen ? filtered.filter((e) => !frozenSeqs.has(e.seq)).length : 0;

  // Stick to the bottom unless the user has scrolled up; re-stick on resume.
  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
  }, [shown.length]);

  useEffect(() => {
    const el = listRef.current;
    if (!el || !stick.current) return;
    el.scrollTop = el.scrollHeight;
  }, [shown, paused]);

  useEffect(() => {
    if (!paused) stick.current = true;
  }, [paused]);

  const toggleGroup = (label: string) => {
    setActiveGroups((prev) => {
      const next = new Set(prev);
      if (next.has(label)) next.delete(label);
      else next.add(label);
      return next;
    });
  };

  const pause = () => {
    setFrozen(filtered);
    setPaused(true);
  };
  const resume = () => {
    setFrozen(null);
    setPaused(false);
    stick.current = true;
  };

  const latest = shown.length ? shown[shown.length - 1] : null;

  return (
    <div className="console-wrap">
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
            <button type="button" className="kind-chip" onClick={() => setActiveGroups(new Set())} title="show everything">
              all
            </button>
          ) : null}
        </div>
        <div style={{ marginLeft: "auto", display: "flex", gap: 8 }}>
          {paused ? (
            <button type="button" className="btn sm" onClick={resume} title="resume the live stream">
              <Play size={14} /> Resume{newSincePause > 0 ? ` (${newSincePause} new)` : ""}
            </button>
          ) : (
            <button type="button" className="btn sm ghost" onClick={pause} title="freeze the list">
              <Pause size={14} /> Pause
            </button>
          )}
          <button type="button" className="btn sm ghost" onClick={() => void resync()} title="re-sync from the cursor">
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

      <div
        className="event-list"
        ref={listRef}
        onScroll={(e) => {
          const el = e.currentTarget;
          stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
        }}
      >
        {shown.length === 0 ? (
          <div className="empty">
            <div className="big"><Inbox size={30} strokeWidth={1.5} /></div>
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
          {paused ? " · frozen" : ""}
        </span>
        <span>{latest ? `last ${clock(latest.ts)} · cursor ${cursor}` : "no events yet"}</span>
      </div>
    </div>
  );
}
