/**
 * The one control that changes **how often** an identity frame goes out.
 *
 * It exists because the cadence is a decision, not a detail: the daemon's default
 * is one advert, one nodeinfo and one position every twelve hours, and an operator
 * who wants to be findable sooner should have to say so on purpose rather than
 * open a config file. Three rules shape it:
 *
 * * **The range is the daemon's, never this file's.** `min_s`, `max_s` and
 *   `default_s` come from `effective.<table>` (`interval_min_s` /
 *   `interval_max_s` / `interval_default_s`), which are the same constants the
 *   route refuses against. A picker with a hard-coded floor is a picker that
 *   offers a value the server answers `400` to — which reads as a broken button.
 * * **It writes the file and says so.** Every identity write is a config write, so
 *   the note is the same one the rest of the card carries: written, restart to arm.
 *   The cadence that is *actually running* is the chip beside it, from the engine.
 * * **A position's minimum is not its floor.** `[position] interval_s` accepts
 *   anything, because firmware does not refuse a small configured value — it raises
 *   a *stationary* position's effective interval to 21 960 s
 *   (`PositionModule.cpp:589-598`). So `floor_s` is shown as "goes on air as", not
 *   as a limit; pretending the editor's minimum were 21 960 would refuse a value
 *   the daemon accepts and handles correctly.
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { Clock } from "lucide-react";
import { period } from "../format";
import "../styles/interval.css";

/** Cadences offered as words. Anything else is typed: the list is a starting
 * point, and an operator who wants 5 minutes should get 5 minutes and nothing
 * else. The labels are this file's; the number format is `format.ts::period`, the
 * one the rest of the dashboard prints a schedule with. Sorted by length, so the
 * picker reads as a dial rather than a hash. */
const OFFERED_S: { s: number; label: string }[] = [
  { s: 5 * 60, label: "every 5 min" },
  { s: 15 * 60, label: "every 15 min" },
  { s: 30 * 60, label: "every 30 min" },
  { s: 3600, label: "hourly" },
  { s: 3 * 3600, label: "every 3 h" },
  { s: 6 * 3600, label: "every 6 h" },
  { s: 12 * 3600, label: "every 12 h" },
  { s: 24 * 3600, label: "daily" },
  { s: 3 * 24 * 3600, label: "every 3 days" },
  { s: 7 * 24 * 3600, label: "weekly" },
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
  /** For `[position]` only: the value a smaller `interval_s` is raised to. */
  floor_s?: number | null;
  /** The table's own spelling, for the notice: `[mc_advertise]`. */
  table: string;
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
  floor_s,
  table,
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

  const choices = useMemo(
    () => OFFERED_S.filter((c) => c.s >= min_s && c.s <= max_s),
    [min_s, max_s],
  );

  const typed = Number(draft);
  const valid =
    draft.trim() !== "" &&
    Number.isFinite(typed) &&
    Number.isInteger(typed) &&
    typed >= min_s &&
    typed <= max_s;
  const unchanged = fileInterval !== null && valid && typed === fileInterval;
  const willRise = !!(floor_s && valid && typed < floor_s);
  const shown = fileInterval ?? runningInterval ?? null;
  // What this cadence controls, in the summary. A closed `<details>` shows only
  // its summary, and "every 12 h" with no noun is how the operator ended up
  // asking where the advert setting is: three identical-looking chips, none of
  // them saying *advert*. Derived from `table` rather than passed in, so a caller
  // cannot add a picker whose summary disagrees with its own `table`.
  const noun = NOUNS[table] ?? table;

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
            : `change ${table} interval_s (the route takes ${min_s}…${max_s} s)`
        }
      >
        <Clock size={12} aria-hidden="true" />
        <span className="intv-n">{noun}</span>
        <span className="intv-k">every</span>
        <b className="intv-v">{shown === null ? "not reported" : period(shown)}</b>
      </summary>

      <div className="intv-body">
        <div className="intv-row" role="group" aria-label="preset cadences">
          {choices.map((c) => (
            <button
              key={c.s}
              type="button"
              className={`btn sm${fileInterval === c.s ? " on" : ""}`}
              aria-pressed={fileInterval === c.s}
              disabled={disabled || busy || fileInterval === c.s}
              onClick={() => {
                onWrite(c.s);
                close();
              }}
            >
              {c.label}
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
            <span>or exactly</span>
            <input
              type="number"
              className="input intv-input"
              inputMode="numeric"
              min={min_s}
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
            {busy ? "Writing…" : unchanged ? "Already set" : "Write"}
          </button>
        </form>

        <p className="n" id="intv-range">
          {min_s === 1 ? (
            <>Any value is accepted; the default is {period(default_s)}. </>
          ) : (
            <>
              {period(min_s)} is the floor this route refuses anything under; the
              default is {period(default_s)}.{" "}
            </>
          )}
          {willRise ? (
            <>
              This one is below the stationary floor, so it goes on air as{" "}
              <b>{period(floor_s as number)}</b> — every receiver drops a repeated
              fixed position, which is firmware&rsquo;s own raise, not a refusal.
            </>
          ) : (
            <>
              Writes <code>{table} interval_s</code>; it arms at the next restart.
            </>
          )}
          {runningInterval != null &&
          fileInterval != null &&
          runningInterval !== fileInterval ? (
            <>
              {" "}
              This run is on <b>{period(runningInterval)}</b> until then.
            </>
          ) : null}
        </p>
      </div>
    </details>
  );
}
