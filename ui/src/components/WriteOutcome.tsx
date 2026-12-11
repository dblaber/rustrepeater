import { AlertTriangle, CheckCircle2 } from "lucide-react";
import type { ReactNode } from "react";
import "../styles/write-outcome.css";

/** The restart half of a confirmation, in the words that carry it. */
export function restartLine(restartRequired: boolean): string {
  return restartRequired ? "restart to apply" : "no restart needed";
}

export interface WriteOutcomeProps {
  kind: "ok" | "warn" | "err";
  /** Short and past tense: `Written`, `Removed`, `Refused` — or, where the
   * page knows which control moved, what the operator touched and the state
   * it is now in (`MeshCore adverts off`). */
  title: string;
  /** One clause — the daemon's own `note` when it answered with one. */
  line?: string | null;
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
  details,
  warnings,
  wrote,
  backup,
  className,
  children,
}: WriteOutcomeProps) {
  const facts = (details ?? []).filter((d): d is string => !!d);
  const Icon = kind === "ok" ? CheckCircle2 : AlertTriangle;
  return (
    <section
      className={`notice write-outcome ${kind}${className ? ` ${className}` : ""}`}
      aria-live="polite"
    >
      <Icon className="wo-icon" size={16} />
      <div className="wo-body">
        <div className="wo-title">{title}</div>
        {line ? <div className="wo-line">{line}</div> : null}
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
                wrote <b>{wrote}</b>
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
