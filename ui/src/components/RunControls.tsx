import { useCallback, useEffect, useState } from "react";
import { CircleStop, Loader2, Power, Radio, RotateCcw } from "lucide-react";
import { RefreshCw } from "lucide-react";
import { get, post, ApiError, type RunMode, type Status } from "../api";
import { usePoll } from "../hooks/usePoll";
import { useToken } from "../context/TokenContext";
import "../styles/run.css";

/**
 * The sidebar's run control: one badge that names what this process is doing,
 * one button that changes the mode, and — when `destructive` — the stop.
 *
 * Why it lives in the sidebar at all: mode is a property of the *run*, not of a
 * page. The shutdown button used to sit in the Transmit page's right column,
 * which made ending the daemon a control of a page about sending one message.
 * It has since moved out of the sidebar's constant chrome into the two pages
 * that own a run's end (`destructive`): Config and Overview. The mode switch
 * stays everywhere, because it is the one action an operator takes mid-read.
 *
 * The badge carries the mode word itself — `RELAYING`, `MONITORING`,
 * `SCANNING` — and the card prints no explanatory sentence: the word is the
 * fact, and a clause under it was the crowding. Tooltips carry the nuance.
 *
 * Both writes are the daemon's **parked requests**, never this page's actions:
 * the scan loop owns the radio, leaves at the top of its next iteration
 * (state flush, MQTT good-bye) and, for a mode change, re-execs itself as
 * `monitor` or `run`. So every button here reports the mode the *daemon* says,
 * waits for it to move, and never claims the switch already happened.
 */

type Target = "monitor" | "run";

/** `POST /api/mode`'s answer: the parked switch (or the daemon's refusal). */
interface ModeReply {
  queued: boolean;
  radio: string;
  from: string;
  to: string;
  note: string;
}

/** A switch this page asked for that has not landed yet. `from` is the mode the
 *  request was made in — the poll ends the pending state when the mode moves
 *  away from it, because a parked request answers the old mode for one dwell. */
interface Pending {
  to: Target;
  from: string;
}

/** `onQueued` fires once a switch/restart/stop request has actually been parked
 *  by the daemon. The More sheet closes itself with it: a phone reader's next
 *  useful surface is the page the mode now shows, not a menu over it. */
