import { Power } from "lucide-react";
import { useCallback, useRef, useState } from "react";
import { ApiError, get, postRestart, type Status } from "../api";

/**
 * The write confirmation's own fix: `POST /api/restart` parks the request, the
 * scan loop leaves cooperatively (state flush, MQTT good-bye) and the process
 * re-execs on the same port — so this waits for the daemon to answer again, not
 * just for the reply, or the button would claim a restart that is still under
 * way. Same contract as the sidebar's Restart and the offer in the /slots box;
 * the phases are the three words that carry it.
 *
 * It lives beside the confirmation because a config write that answers
 * `restart_required` is only half-done until the run loads the file — and an
 * operator holding a phone should not have to know where the sidebar keeps its
 * restart.
 */
export function RestartButton({
  onDone,
  disabled,
}: {
  /** Called once the daemon answers again — the page re-reads its views. */
  onDone?: () => void;
  disabled?: boolean;
}) {
  const [phase, setPhase] = useState<"idle" | "sending" | "polling" | "done" | "failed">("idle");
  const [msg, setMsg] = useState<string | null>(null);
  const inFlight = useRef(false);

  const run = useCallback(async () => {
    if (inFlight.current) return;
    inFlight.current = true;
    setPhase("sending");
    setMsg(null);
    try {
      try {
        await postRestart();
      } catch (e) {
        if (e instanceof ApiError) {
          // The daemon answered and said no — carry its words, keep offering.
          setPhase("failed");
          setMsg(`restart was refused — ${e.message}`);
          return;
        }
        // No HTTP answer: the reply and the daemon's exit race, so the restart
        // may still be under way. Let the poll decide, not this throw.
      }
      setPhase("polling");
      const deadline = Date.now() + 30_000;
      // Give it a beat to actually go down first, or the reply's own request
      // can make this look answered while the old image is still alive.
      await new Promise<void>((r) => window.setTimeout(r, 700));
      while (Date.now() < deadline) {
        try {
          const s = await get<Status>("/api/status");
          if (s) {
            setPhase("done");
            onDone?.();
            return;
          }
        } catch {
          // The old image is leaving, or the new one has not bound yet.
        }
        await new Promise<void>((r) => window.setTimeout(r, 600));
      }
      setPhase("failed");
      setMsg("no answer from the daemon after restart — check it is running");
    } finally {
      inFlight.current = false;
    }
  }, [onDone]);

  const busy = phase === "sending" || phase === "polling";
  const label = phase === "done" ? "Restarted" : busy ? "Restarting…" : "Restart daemon";
  return (
    <>
      <button
        type="button"
        className={phase === "done" ? "btn sm" : "btn primary sm"}
        onClick={() => void run()}
        disabled={disabled || busy || phase === "done"}
        title={
          phase === "done"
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
