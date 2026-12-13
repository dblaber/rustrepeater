import { Power } from "lucide-react";
import { useDaemonRestart } from "../hooks/useDaemonRestart";

/**
 * The write confirmation's own fix: ask the daemon to reload and wait for it to
 * answer again, because the reply only proves the request was parked. See
 * `useDaemonRestart` for what actually happens between the two answers.
 *
 * It lives beside a confirmation because a config write that could not reload
 * itself — `restart: false`, or a `[[radios]]` fabric that refuses to re-exec a
 * process serving every radio — is only half-done until the run loads the file,
 * and an operator holding a phone should not have to know where the sidebar
 * keeps its restart.
 */
export function RestartButton({
  onDone,
  disabled,
}: {
  /** Called once the daemon answers again — the page re-reads its views. */
  onDone?: () => void;
  disabled?: boolean;
}) {
  const { msg, run, busy, done } = useDaemonRestart(onDone);
  const label = done ? "Restarted" : busy ? "Restarting…" : "Restart daemon";
  return (
    <>
      <button
        type="button"
        className={done ? "btn sm" : "btn primary sm"}
        onClick={() => void run()}
        disabled={disabled || busy || done}
        title={
          done
            ? "the daemon restarted on the file it now holds"
            : "the daemon exits cleanly and starts again on the same port"
        }
      >
        <Power size={14} /> {label}
      </button>
      {msg ? <span className="wo-restart-msg">{msg}</span> : null}
    </>
  );
}
