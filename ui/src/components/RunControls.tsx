import { useCallback, useEffect, useState } from "react";
import { CircleOff, CircleStop, Loader2, Power, Radio, RotateCcw } from "lucide-react";
import { RefreshCw } from "lucide-react";
import { get, post, ApiError, type RunMode, type Status } from "../api";
import { usePoll } from "../hooks/usePoll";
import { useDaemonRestart } from "../hooks/useDaemonRestart";
import { useAuth } from "../context/AuthContext";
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
 * `SCANNING`, `ANALYZING` — and the card prints no explanatory sentence: the word is the
 * fact, and a clause under it was the crowding. Tooltips carry the nuance.
 *
 * The one button beside the badge is named for what it does — **Switch to
 * monitor mode** / **Switch to relay mode**, the operator's words, not
 * "Monitor only" — and in a scan run there is no mode to switch to: relaying is
 * off until the window closes, so that button is **Stop scan now**, which is the
 * same cooperative exit through `POST /api/scan/stop` and brings relaying back.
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

/** `POST /api/scan/stop`'s answer: the window is closing and `resumes` names the
 *  mode that comes back — `run` or `monitor`, which this run was before the scan. */
interface ScanStopReply {
  queued: boolean;
  resumes: string;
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
  const credential = useAuth().version();
  const { data, error, refresh } = usePoll<Status>(() => get<Status>("/api/status"), 4000, [credential]);
  const [pending, setPending] = useState<Pending | null>(null);
  const [busy, setBusy] = useState<Target | "stop" | "restart" | "scan" | "spectrum" | null>(null);
  const [note, setNote] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [armed, setArmed] = useState(false);
  const [restartArmed, setRestartArmed] = useState(false);

