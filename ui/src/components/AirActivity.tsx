import { useMemo } from "react";
import { useEvents } from "../hooks/useEvents";
import { useNow } from "../hooks/useNow";
import type { ConditionView } from "../api";
import { NoiseBrief } from "./NoisePanel";
import { formatNumber, relative } from "../format";
import { isOnAirKind, isRxKind, liveRows, tally } from "../live";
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

/**
 * What counts as heard, decoded and on the air is defined once, in `live.ts`:
 * the events console tallies the same kinds, and the two must not drift apart.
 */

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
/** The Overview's `/api/noise` poll, handed down rather than re-issued here, so
 * one request feeds both this card and the brief below and the two cannot print
 * different numbers for the same window. */
export interface AirActivityNoise {
  data: ConditionView | null;
  loading: boolean;
  error: Error | null;
}

export function AirActivity({ noise }: { noise: AirActivityNoise }) {
  const { status, events, liveFrom } = useEvents();
  const now = useNow();

  /** Frames that arrived while we were listening. History is not traffic. */
  const live = useMemo(() => liveRows(events, liveFrom), [events, liveFrom]);

  const totals = useMemo(() => {
    const t = tally(live);
    return { heard: t.heard, decoded: t.decoded, sent: t.onAir, lastRx: t.lastHeard, lastTx: t.lastOnAir };
  }, [live]);

  // Oldest-last walking backwards, then reversed: newest at the right edge.
  const trail = useMemo(() => {
    const marks: Array<"rx" | "tx"> = [];
    for (let i = live.length - 1; i >= 0 && marks.length < TRAIL; i -= 1) {
      const kind = live[i].kind;
      if (isRxKind(kind)) marks.push("rx");
      else if (isOnAirKind(kind)) marks.push("tx");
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
    : `live updates ${link} — no new packets; indicators stay dark`;

  return (
    <section className="air-activity card" aria-label="Live activity">
      {/* One strip: the two lamps, then what the page has counted, then the
          trail at the right edge with the stream's own state beside it. The
          numbers are one line because they are a summary of the same frames
          the lamps are lit by — splitting them into a second full-width band
          left the card with more rule than content.

          Each lamp carries its own "last" stamp inside its pill: two bare
          `last heard` / `last sent` tokens floating in the counts row gave a
          reader no way to tell which stamp described receiving and which
          describing transmitting, and the lamp's word and count right beside
          each one are the context those tokens lacked. */}
      <div className="air-row">
        <div className="air-leds">
          <span
            className={`air-led rx${lit(totals.lastRx) ? " hot" : ""}`}
            title={
              streaming
                ? "packets heard; the time shown is the newest packet"
                : `${link}: no packets reaching the page`
            }
          >
            <span className={`air-dot${totals.heard > 0 ? " flash" : ""}`} key={`rx-${totals.heard}`} aria-hidden="true">
              {totals.heard > 0 ? <span className="air-ripple" /> : null}
            </span>
            <span className="tag">RX</span>
            <span className="cnt">{formatNumber(totals.heard)}</span>
            <span className="air-when">last heard {relative(totals.lastRx, now)}</span>
          </span>

          <span
            className={`air-led tx${lit(totals.lastTx) ? " hot" : ""}`}
            title={
              streaming
                ? "transmissions this radio sent; the time shown is the newest transmission"
                : `${link}: no transmissions reaching the page`
            }
          >
            <span className={`air-dot${totals.sent > 0 ? " flash" : ""}`} key={`tx-${totals.sent}`} aria-hidden="true">
              {totals.sent > 0 ? <span className="air-ripple" /> : null}
            </span>
            <span className="tag">TX</span>
            <span className="cnt">{formatNumber(totals.sent)}</span>
            <span className="air-when">last sent {relative(totals.lastTx, now)}</span>
          </span>
        </div>

        <div className="air-counts" role="status" aria-live="polite" aria-atomic="false">
          <span>
            decoded events <b>{formatNumber(totals.decoded)}</b>
          </span>
          {streaming ? null : <span className="air-stale">{staleNote}</span>}
        </div>

        <span
          className="air-trail"
          role="img"
          title={`last ${TRAIL} packet events since this page opened — solid = heard, outlined = sent by this radio`}
          aria-label={`Packet trace, newest at the right: ${
            trail.filter((m) => m === "rx").length
          } heard, ${trail.filter((m) => m === "tx").length} sent, of the last ${TRAIL} packet events.`}
        >
          {Array.from({ length: TRAIL }, (_, i) => {
            const mark = i < pad ? null : trail[i - pad];
            return <span key={i} className={`air-mark${mark ? ` ${mark}` : " none"}`} />;
          })}
        </span>

        <span className={`badge air-link ${linkTone}`} title={streaming ? "live updates connected" : staleNote}>
          {link}
        </span>
      </div>

      {/* The compact channel-condition lines. The full panel is on /metrics; this
          is the same data, and the poll that feeds it belongs to the Overview, so
          the channel-use card above and these lines are one read of one window. */}
      <NoiseBrief data={noise.data} loading={noise.loading} error={noise.error?.message ?? null} />

      <details className="inline-help air-help">
        <summary>About this card</summary>
        <div className="page-help-body">
          <p>RX lights when this page hears a packet.</p>
          <p>
            TX lights only on confirmed transmissions, including relays and identity broadcasts; a decision
            to relay does not light it.
          </p>
          <p>A lamp goes dark {LIT_S} s after its frame, so silence reads as silence.</p>
          <p>Counts are this page&rsquo;s own; the cards above are the run&rsquo;s totals.</p>
          <p>
            An unmeasured value reads &ldquo;—&rdquo;, never 0 dBm. Silence is this run&rsquo;s
            sampling, not a verdict.
          </p>
        </div>
      </details>
    </section>
  );
}
