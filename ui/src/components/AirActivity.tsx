import { useMemo } from "react";
import { useEvents } from "../hooks/useEvents";
import { useNow } from "../hooks/useNow";
import { usePoll } from "../hooks/usePoll";
import { useToken } from "../context/TokenContext";
import { getNoise } from "../api";
import { NoiseBrief } from "./NoisePanel";
import { formatNumber, relative } from "../format";
import "../styles/activity.css";
// The brief's own classes live with the panel it is the compact half of; the
// import is here as well so this component carries the styles it renders.
import "../styles/noise.css";

/** How many marks the trail keeps. Fixed, so the strip cannot grow. */
const TRAIL = 24;

/** How long a lamp stays lit after the frame that lit it — and why two seconds.
 *
 * A lamp lit longer than the gap between frames can never be *seen* to go out,
 * and "did it go out" is the only thing that tells an operator the radio is
 * still answering. This bench's air delivers a frame every 8.5 s at the median
 * and every 20 s at the 90th percentile (210 frames over 2 239 s), so a window
 * of ten seconds — an earlier value here — left the RX lamp lit essentially all
 * the time and made a healthy receiver look stuck. Two seconds is a LED's own
 * linger: catchable in the corner of the eye, short enough that a quiet air
 * looks quiet. It describes the page, not the chip: the radio's RX window ends
 * with its dwell or its frame, whichever comes first. */
const LIT_S = 2;

/** A frame the radio heard: the PHY hit and the decrypt that came out of it. */
const isRx = (kind: string) => kind.startsWith("rx-") || kind.startsWith("dec-");

/**
 * A frame this radio actually put on the air — which is a narrower set than the
 * kinds that *look* like transmitting:
 *
 * - `tx` is the on-air receipt (`on air slot … mode=… irq=…`), the moment the
 *   queued frame left, and the only kind logged for a relay.
 * - `mc-adv` and `nodeinfo` are the two identity broadcasts, logged only on the
 *   `Ok` arm of `emit_frame`, so the frame is on air when they appear. A repeater
 *   that announces itself has to be seen to do it: an advert the operator cannot
 *   see a lamp light for is indistinguishable from one that never left.
 * - `tx-mt`/`tx-mc`/`bridge` are the *decision* to forward (`mc fwd`, `bridge ->
 *   slot`) and include the lines that decided NOT to send (`mc fwd skip`,
 *   `bridge drop`). `tx-err`, `tx-refused`, `mc-adv-err` and `nodeinfo-err` are
 *   attempts that failed. Lighting a lamp for any of those would make it lie, so
 *   none of them count here — the caption says so instead.
 *
 * A peer's copy of our frame arrives as `rx-mc` (we heard it), so it lights RX,
 * which is the truthful reading.
 */
const isTx = (kind: string) => kind === "tx" || kind === "mc-adv" || kind === "nodeinfo";

/**
 * Live air activity: one lamp for what the radio hears, one for what we put on
 * the air, plus what the live event stream has delivered to this page.
 *
 * The stream is owned by <EventsProvider>; this is a second view over it, never
 * a second websocket. Everything here is graded by `liveFrom`, so it counts only
 * frames that arrived *while this page was listening* — not the REST seed, not
 * the websocket's backlog, and not the tail the daemon restored from
 * `[state] file`. That distinction is the whole design: a page opened half an
 * hour into a run can be handed a thousand old frames, and if those count as
 * traffic the lamps are lit before a single thing has happened on the air.
 *
 * The flash is seq-derived (a new live event, once each) and the lit/unlit state
 * is clock-derived from the event's own timestamp, so a skewed client clock can
 * dim a lamp but never invent a frame.
 */
