import { useCallback, useRef, useState } from "react";
import { ApiError, get, postRestart, type Status } from "../api";

/**
 * The one implementation of "ask the daemon to reload, and mean it".
 *
 * `POST /api/restart` parks a request; it does not touch the process. The scan
 * loop — which owns the radio — sees it at the top of its next iteration, leaves
 * through the same cooperative exit a `shutdown` takes (state flush, MQTT
 * good-bye) and then the process re-execs itself in place, same PID, same port.
 * So the reply proves the request was parked and nothing else: the proof is the
 * daemon answering **again** afterwards, which is what `waitForDaemon` polls for.
 *
 * Two surfaces use `useDaemonRestart` (the `Restart daemon` button, the sidebar's
 * pending-restart control) and both need to *ask*. A third — the write
 * confirmation under a config write that reloaded the run by itself — must only
 * **wait**, so it uses `waitForDaemon` alone. Parking a restart where one is
 * already parked would be a second radio gap, which is why the two are separate
 * exports rather than one hook with a flag: a caller cannot post by accident.
 */

export type RestartPhase = "idle" | "sending" | "polling" | "done" | "failed";

/** How long to wait for the new image to bind. Generous on purpose: the exit is
 *  measured in milliseconds, but a run leaves at the top of its next iteration,
 *  and a dwell on SF11/250 is seconds. */
const DEADLINE_MS = 30_000;
/** The reply and the exit race, so a poll started immediately can read the *old*
 *  image's own answer and call it the new one. Let it go down first. */
const SETTLE_MS = 700;

/** Wait for the daemon to answer again. True when it did, false on the deadline. */
export async function waitForDaemon(deadlineMs = DEADLINE_MS): Promise<boolean> {
  await new Promise<void>((r) => window.setTimeout(r, SETTLE_MS));
  const deadline = Date.now() + deadlineMs;
  while (Date.now() < deadline) {
    try {
      const s = await get<Status>("/api/status");
      if (s) return true;
    } catch {
      // The old image is leaving, or the new one has not bound yet.
    }
    await new Promise<void>((r) => window.setTimeout(r, 600));
  }
  return false;
}

/**
 * Park a reload and wait for the daemon to come back.
 *
 * `onDone` fires only on the proof — the daemon answering again — because every
 * caller uses it to re-read the views the reload changed. A refusal (a
 * `[[radios]]` fabric, the one run that will not re-exec) keeps its own message
 * and never calls `onDone`.
 */
export function useDaemonRestart(onDone?: () => void) {
  const [phase, setPhase] = useState<RestartPhase>("idle");
  const [msg, setMsg] = useState<string | null>(null);
  const inFlight = useRef(false);

  const run = useCallback(async () => {
    if (inFlight.current) return phase === "done";
    inFlight.current = true;
    setPhase("sending");
    setMsg(null);
    try {
      try {
        await postRestart();
      } catch (e) {
        if (e instanceof ApiError) {
          // The daemon answered and said no — carry its words verbatim and keep
          // offering the control; a refusal is not a retry loop.
          setPhase("failed");
          setMsg(e.message);
          return false;
        }
        // No HTTP answer at all: the reply raced the exit, so the restart may
        // well be under way. Let the poll decide, not this throw.
      }
      setPhase("polling");
      if (await waitForDaemon()) {
        setPhase("done");
        onDone?.();
        return true;
      }
      setPhase("failed");
      setMsg("The daemon did not respond after restarting — check that it is still running.");
      return false;
    } finally {
      inFlight.current = false;
    }
  }, [onDone, phase]);

  const reset = useCallback(() => {
    setPhase("idle");
    setMsg(null);
  }, []);

  return {
    phase,
    msg,
    run,
    reset,
    busy: phase === "sending" || phase === "polling",
    done: phase === "done",
  };
}
