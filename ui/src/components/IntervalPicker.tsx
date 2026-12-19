/**
 * The one control that changes **how often** an identity frame goes out.
 *
 * Three rules shape it:
 *
 * * **The range is the daemon's, never this file's.** `min_s`, `max_s` and
 *   `default_s` come from the table's own view (`interval_min_s` /
 *   `interval_max_s` / `interval_default_s`). `min_s` is what a **picker** may
 *   offer — 3 h, the operator's "as soon as 3 hours" — and it is deliberately at
 *   or above the floor the write route refuses, so a click is never answered
 *   `400`. The route's own lower floor stays reachable from a hand-written file
 *   (`[mc_advertise] interval_s = 900` is how this bench advertises), which is
 *   why the picker is a menu and not a validator.
 * * **It writes the file and says so.** Every identity write is a config
 *   write, so the note says it arms on restart; the cadence that is *actually
 *   running* is the clause beside it, from the engine.
 * * **A position's minimum is not its floor.** `[position] interval_s` accepts
 *   anything, because firmware does not refuse a small configured value — it
 *   raises a *stationary* position's effective interval to 21 960 s
 *   (`PositionModule.cpp:589-598`). So `floor_s` is shown as "goes on air as",
 *   not as a limit; pretending the editor's minimum were 21 960 would refuse a
 *   value the daemon accepts and handles correctly.
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { Clock } from "lucide-react";
import "../styles/interval.css";

/** An interval in short words: `10 m`, `47 h`, `2 d`, `30 d`. Seconds appear
 * only below a minute — an operator never reads `43200 s`, and `12 hours` is
 * two words for one number. Days start at **two days**, not at 24 h, because the
 * default cadence MeshCore's repeater ships with is 47 h and a chip that rounded
 * it to `2 d` would print a number the file does not say. Exported because the
 * identity card prints the same periods in its fallback chips, and a page that
 * formats one schedule two ways is a page that disagrees with itself. */
export function intervalLabel(seconds: number): string {
  if (seconds >= 2 * 86_400) return `${oneDecimal(seconds / 86_400)} d`;
  if (seconds >= 3_600) return `${oneDecimal(seconds / 3_600)} h`;
  if (seconds >= 60) return `${Math.round(seconds / 60)} m`;
  return `${seconds} s`;
}

/** 1.5 d, not 1.5000000000000002 — a period is a rounded thing. */
function oneDecimal(n: number): string {
  return String(Math.round(n * 10) / 10);
}

/** Cadences offered as words, from the fastest this feature is for (3 h) to the
 * route's ceiling (30 d). Which of them show is the server's: the same
 * `min_s`/`max_s` the route refuses against filter this list, so a floor that
 * moves takes the list with it and nothing here is hard-coded. The **table's own
 * default is added to the row** (`choices` below), because each of the three
 * defaults comes from its own protocol — 3 h nodeinfo, 12 h position, 47 h flood
 * advert — and a cadence a fresh install arms that the menu could not express
 * would show as an off-menu file value with no lit preset, which is the dead
 * button this component exists to avoid. Anything else is typed — the
 * exact-seconds field is always there. */
const OFFERED_S: number[] = [
  3 * 3600,
  6 * 3600,
  12 * 3600,
  24 * 3600,
  2 * 24 * 3600,
  7 * 24 * 3600,
  30 * 24 * 3600,
];

/** The word each table's cadence is about, for its summary. The keys are the
 * `table` spellings the routes take and the notices print, so one string serves
 * both. */
const NOUNS: Record<string, string> = {
  "[mc_advertise]": "advert",
  "[nodeinfo]": "nodeinfo",
  "[position]": "position",
};

export interface IntervalPickerProps {
  /** The interval the **file** arms — what this control edits. Null when the
   * daemon answered no table at all, which is an older daemon, not a zero. */
  fileInterval: number | null;
  /** The interval this run has **armed**, when it differs from the file's. */
  runningInterval?: number | null;
  min_s: number;
  max_s: number;
  default_s: number;
  /** What the **route** accepts, when it is lower than `min_s`: the typed field
   * validates against this, because a file that says `interval_s = 900` is a
   * working file the picker would never offer, and an editor that refused to
   * write it back would grey out Write over a number the daemon accepts. */
  route_min_s?: number | null;
  /** For `[position]` only: the value a smaller `interval_s` is raised to. */
  floor_s?: number | null;
  /** The table's own spelling, for the notice: `[mc_advertise]`. */
  table: string;
  /** A protocol-specific noun for identity rows whose table id is not readable. */
  noun?: string;
  disabled?: boolean;
  /** Why the control is disabled, as a tooltip. */
  why?: string | null;
  busy?: boolean;
  /** Post `interval_s`. The caller owns the write, the notice and the refetch. */
  onWrite: (seconds: number) => void;
}

