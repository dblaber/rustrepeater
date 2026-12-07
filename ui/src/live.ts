/**
 * One definition of what the live event stream means, shared by the two
 * surfaces that count it: the overview's air-activity strip (`AirActivity.tsx`)
 * and the events console's since-open totals (`EventsConsole.tsx`).
 *
 * None of this is the daemon's totals. The daemon's own counters live behind
 * `/api/status` and the per-minute series; these are a *reader's* tally of what
 * one page has watched arrive. That is why [`live_rows`] drops everything at or
 * below `liveFrom`: that is the history the page was handed when it opened (the
 * REST seed, the WS backlog, and the tail the daemon restored from `[state]`),
 * and counting it would light lamps for frames that happened before anyone was
 * watching.
 */
import type { LogEvent } from "./api";

/** A frame the radio heard: the PHY hit (`rx-*`) or its decrypt (`dec-*`). */
export const isRxKind = (kind: string): boolean =>
  kind.startsWith("rx-") || kind.startsWith("dec-");

/** The second half of a hearing: a frame that was not only received but read. */
export const isDecodeKind = (kind: string): boolean => kind.startsWith("dec-");

/**
 * A frame this radio actually put on the air — which is narrower than the kinds
 * that look like transmitting. `tx` is the on-air receipt (`on air slot … mode=
 * … irq=…`), and `mc-adv`/`nodeinfo`/`position` are the three scheduled
 * broadcasts, logged only on the `Ok` arm of `emit_frame`. The decision lines
 * (`tx-mt`, `tx-mc`, `bridge`) include the ones that decided *not* to send, and
 * the `-err`/`tx-refused` kinds are attempts that failed; neither is a
 * transmit.
 */
export const isOnAirKind = (kind: string): boolean =>
  kind === "tx" || kind === "mc-adv" || kind === "nodeinfo" || kind === "position";

/** An attempt that did not become a frame on the air. Never lights a TX lamp. */
export const isFailureKind = (kind: string): boolean =>
  kind === "tx-refused" ||
  kind === "tx-err" ||
  kind === "mc-adv-err" ||
  kind === "nodeinfo-err" ||
  kind === "position-err";

/**
 * The rows that arrived while this page was listening, oldest first.
 *
 * `liveFrom` is the highest `seq` that was already in the daemon's log when the
 * page read it, so anything above it is fan-out the page saw happen. It only
 * moves forward, including across a reconnect, because lowering it would turn
 * frames missed while offline into pulses.
 */
export function liveRows(events: readonly LogEvent[], liveFrom: number): LogEvent[] {
  return events.filter((e) => e.seq > liveFrom);
}

export interface LiveTally {
  /** Every live row, whatever its kind. */
  rows: number;
  /** `rx-mt` + `rx-mc`: every hearing the PHY reported. */
  heard: number;
  /** `dec-mt` + `dec-mc`: the subset of those that was read. */
  decoded: number;
  /** `tx` + `mc-adv` + `nodeinfo` + `position`: frames that really left. */
  onAir: number;
  /** Refused or errored attempts — not transmits. */
  failed: number;
  firstRow: number;
  lastRow: number;
  lastHeard: number;
  lastOnAir: number;
  lastFailed: number;
}

/** Tally a live slice once, so every surface counts the same kinds. */
export function tally(live: readonly LogEvent[]): LiveTally {
  const t: LiveTally = {
    rows: 0,
    heard: 0,
    decoded: 0,
    onAir: 0,
    failed: 0,
    firstRow: 0,
    lastRow: 0,
    lastHeard: 0,
    lastOnAir: 0,
    lastFailed: 0,
  };
  for (const e of live) {
    t.rows += 1;
    if (!t.firstRow || e.ts < t.firstRow) t.firstRow = e.ts;
    if (e.ts > t.lastRow) t.lastRow = e.ts;
    if (isRxKind(e.kind)) {
      if (isDecodeKind(e.kind)) t.decoded += 1;
      else t.heard += 1;
      if (e.ts > t.lastHeard) t.lastHeard = e.ts;
    } else if (isOnAirKind(e.kind)) {
      t.onAir += 1;
      if (e.ts > t.lastOnAir) t.lastOnAir = e.ts;
    }
    if (isFailureKind(e.kind)) {
      t.failed += 1;
      if (e.ts > t.lastFailed) t.lastFailed = e.ts;
    }
  }
  return t;
}

/** How many columns the cadence plot is allowed to draw. */
const MAX_COLUMNS = 56;

export interface Cadence {
  /** Rows per column, oldest first. */
  counts: number[];
  /** Seconds of daemon time in one column. */
  seconds: number;
  /** Unix seconds that the first column starts on. */
  from: number;
  /** Seconds covered by all the columns together. */
  span: number;
  /** The tallest column — the plot's own scale. */
  peak: number;
}

/**
 * The live rows binned into at most [`MAX_COLUMNS`] columns of equal width.
 *
 * A page can stay open for hours, so the column width grows with the elapsed
 * window instead of the DOM filling with one rect per second. Binning by the
 * daemon's own `ts` means the plot never mixes in the client clock; the caption
 * states the width, because "each column is 40 s" changes how a spike reads.
 */
export function cadence(live: readonly LogEvent[]): Cadence | null {
  if (live.length === 0) return null;
  let min = live[0].ts;
  let max = live[0].ts;
  for (const e of live) {
    if (e.ts < min) min = e.ts;
    if (e.ts > max) max = e.ts;
  }
  const span = Math.max(1, max - min + 1);
  const seconds = Math.max(1, Math.ceil(span / MAX_COLUMNS));
  const columns = Math.floor((max - min) / seconds) + 1;
  const counts = new Array<number>(columns).fill(0);
  for (const e of live) {
    const i = Math.floor((e.ts - min) / seconds);
    if (i >= 0 && i < columns) counts[i] += 1;
  }
  let peak = 0;
  for (const c of counts) if (c > peak) peak = c;
  return { counts, seconds, from: min, span: columns * seconds, peak };
}
