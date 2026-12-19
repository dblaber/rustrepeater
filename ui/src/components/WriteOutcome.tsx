import { AlertTriangle, CheckCircle2, Loader2 } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { waitForDaemon } from "../hooks/useDaemonRestart";
import { RestartButton } from "./RestartButton";
import "../styles/write-outcome.css";

/**
 * The two words a config write's answer carries.
 *
 * `Config updated` because what moved is the file, and the box must not claim it
 * changed the run before the run has loaded it. `No changes` because a write that
 * moved nothing is not a failure and not a warning — it is the operator pressing
 * the button twice, and the honest answer is two words about the file rather than
 * a sentence about why nothing happened.
 *
 * One function because three pages had the same ternary and /slots had a third
 * wording (`Already saved`) for the same fact.
 */
export function writeTitle(changed: boolean): string {
  return changed ? "Config updated" : "No changes";
}

/**
 * The live line under a write the daemon is already reloading for.
 *
 * Mounted only when the answer said `restarting`, and it **only waits**: the
 * reload was parked by the write, so there is nothing left to ask for. Parking a
 * second restart from here would be a real second radio gap whenever the loop
 * took the first request before this component mounted — the daemon answered
 * `restarting`, which is a statement that the wait has already begun, not an
 * offer. So this uses `waitForDaemon` (the same pacing and deadline the button
 * uses) and never `run()`, which posts.
 *
 * `onApplied` fires on the proof — the daemon answering again — which is when the
 * page re-reads the views the reload changed.
 */
function Applying({ onApplied }: { onApplied?: () => void }) {
  const [phase, setPhase] = useState<"waiting" | "done" | "failed">("waiting");
  const [msg, setMsg] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    // Once per mount: the mount *is* the write's answer, and a re-render must not
    // start a second wait against a daemon that is already on its way back.
    void waitForDaemon().then((up) => {
      if (!live) return;
      if (up) {
        setPhase("done");
        onApplied?.();
      } else {
        setPhase("failed");
        setMsg("The daemon did not respond after restarting — check that it is still running.");
      }
    });
    return () => {
      live = false;
    };
    // The wait is tied to the mount, not to the callback's identity: `onApplied`
    // is an inline closure at every call site and would restart the effect on
    // every render of the page.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  if (phase === "waiting") {
    return (
      <div className="wo-apply">
        <Loader2 size={13} className="spin" /> Applying changes…
      </div>
    );
  }
  if (phase === "done") {
    return (
      <div className="wo-apply done">
        <CheckCircle2 size={13} /> Applied
      </div>
    );
  }
  return <div className="wo-apply err">{msg}</div>;
}

export interface WriteOutcomeProps {
  kind: "ok" | "warn" | "err";
  /** Short and past tense: `Written`, `Removed`, `Refused` — or, where the
   * page knows which control moved, what the operator touched and the state
   * it is now in (`MeshCore adverts off`). */
  title: string;
  /** One clause — the daemon's own `note` when it answered with one. */
  line?: string | null;
  /** The daemon parked its own reload for this write, so the box waits for the
   *  run to come back on the new file instead of telling the operator to ask. */
  restarting?: boolean;
  /** Called when the daemon answers again after its own reload. */
  onApplied?: () => void;
  /** At most two facts the flags do not carry (a channel hash moved, a peer has
   *  to adopt a key). Nulls are dropped. */
  details?: (string | null | undefined)[];
  /** Verbatim from the daemon, never rephrased into other words. */
  warnings?: string[];
  /** The file the route wrote, as a chip — a path, never key material. */
  wrote?: string | null;
  backup?: string | null;
  /** Where the page wants it: the box carries no outer margin of its own. */
  className?: string;
  /** A control that belongs to the answer — the /slots `Restart daemon`. */
  children?: ReactNode;
}