export function IntervalPicker({
  fileInterval,
  runningInterval,
  min_s,
  max_s,
  default_s,
  route_min_s,
  floor_s,
  table,
  noun: nounProp,
  disabled,
  why,
  busy,
  onWrite,
}: IntervalPickerProps) {
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState<string>("");
  const closer = useRef<HTMLDetailsElement | null>(null);

  // A `<details>` stays open when React re-renders its parent, so `onToggle` is
  // the only thing that may set this — closing a write's panel is done through
  // the ref (`close()`), never by a state write that would leave the DOM's
  // `open` attribute and this flag disagreeing.
  const close = () => closer.current?.removeAttribute("open");

  // The typed value opens at what the file says, every time the panel is opened —
  // not at what was last typed and abandoned, which would write a half-edited
  // number the operator never meant to send.
  useEffect(() => {
    if (open) setDraft(String(fileInterval ?? default_s));
  }, [open, fileInterval, default_s]);

  const choices = useMemo(() => {
    // The table's own default joins the menu, deduped and sorted: see OFFERED_S.
    const all = [...OFFERED_S, default_s].filter(
      (c, i, arr) => arr.indexOf(c) === i && c >= min_s && c <= max_s,
    );
    return all.sort((a, b) => a - b);
  }, [min_s, max_s, default_s]);

  const typed = Number(draft);
  // The typed field's floor is the **route's**, not the picker's: a bench whose
  // file says `interval_s = 900` opens this box on 900, and a validity rule
  // keyed to the picker's 3 h would leave Write dead over the daemon's own
  // working number. The preset row below stays the picker's menu.
  const typedMin = Math.max(1, route_min_s ?? min_s);
  const valid =
    draft.trim() !== "" &&
    Number.isFinite(typed) &&
    Number.isInteger(typed) &&
    typed >= typedMin &&
    typed <= max_s;
  const unchanged = fileInterval !== null && valid && typed === fileInterval;
  const willRise = !!(floor_s && valid && typed < floor_s);
  const shown = fileInterval ?? runningInterval ?? null;
  // What this cadence controls, in the summary. A closed `<details>` shows only
  // its summary, and a bare "12 h" with no noun is how the operator ended up
  // asking where the advert setting is: three identical-looking chips, none of
  // them saying *advert*. Derived from `table` rather than passed in, so a caller
  // cannot add a picker whose summary disagrees with its own `table`.
  const noun = nounProp ?? NOUNS[table] ?? table;
  const runningDiffers =
    runningInterval != null && fileInterval != null && runningInterval !== fileInterval;
  // A file cadence below the picker's menu is not an error to fix: it is what a
  // hand-written config, a scripted write or this bench's own 900 s advert says.
  // The summary already prints it, so the note only has to say the menu is
  // narrower than the file, which is why no preset is lit.
  const belowPicker = fileInterval !== null && fileInterval < min_s;

  return (
    <details
      className="intv"
      ref={closer}
      onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)}
    >
      <summary
        className="intv-sum"
        title={
          disabled
            ? (why ?? "not editable right now")
            : `change the ${noun} interval (${intervalLabel(min_s)} to ${intervalLabel(max_s)})`
        }
      >
        <Clock size={12} aria-hidden="true" />
        <span className="intv-n">{noun}</span>
        <b className="intv-v">{shown === null ? "not reported" : intervalLabel(shown)}</b>
      </summary>

      <div className="intv-body">
        <div className="intv-row" role="group" aria-label="broadcast intervals">
          {choices.map((c) => (
            <button
              key={c}
              type="button"
              className={`btn sm${fileInterval === c ? " on" : ""}`}
              aria-pressed={fileInterval === c}
              title={c === default_s ? "the built-in default" : undefined}
              disabled={disabled || busy || fileInterval === c}
              onClick={() => {
                onWrite(c);
                close();
              }}
            >
              {intervalLabel(c)}
            </button>
          ))}
        </div>

        <form
          className="intv-form"
          onSubmit={(e) => {
            e.preventDefault();
            if (!valid || unchanged) return;
            onWrite(typed);
            close();
          }}
        >
          <label className="intv-typed">
            <span>or enter an exact interval</span>
            <input
              type="number"
              className="input intv-input"
              inputMode="numeric"
              min={typedMin}
              max={max_s}
              step={1}
              value={draft}
              disabled={disabled || busy}
              onChange={(e) => setDraft(e.target.value)}
              aria-describedby="intv-range"
            />
            <span>seconds</span>
          </label>
          <button
            type="submit"
            className="btn sm"
            disabled={disabled || busy || !valid || unchanged}
          >
            {busy ? "Saving…" : unchanged ? "No changes" : `Save ${noun} interval`}
          </button>
        </form>

        {/* Short clauses, one fact each: the default and what a write does,
            then the two conditions an operator can actually hit — a position
            typed under firmware's stationary raise, and a run still on the old
            cadence because the write is pending a restart. */}
        <p className="n" id="intv-range">
          Default <b>{intervalLabel(default_s)}</b> — saves the file and applies the interval.
          {belowPicker ? (
            <>
              {" "}
              Saved value <b>{intervalLabel(fileInterval as number)}</b> — faster than this menu.
            </>
          ) : null}
          {willRise ? (
            <>
              {" "}
              Broadcasts every <b>{intervalLabel(floor_s as number)}</b> — firmware raises the interval for a stationary
              position.
            </>
          ) : null}
          {runningDiffers ? (
            <>
              {" "}
              Currently broadcasting every <b>{intervalLabel(runningInterval as number)}</b>.
            </>
          ) : null}
        </p>
      </div>
    </details>
  );
}