  const live = data as Status | null;
  // The file and this process, as the daemon answered it. `true` is the one value
  // that lights the pending control; `false` is "this run is running the file" and
  // `null`/absent is *unknown* — a run with no file, or a file it could not read
  // this instant — which must not light a button that promises to apply nothing.
  const pendingConfig = live?.config?.pending === true;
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
      : live.spectrum
        ? "spectrum"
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
        const r = await post<ModeReply>("/api/mode", { target: to });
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
    [credential, mode, refresh, onQueued],
  );

  /** Re-exec the process in place with the same argv, and wait for the daemon to
   *  answer again — `POST /api/restart` only proves the request was parked. The
   *  parking and the poll live in `useDaemonRestart`, which the write
   *  confirmations use too, so no surface can claim a restart on a weaker
   *  condition than another one does. */
  const restart = useDaemonRestart(() => {
    setNote({ kind: "ok", text: "restarted" });
    void refresh();
  });
  const restartDaemon = useCallback(async () => {
    setRestartArmed(false);
    setNote(null);
    onQueued?.();
    await restart.run();
  }, [onQueued, restart]);

  const shutdown = useCallback(async () => {
    setBusy("stop");
    setNote(null);
    try {
      await post("/api/shutdown", null);
      onQueued?.();
      setNote({ kind: "ok", text: "stopping…" });
    } catch {
      setNote({ kind: "err", text: "no answer — it may already be gone" });
      setArmed(false);
    } finally {
      setBusy(null);
    }
  }, [credential, onQueued]);

  /** Close a scan window early. A scan run has no mode to switch *to* — relaying
   *  is off until the window closes — so this is the run control it does have.
   *  `resumes` is what the daemon says comes back, so the pending state ends when
   *  the mode moves away from `survey` into that mode. */
  const stopScan = useCallback(async () => {
    setBusy("scan");
    setNote(null);
    try {
      const r = await post<ScanStopReply>("/api/scan/stop", null);
      setNote({ kind: "ok", text: r.note });
      setPending({ to: r.resumes === "monitor" ? "monitor" : "run", from: "survey" });
      onQueued?.();
      void refresh();
    } catch (e) {
      const text = e instanceof ApiError ? e.message : e instanceof Error ? e.message : String(e);
      setNote({ kind: "err", text });
    } finally {
      setBusy(null);
    }
  }, [refresh, onQueued]);

  /** The analyzer has the same cooperative exit as a survey, but its own
   * endpoint and wording. The resume mode comes from the daemon, not from a
   * guess made by this card. */
  const stopSpectrum = useCallback(async () => {
    setBusy("spectrum");
    setNote(null);
    try {
      const r = await post<ScanStopReply>("/api/spectrum/stop", null);
      setNote({ kind: "ok", text: r.note });
      setPending({ to: r.resumes === "monitor" ? "monitor" : "run", from: "spectrum" });
      onQueued?.();
      void refresh();
    } catch (e) {
      const text = e instanceof ApiError ? e.message : e instanceof Error ? e.message : String(e);
      setNote({ kind: "err", text });
    } finally {
      setBusy(null);
    }
  }, [refresh, onQueued]);

  const label = pending
    ? `→ ${pending.to === "run" ? "relaying" : "monitoring"}…`
    : mode === null
      ? error
        ? "no answer"
        : "…"
      : mode === "run"
        ? "relaying"
        : mode === "monitor"
          ? "monitoring"
          : mode === "spectrum"
            ? "analyzing"
            : "scanning";
  const modeTitle =
    mode === "monitor"
      ? "Receive-only mode — packets are decoded, never relayed."
      : mode === "survey"
        ? "Frequency scan — relaying is off until the window closes."
        : mode === "spectrum"
          ? "RX-only spectrum analyzer — relaying is off until analysis stops."
          : mode === "run"
          ? "Relay mode — heard packets can be relayed."
          : "Waiting for the daemon's first answer…";

  const canSwitch = pending === null && busy === null;
  const toRelay = mode === "monitor";
  const switching = pending?.to ?? (busy === "run" || busy === "monitor" ? busy : null);

  return (
    <div className="run-card">
      <div className="run-head">
        <span className="run-k">Run</span>
        <span
          className={`badge ${mode === "monitor" ? "amber" : mode === "survey" || mode === "spectrum" ? "violet" : mode === "run" ? "teal" : "dim"}`}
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
          Radio connection lost{live.radio_link.last_error ? ` — ${live.radio_link.last_error}` : ""}.{" "}
          {live.radio_link.note ?? "the dashboard and MQTT stay available while the radio is reconnected."}
          {live.radio_link.reconnect_attempts > 0
            ? ` ${live.radio_link.reconnect_attempts} reconnection attempt${live.radio_link.reconnect_attempts === 1 ? "" : "s"} so far.`
            : ""}
        </p>
      ) : null}

      {mode === "survey" || mode === "spectrum" ? (
        // A passive mode has no mode switch to offer: its own stop action is
        // the honest run control, and both endpoints use the same cooperative
        // exit and resume the daemon's recorded previous mode.
        <button
          type="button"
          className="btn sm run-btn"
          disabled={busy !== null || pending !== null}
          onClick={() => void (mode === "spectrum" ? stopSpectrum() : stopScan())}
          title={mode === "spectrum" ? "Stop the analyzer; the previous mode resumes" : "Stop the frequency scan; relay mode resumes when it ends"}
        >
          {pending || busy === "scan" || busy === "spectrum" ? <Loader2 size={13} className="spin" /> : <CircleOff size={13} />}
          {pending || busy === "scan" || busy === "spectrum"
            ? mode === "spectrum" ? "Stopping analyzer…" : "Stopping scan…"
            : mode === "spectrum" ? "Stop analyzer" : "Stop scan now"}
        </button>
      ) : (
        <button
          type="button"
          className="btn sm run-btn"
          disabled={!canSwitch || (toRelay ? mode !== "monitor" : mode !== "run")}
          onClick={() => void switchMode(toRelay ? "run" : "monitor")}
          title={
            toRelay
              ? "Restart in relay mode: the daemon reloads and starts relaying"
              : "Restart in receive-only mode: transmissions are refused"
          }
        >
          {switching ? (
            <Loader2 size={13} className="spin" />
          ) : toRelay ? (
            <Radio size={13} />
          ) : (
            <CircleStop size={13} />
          )}
          {switching ? "Switching…" : toRelay ? "Switch to relay mode" : "Switch to monitor mode"}
        </button>
      )}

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
          {/* A file this run has not loaded gets the loud version of the same
              control, one click and no confirm step: this is the button the
              operator was asked to hunt for, and the run card is the one place
              that is on every page. A write normally reloads the run by itself,
              so `pending` is the exceptional case — a `[[radios]]` fabric, whose
              daemon refuses to re-exec a process serving every radio, or an edit
              made in a terminal no route ever saw. `null` is unknown (no file, or
              a file unreadable right now) and lights nothing. */}
          {pendingConfig ? (
            <button
              type="button"
              className="btn sm primary run-btn"
              onClick={() => void restartDaemon()}
              disabled={restart.busy || busy !== null || pending !== null}
              title={
                live?.config?.path
                  ? `${live.config.path} has changes this run has not loaded`
                  : "the config file has changes this run has not loaded"
              }
            >
              {restart.busy ? <Loader2 size={13} className="spin" /> : <RefreshCw size={13} />}
              {restart.busy ? "Restarting…" : "Restart to apply"}
            </button>
          ) : (
            <button
              type="button"
              className="btn sm ghost run-btn"
              onClick={() => setRestartArmed(true)}
              disabled={busy !== null || pending !== null}
              title="Re-read the config file and restart the daemon"
            >
              <RefreshCw size={13} />
              Restart daemon…
            </button>
          )}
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