/**
 * The box a write ends in.
 *
 * One flex row — icon, then one body column — because `.notice` in `styles.css`
 * is `display: flex`, and the wall the operator showed me was exactly that: an
 * outcome box with five direct `<p>`/`<ul>`/`<div>` children, each of which the
 * shared rule turned into its own narrow column of wrapped prose. The body is
 * one element here, so a page cannot make that mistake again.
 *
 * The shape is also the copy rule: a title, one clause, at most two facts. What
 * a write *did* is carried by `changed` / `written` / `restart_required` /
 * `matches_running`; a confirmation that recites them in prose says nothing and
 * pushes the one useful sentence off the screen. The daemon's `note` goes in
 * `line` because it is the fact only the run knows, and a refusal goes there
 * whole — those words are the answer, not padding.
 */
export function WriteOutcome({
  kind,
  title,
  line,
  restarting,
  onApplied,
  details,
  warnings,
  wrote,
  backup,
  className,
  children,
}: WriteOutcomeProps) {
  const facts = (details ?? []).filter((d): d is string => !!d);
  const Icon = kind === "ok" ? CheckCircle2 : AlertTriangle;
  // A write that parked its own reload prints no clause, because every note the
  // daemon can send there says the same thing the live line is about to show with
  // a spinner attached (`restarting`), and a fallback like "restart to apply"
  // under a box that is already restarting contradicts itself. The daemon's word
  // stays in the JSON for a script to read; here it would be printed twice.
  const clause = restarting ? null : line;
  return (
    <section
      className={`notice write-outcome ${kind}${className ? ` ${className}` : ""}`}
      aria-live="polite"
    >
      <Icon className="wo-icon" size={16} />
      <div className="wo-body">
        <div className="wo-title">{title}</div>
        {clause ? <div className="wo-line">{clause}</div> : null}
        {restarting ? <Applying onApplied={onApplied} /> : null}
        {facts.length ? (
          <ul className="wo-facts">
            {facts.map((d) => (
              <li key={d}>{d}</li>
            ))}
          </ul>
        ) : null}
        {warnings && warnings.length ? (
          <ul className="wo-facts wo-warnings">
            {warnings.map((w) => (
              <li key={w}>{w}</li>
            ))}
          </ul>
        ) : null}
        {wrote || backup ? (
          <div className="wo-chips">
            {wrote ? (
              <span className="chip">
                file <b>{wrote}</b>
              </span>
            ) : null}
            {backup ? (
              <span className="chip">
                backup <b>{backup}</b>
              </span>
            ) : null}
          </div>
        ) : null}
        {children ? <div className="wo-action">{children}</div> : null}
      </div>
    </section>
  );
}

/** The fields every config write answers, which is all this builder reads. Kept
 * structural (not one of `api.ts`'s named result types) because seven routes
 * answer this shape and only some of them share a TypeScript interface. */
export interface WriteAnswer {
  changed: boolean;
  restart_required: boolean;
  restarting?: boolean;
  note?: string | null;
  warnings?: string[] | null;
  written?: string | null;
  backup?: string | null;
}

/**
 * The confirmation every config write ends in, so seven routes cannot produce
 * seven wordings of one fact.
 *
 * `onApplied` is the reload's second half: it fires when the daemon answers again
 * after its own restart, which is when a page re-reads the views the file changed.
 * The Restart button is offered only when the daemon did **not** park a reload for
 * this write — a box that is already reloading does not need a button, and a page
 * that rendered one would offer a second restart for the same edit. That is also
 * the `[[radios]]` fabric case (`restarting: false` because the daemon refuses to
 * re-exec a process serving every radio), where the button is the only way left.
 *
 * `extra` lets a page add what only it knows (`details`, a different title for an
 * action it named) without copying the rest.
 */
export function writeOutcome(
  res: WriteAnswer,
  onApplied: () => void,
  extra?: Partial<WriteOutcomeProps>,
): WriteOutcomeProps {
  const restarting = res.restarting === true;
  return {
    kind: "ok",
    title: writeTitle(res.changed),
    line: res.note ?? null,
    restarting,
    onApplied,
    warnings: res.warnings ?? [],
    wrote: res.written ?? null,
    backup: res.backup ?? null,
    children:
      !restarting && res.changed && res.restart_required ? (
        <RestartButton onDone={onApplied} />
      ) : null,
    ...extra,
  };
}
