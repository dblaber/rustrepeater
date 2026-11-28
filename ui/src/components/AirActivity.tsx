import { useEffect, useMemo, useRef, useState } from "react";
import { useEvents } from "../hooks/useEvents";
import { useNow } from "../hooks/useNow";
import { formatNumber, relative } from "../format";
import "../styles/activity.css";

/** How many marks the trail keeps. Fixed, so the strip cannot grow. */
const TRAIL = 24;
/** A lamp stays lit this long after the frame that lit it. */
const LIT_S = 10;

/** A frame the radio heard: the PHY hit and the decrypt that came out of it. */
const isRx = (kind: string) => kind.startsWith("rx-") || kind.startsWith("dec-");

/**
 * A frame this radio actually put on the air — which is a narrower set than the
 * kinds that *look* like transmitting:
 *
 * - `tx` is the on-air receipt (`on air slot … mode=… irq=…`), the moment the
 *   queued frame left, and the only kind logged for a relay.
 * - `mc-adv` is logged only on the `Ok` arm of `emit_frame`, so it is on air too.
 * - `tx-mt`/`tx-mc`/`bridge` are the *decision* to forward (`mc fwd`, `bridge ->
 *   slot`) and include the lines that decided NOT to send (`mc fwd skip`,
 *   `bridge drop`). `tx-err`, `tx-refused` and `mc-adv-err` are attempts that
 *   failed. Lighting a lamp for any of those would make it lie, so none of them
 *   count here — the caption says so instead.
 *
 * A peer's copy of our frame arrives as `rx-mc` (we heard it), so it lights RX,
 * which is the truthful reading.
 */
const isTx = (kind: string) => kind === "tx" || kind === "mc-adv";

/**
 * Live air activity: one lamp for what the radio hears, one for what we put on
 * the air, plus what the event stream this page holds has counted.
 *
 * The stream is owned by <EventsProvider>; this is a second view over it, never
 * a second websocket. The pulse is keyed off `cursor`-adjacent state — the seq
 * numbers we have already accounted for — so a flash means "a frame arrived",
 * once per frame, and the counts come from the same buffer the /events console
 * renders. The lit/unlit state is clock-derived and the flash is seq-derived, so
 * a skewed client clock can dim a lamp but never invent a transmission.
 */