export function AirActivity() {
  const { status, events, liveFrom } = useEvents();
  const now = useNow();
  const { token } = useToken();

  // The compact floor/cadence lines are a second view of the same daemon, not a
  // second feed: `GET /api/noise` is REST-polled here at the daemon's own default
  // window because this card has no window control — the panel on /metrics is the
  // one that changes what is asked. Slower than the 5 s counter poll on purpose:
  // the rings hold one row a second, so asking more often cannot learn more.
  const noise = usePoll(() => getNoise(token), 10000, [token]);

  /** Frames that arrived while we were listening. History is not traffic. */
  const live = useMemo(() => events.filter((e) => e.seq > liveFrom), [events, liveFrom]);

  const totals = useMemo(() => {
    let heard = 0;
    let decoded = 0;
    let sent = 0;
    let lastRx = 0;
    let lastTx = 0;
    for (const e of live) {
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
  }, [live]);

  // Oldest-last walking backwards, then reversed: newest at the right edge.
  const trail = useMemo(() => {
    const marks: Array<"rx" | "tx"> = [];
    for (let i = live.length - 1; i >= 0 && marks.length < TRAIL; i -= 1) {
      const kind = live[i].kind;
      if (isRx(kind)) marks.push("rx");
      else if (isTx(kind)) marks.push("tx");
    }
    return marks.reverse();
  }, [live]);

  const streaming = status === "live";
  const link = streaming ? "live" : status === "connecting" ? "connecting" : "reconnecting";
  const linkTone = streaming ? "teal" : status === "connecting" ? "dim" : "amber";
  // Absolute difference on purpose: a client clock a few seconds behind the
  // daemon must not be able to keep a lamp permanently dark, which is
  // indistinguishable from a lamp that is stuck lit. Only a live event can light
  // one at all, and the counters do not depend on either clock.
  const lit = (ts: number) => streaming && ts > 0 && Math.abs(now - ts) <= LIT_S;
  const pad = TRAIL - trail.length;
  const staleNote = streaming
    ? ""
    : `stream ${link} — no new events reaching this page, so the lamps stay dark`;
  const litNote = `lit for ${LIT_S} s after a frame; this bench's air delivers one every 8-20 s`;

  return (
    <section className="air-activity card" aria-label="Air activity">
      <div className="air-row">
        <div className="air-leds">
          <span
            className={`air-led rx${lit(totals.lastRx) ? " hot" : ""}`}
            title={
              streaming
                ? `rx-mt, rx-mc, dec-mt, dec-mc — a frame this radio heard. ${litNote}`
                : `${link}: no frames reaching the page`
            }
          >
            <span className={`air-dot${totals.heard > 0 ? " flash" : ""}`} key={`rx-${totals.heard}`} aria-hidden="true">
              {totals.heard > 0 ? <span className="air-ripple" /> : null}
            </span>
            <span className="tag">RX</span>
            <span className="cnt">{formatNumber(totals.heard)}</span>
          </span>

          <span
            className={`air-led tx${lit(totals.lastTx) ? " hot" : ""}`}
            title={
              streaming
                ? `tx, mc-adv, nodeinfo — the frame left this radio (a decision to repeat is not yet that). ${litNote}`
                : `${link}: no transmits reaching the page`
            }
          >
            <span className={`air-dot${totals.sent > 0 ? " flash" : ""}`} key={`tx-${totals.sent}`} aria-hidden="true">
              {totals.sent > 0 ? <span className="air-ripple" /> : null}
            </span>
            <span className="tag">TX</span>
            <span className="cnt">{formatNumber(totals.sent)}</span>
          </span>
        </div>

        <span
          className="air-trail"
          role="img"
          title={`the last ${TRAIL} frames since this page opened, newest at the right: a tall solid mark was heard, a short outlined one is ours`}
          aria-label={`Air trace, newest at the right: ${
            trail.filter((m) => m === "rx").length
          } heard and ${trail.filter((m) => m === "tx").length} sent, of the last ${TRAIL} frames.`}
        >
          {Array.from({ length: TRAIL }, (_, i) => {
            const mark = i < pad ? null : trail[i - pad];
            return <span key={i} className={`air-mark${mark ? ` ${mark}` : " none"}`} />;
          })}
        </span>

        <span className={`badge ${linkTone}`} title={streaming ? "event stream open" : staleNote}>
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
        {streaming ? null : <span className="air-stale">{staleNote}</span>}
      </div>

      <NoiseBrief
        data={noise.data}
        loading={noise.loading}
        error={noise.error?.message ?? null}
      />

      <details className="help-note">
        <summary aria-label="Air activity help">?</summary>
        <p className="n">
          RX flashes on a frame the radio heard, again when one decrypts. TX flashes only on the <code>on air</code>{" "}
          receipt and on an advert that left — the <code>mc fwd</code> and <code>bridge</code> lines that decide a repeat
          are earlier and may never be followed by a transmit, so they do not light it. A lamp goes dark {LIT_S} s after
          the frame that lit it, so a quiet air reads as quiet. Everything on this row is what <em>this page</em> has
          watched happen since it opened; the daemon&rsquo;s own totals for the run are the cards above, the per-minute
          series on the metrics tab, and the condition lines below — which are the daemon&rsquo;s window and need a
          daemon new enough to answer <code>/api/noise</code>.
        </p>
      </details>
    </section>
  );
}