export function RunControls({ onQueued, destructive = false }: { onQueued?: () => void; destructive?: boolean } = {}) {
  const { token } = useToken();
  const { data, error, refresh } = usePoll<Status>(() => get<Status>("/api/status", token), 4000, [token]);
  const [pending, setPending] = useState<Pending | null>(null);
  const [busy, setBusy] = useState<Target | "stop" | "restart" | null>(null);
  const [note, setNote] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [armed, setArmed] = useState(false);
  const [restartArmed, setRestartArmed] = useState(false);

  const live = data as Status | null;
  // One field: the daemon names its own mode. The old page read `monitor` off
  // the status document, which answers no such thing as a *mode* — a missing
  // flag read as `false`, and every run claimed to be `run` (or, once `mode`
  // was expected here, `null`, which disabled every button).
  // `typeof` guard because the field is optional in the type and, from an older
  // daemon, literally absent — `undefined ?? …` is fine, but a *number* or null
  // arriving over a mis-built proxy would otherwise slip past.
  const mode: RunMode | null = !live
    ? null
    : typeof live.mode === "string"
      ? live.mode
      : live.survey
        ? "survey"
        : live.monitor
          ? "monitor"
          : "run";

  // A parked switch is not the switch: `/api/status` answers the old mode until
  // the loop has left and the new image has bound the socket. The pending state
  // ends when the mode moves (or the answer dies, which is the re-exec itself).
  useEffect(() => {
    if (pending && mode && mode !== pending.from && mode === pending.to) setPending(null);
  }, [pending, mode]);

  useEffect(() => {
    if (!pending) return;
    const id = window.setInterval(() => void refresh(), 1000);
    return () => window.clearInterval(id);
  }, [pending, refresh]);

  const switchMode = useCallback(
    async (to: Target) => {
      setBusy(to);
      setNote(null);
      try {
        const r = await post<ModeReply>("/api/mode", { target: to }, token);
        if (!r.queued) {
          // Already in that mode: no restart, and saying "switching" would be a
          // promise the daemon did not make.
          setNote({ kind: "ok", text: r.note });
          setPending(null);
          onQueued?.();
        } else {
          setPending({ to, from: mode ?? r.from });
          setNote({ kind: "ok", text: r.note });
          onQueued?.();
        }
        void refresh();
      } catch (e) {
        const text = e instanceof ApiError ? e.message : e instanceof Error ? e.message : String(e);
        setNote({ kind: "err", text });
        setPending(null);
      } finally {
        setBusy(null);
      }
    },
    [token, mode, refresh, onQueued],
  );

  /** Re-exec the process in place with the same argv. `POST /api/restart` parks
   *  the request; the loop leaves cooperatively (state flush, MQTT good-bye),
   *  the process re-execs, and the socket / API drop and come back. So this
   *  waits for the daemon to answer again, not just for the reply. */
  const restartDaemon = useCallback(async () => {
    setBusy("restart");
    setRestartArmed(false);
    setNote(null);
    try {
      await post("/api/restart", null, token);
      onQueued?.();
      setNote({ kind: "ok", text: "restarting — the run flushes state and re-execs; this page reconnects" });
      const deadline = Date.now() + 30_000;
      // Give it a beat to actually go down first, or the reply's own request can
      // make this look answered when the old image is still alive.
      await new Promise<void>((r) => window.setTimeout(r, 700));
      while (Date.now() < deadline) {
        try {
          const s = await get<Status>("/api/status", token);
          if (s) {
            setNote({ kind: "ok", text: "restarted — this run is answering again" });
            void refresh();
            break;
          }
        } catch {
          // The old image is leaving, or the new one has not bound yet; retry.
        }
        await new Promise<void>((r) => window.setTimeout(r, 600));
      }
    } catch (e) {
      // A fabric run refuses a restart; the daemon's own words say so.
      const msg = e instanceof ApiError ? e.message : (e as Error).message;
      setNote({ kind: "err", text: msg });
    } finally {
      setBusy(null);
    }
  }, [token, refresh, onQueued]);

  const shutdown = useCallback(async () => {
    setBusy("stop");
    setNote(null);
    try {
      await post("/api/shutdown", null, token);
      onQueued?.();
      setNote({ kind: "ok", text: "stopping — the run flushes its state and exits" });
    } catch {
      setNote({ kind: "err", text: "the daemon did not answer; it may already be gone" });
      setArmed(false);
    } finally {
      setBusy(null);
    }
  }, [token, onQueued]);

  const label = pending
    ? `→ ${pending.to}…`
    : mode === null
      ? error
        ? "no answer"
        : "…"
      : mode === "run"
        ? "relaying"
        : mode === "monitor"
          ? "monitoring"
          : "scanning";
  const modeTitle =
    mode === "monitor"
      ? "Monitor only — decodes, never transmits."
      : mode === "survey"
        ? "Scanning; relaying is off until the window closes."
        : mode === "run"
          ? "Relaying — a heard frame can leave by another slot."
          : "Waiting for the daemon's first answer…";

  const canSwitch = pending === null && busy === null;
  const toRelay = mode === "monitor";
  const switching = pending?.to ?? (busy === "run" || busy === "monitor" ? busy : null);

  return (
    <div className="run-card">
      <div className="run-head">
        <span className="run-k">Run</span>
        <span
          className={`badge ${mode === "monitor" ? "amber" : mode === "survey" ? "violet" : mode === "run" ? "teal" : "dim"}`}
          title={modeTitle}
        >
          {label}
        </span>
      </div>

      {/* The transport is gone (the adapter was unplugged): the daemon keeps
       * answering, so this card is where the operator has to hear it. The
       * mode badge above still names what the *run* is doing — a relay run
       * whose radio left is still a relay run that cannot currently do it. */}
      {live?.radio_link?.state === "lost" ? (
        <p className="run-note err" role="status">
          radio link lost{live.radio_link.last_error ? ` — ${live.radio_link.last_error}` : ""}.{" "}
          {live.radio_link.note ?? "the run keeps answering while the adapter is reopened."}
          {live.radio_link.reconnect_attempts > 0
            ? ` ${live.radio_link.reconnect_attempts} reconnect attempt(s) so far.`
            : ""}
        </p>
      ) : null}

      <button
        type="button"
        className="btn sm run-btn"
        disabled={!canSwitch || mode === "survey" || (toRelay ? mode !== "monitor" : mode !== "run")}
        onClick={() => void switchMode(toRelay ? "run" : "monitor")}
        title={
          mode === "survey"
            ? "Stop the scan first — the scan page's Stop button brings relaying back"
            : toRelay
              ? "Restart into a relay run: the loop stops cooperatively and re-execs as `run`"
              : "Restart into a monitor run: monitor only, every transmit refused"
        }
      >
        {switching ? (
          <Loader2 size={13} className="spin" />
        ) : toRelay ? (
          <Radio size={13} />
        ) : (
          <CircleStop size={13} />
        )}
        {switching
          ? "Switching…"
          : mode === "survey"
            ? "Stop the scan on the Scan page"
            : toRelay
              ? "Start relaying"
              : "Monitor only"}
      </button>

      {restartArmed ? (
        <div className="run-confirm">
          <button type="button" className="btn sm" disabled={busy !== null} onClick={() => void restartDaemon()}>
            {busy === "restart" ? <Loader2 size={13} className="spin" /> : <RefreshCw size={13} />}
            {busy === "restart" ? "Restarting…" : "Confirm restart"}
          </button>
          <button type="button" className="btn sm ghost" onClick={() => setRestartArmed(false)} disabled={busy !== null}>
            Cancel
          </button>
        </div>
      ) : destructive && armed ? (
        <div className="run-confirm">
          <button type="button" className="btn sm danger" disabled={busy !== null} onClick={() => void shutdown()}>
            {busy === "stop" ? <Loader2 size={13} className="spin" /> : <Power size={13} />}
            {busy === "stop" ? "Stopping…" : "Confirm stop"}
          </button>
          <button type="button" className="btn sm ghost" onClick={() => setArmed(false)} disabled={busy !== null}>
            <RotateCcw size={13} />
            Cancel
          </button>
        </div>
      ) : (
        <>
          <button
            type="button"
            className="btn sm ghost run-btn"
            onClick={() => setRestartArmed(true)}
            disabled={busy !== null || pending !== null}
            title="Re-read the config from disk: the loop exits cooperatively (state flush, MQTT good-bye) and the process re-execs with the same argv"
          >
            <RefreshCw size={13} />
            Restart daemon…
          </button>
          {destructive ? (
            <button type="button" className="btn sm ghost run-btn" onClick={() => setArmed(true)} disabled={busy !== null}>
              <Power size={13} />
              Stop daemon…
            </button>
          ) : null}
        </>
      )}

      {note ? (
        <p className={`run-note${note.kind === "err" ? " err" : ""}`} role="status">
          {note.text}
        </p>
      ) : null}
    </div>
  );
}