export function AirActivity() {
  const { status, events } = useEvents();
  const now = useNow();
  const [pulse, setPulse] = useState({ rx: 0, tx: 0 });
  const lastSeq = useRef<number | null>(null);

  useEffect(() => {
    if (!events.length) return;
    const baseline = lastSeq.current;
    // The first non-empty batch is the backlog the daemon hands out when the
    // stream opens (the REST seed, then the WS `backlog` frame): those frames
    // landed before this page existed, so adopt them without flashing. The one
    // exception is a single-event first batch — an idle stream whose first frame
    // is arriving now, which is exactly what the lamp is for.
    const fresh =
      baseline === null
        ? events.length === 1
          ? events
          : []
        : events.filter((e) => e.seq > baseline);
    lastSeq.current = Math.max(baseline ?? 0, events[events.length - 1].seq);

    let rx = 0;
    let tx = 0;
    for (const e of fresh) {
      if (isRx(e.kind)) rx += 1;
      else if (isTx(e.kind)) tx += 1;
    }
    if (rx || tx) setPulse((p) => ({ rx: p.rx + rx, tx: p.tx + tx }));
  }, [events]);

  const totals = useMemo(() => {
    let heard = 0;
    let decoded = 0;
    let sent = 0;
    let lastRx = 0;
    let lastTx = 0;
    for (const e of events) {
      if (isRx(e.kind)) {
        if (e.kind.startsWith("dec-")) decoded += 1;
        else heard += 1;
        if (e.ts > lastRx) lastRx = e.ts;
      } else if (isTx(e.kind)) {
        sent += 1;
        if (e.ts > lastTx) lastTx = e.ts;
      }
    }
    return { heard, decoded, sent, lastRx, lastTx };
  }, [events]);

  // Oldest-last walking backwards, then reversed: newest at the right edge.
  const trail = useMemo(() => {
    const marks: Array<"rx" | "tx"> = [];
    for (let i = events.length - 1; i >= 0 && marks.length < TRAIL; i -= 1) {
      const kind = events[i].kind;
      if (isRx(kind)) marks.push("rx");
      else if (isTx(kind)) marks.push("tx");
    }
    return marks.reverse();
  }, [events]);

  const live = status === "live";
  const link = live ? "live" : status === "connecting" ? "connecting" : "reconnecting";
  const linkTone = live ? "teal" : status === "connecting" ? "dim" : "amber";
  const lit = (ts: number) => live && ts > 0 && now >= ts && now - ts <= LIT_S;
  const pad = TRAIL - trail.length;
  const staleNote = live
    ? ""
    : `stream ${link} — no new events reaching this page, so the lamps stay dark`;

  return (
    <section className="air-activity card" aria-label="Air activity">
      <div className="air-row">
        <div className="air-leds">
          <span
            className={`air-led rx${lit(totals.lastRx) ? " hot" : ""}`}
            title={
              live
                ? "rx-mt, rx-mc, dec-mt, dec-mc — a frame this radio heard"
                : `${link}: no frames reaching the page`
            }
          >
            <span className={`air-dot${pulse.rx > 0 ? " flash" : ""}`} key={`rx-${pulse.rx}`} aria-hidden="true">
              {pulse.rx > 0 ? <span className="air-ripple" /> : null}
            </span>
            <span className="tag">RX</span>
            <span className="cnt">{formatNumber(totals.heard)}</span>
          </span>

          <span
            className={`air-led tx${lit(totals.lastTx) ? " hot" : ""}`}
            title={
              live
                ? "tx, mc-adv — the frame left this radio (a decision to repeat is not yet that)"
                : `${link}: no transmits reaching the page`
            }
          >
            <span className={`air-dot${pulse.tx > 0 ? " flash" : ""}`} key={`tx-${pulse.tx}`} aria-hidden="true">
              {pulse.tx > 0 ? <span className="air-ripple" /> : null}
            </span>
            <span className="tag">TX</span>
            <span className="cnt">{formatNumber(totals.sent)}</span>
          </span>
        </div>

        <span
          className="air-trail"
          role="img"
          title={`the last ${TRAIL} frames, newest at the right: a tall solid mark was heard, a short outlined one is ours`}
          aria-label={`Air trace, newest at the right: ${
            trail.filter((m) => m === "rx").length
          } heard and ${trail.filter((m) => m === "tx").length} sent, of the last ${TRAIL} frames.`}
        >
          {Array.from({ length: TRAIL }, (_, i) => {
            const mark = i < pad ? null : trail[i - pad];
            return <span key={i} className={`air-mark${mark ? ` ${mark}` : " empty"}`} />;
          })}
        </span>

        <span className={`badge ${linkTone}`} title={live ? "event stream open" : staleNote}>
          {link}
        </span>
      </div>

      <div className="air-counts" role="status" aria-live="polite" aria-atomic="false">
        <span>
          heard <b>{formatNumber(totals.heard)}</b>
        </span>
        <span className="sep">·</span>
        <span>
          decoded <b>{formatNumber(totals.decoded)}</b>
        </span>
        <span className="sep">·</span>
        <span>
          sent <b>{formatNumber(totals.sent)}</b>
        </span>
        <span className="sep">·</span>
        <span>last heard {relative(totals.lastRx, now)}</span>
        <span>last sent {relative(totals.lastTx, now)}</span>
        {live ? null : <span className="air-stale">{staleNote}</span>}
      </div>

      <p className="n">
        RX flashes on a frame the radio heard, again when one decrypts. TX flashes only on the <code>on air</code>{" "}
        receipt and on an advert that left — the <code>mc fwd</code> and <code>bridge</code> lines that decide a repeat
        are earlier and may never be followed by a transmit, so they do not light it. Counts are of the events this page
        holds: the daemon&rsquo;s recent tail (max 1000), including frames that landed before it opened.
      </p>
    </section>
  );
}
