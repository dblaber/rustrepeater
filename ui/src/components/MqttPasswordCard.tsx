import { useEffect, useRef, useState } from "react";
import { Eye, EyeOff, KeyRound, RotateCcw } from "lucide-react";
import { ApiError, postMqtt, type MqttFile, type MqttWriteResult } from "../api";
import { RestartButton } from "./RestartButton";
import { WriteOutcome, type WriteOutcomeProps } from "./WriteOutcome";
import "../styles/password.css";

/**
 * The broker password, as a card of its own.
 *
 * It used to be one input inside the MQTT panel, and that panel's **Save button
 * only appeared once another field had moved** — so typing a password into a form
 * nobody had touched left the operator with a filled field and no button. The
 * admin credential has had its own card here for a while (`PasswordCard`), and the
 * broker password is the same kind of thing: one secret, written and never read.
 *
 * Three rules it keeps from that card, and one it cannot:
 *
 * * **The value never comes back.** No echo, no byte length, nothing in
 *   `localStorage`; the fields are cleared on submit and on unmount. The route's
 *   `new_toml` and `diff` are deliberately not rendered, as on `/channels` — a page
 *   must not paint server text that carries the secret line on the assumption the
 *   server masked it.
 * * **A refusal is the daemon's sentence, verbatim.** A peer the listener will not
 *   take a secret from (`[web] key_edits = "loopback"`) says which door to use;
 *   paraphrasing it loses the remedy.
 * * **One write, one key.** The body carries `password` and nothing else (`""` is
 *   the route's removal), so this card can never carry an unrelated half-edited
 *   field into the file.
 * * **What it cannot keep is the no-restart answer**: unlike the admin password,
 *   which the running listener swaps in place, the credential is read once at
 *   startup by each publisher thread. So the confirmation ends in a
 *   `Restart daemon` button instead of "checks now".
 */
export interface MqttPasswordCardProps {
  /** The file's `[mqtt]` table — the half this card writes. */
  file?: MqttFile | null;
  /** Re-read it after a write, so the badge describes the file as it is now. */
  onWritten: () => void;
}

export function MqttPasswordCard({ file, onWritten }: MqttPasswordCardProps) {
  const [open, setOpen] = useState(false);
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [show, setShow] = useState(false);
  const [busy, setBusy] = useState<"" | "set" | "clear">("");
  const [askClear, setAskClear] = useState(false);
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);
  const closer = useRef<HTMLDetailsElement | null>(null);

  // The typed password lives inside this mounted card and nowhere else.
  useEffect(
    () => () => {
      setNext("");
      setConfirm("");
    },
    [],
  );

  const pwStated = file?.password?.set === true;
  const pwEnv = typeof file?.password_env === "string" ? file.password_env : null;
  const mismatch = confirm.length > 0 && confirm !== next;
  const ready = next.length > 0 && next === confirm;

  const send = async (body: { password: string }, mode: "set" | "clear") => {
    if (busy) return;
    setBusy(mode);
    setOutcome(null);
    try {
      const res = await postMqtt(body);
      setNext("");
      setConfirm("");
      setAskClear(false);
      setShow(false);
      setOutcome(describe(res, onWritten));
      if (mode === "clear") closer.current?.removeAttribute("open");
      onWritten();
    } catch (e) {
      setOutcome({
        kind: "err",
        title: "Not written",
        line: e instanceof ApiError ? e.message : (e as Error).message,
      });
    } finally {
      setBusy("");
    }
  };

  // The title follows the file's own `password` line — a file that names a
  // variable this daemon never saw holds nothing, so its verb is *set*. The badge
  // is the other half: where a credential would come from.
  const badge = pwEnv ? (pwStated ? "env + file" : "env var") : pwStated ? "password set" : "no password";

  return (
    <details
      className="pw"
      ref={closer}
      onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)}
    >
      <summary className="pw-sum">
        <KeyRound size={12} aria-hidden="true" />
        <span className="pw-title">
          {pwStated ? "Change the broker password" : "Set the broker password"}
        </span>
        <span className={`badge ${pwStated || pwEnv ? "teal" : "amber"}`}>{badge}</span>
      </summary>

      <div className="pw-body">
        <p className="n">
          {pwEnv
            ? pwStated
              ? `The file names ${pwEnv} and holds a password: the variable wins while it is set, the password is the fallback.`
              : `The file names ${pwEnv} and holds no password.`
            : pwStated
              ? "The file holds a password. No endpoint reads one back, so this field starts blank."
              : "No password is set, so the broker sees an anonymous connect."}
        </p>

        <form
          className="pw-form"
          onSubmit={(e) => {
            e.preventDefault();
            void send({ password: next }, "set");
          }}
        >
          <label className="pw-field">
            <span>Broker password</span>
            <input
              className="input"
              type={show ? "text" : "password"}
              // `new-password`: the browser offering the credential this write
              // replaces would put the old secret in the field meant to replace it.
              autoComplete="new-password"
              value={next}
              onChange={(e) => setNext(e.target.value)}
              placeholder={pwStated ? "type to replace" : "store one here"}
              required
            />
          </label>

          <label className="pw-field">
            <span>Repeat it</span>
            <input
              className="input"
              type={show ? "text" : "password"}
              autoComplete="new-password"
              value={confirm}
              onChange={(e) => setConfirm(e.target.value)}
              aria-invalid={mismatch}
              required
            />
          </label>

          <div className="pw-row">
            <button type="button" className="btn sm ghost" onClick={() => setShow((s) => !s)}>
              {show ? <EyeOff size={13} /> : <Eye size={13} />}
              {show ? "Hide" : "Show"}
            </button>
            <button type="submit" className="btn sm primary" disabled={!ready || busy !== ""}>
              <KeyRound size={13} />
              {busy === "set" ? "Writing…" : "Save broker password"}
            </button>
          </div>
        </form>

        {mismatch ? <p className="n pw-hint">The two do not match yet.</p> : null}

        {pwStated && !askClear ? (
          <button
            type="button"
            className="btn sm ghost"
            disabled={busy !== ""}
            onClick={() => setAskClear(true)}
          >
            <RotateCcw size={13} />
            Remove the stored password
          </button>
        ) : null}
        {askClear ? (
          <div className="notice warn" role="status">
            <span>
              Removes <code>[mqtt] password</code>; the broker may refuse the connect.{" "}
              <button
                type="button"
                className="btn sm ghost"
                disabled={busy !== ""}
                onClick={() => void send({ password: "" }, "clear")}
              >
                {busy === "clear" ? "Writing…" : "Remove it"}
              </button>{" "}
              <button type="button" className="btn sm ghost" onClick={() => setAskClear(false)}>
                Keep it
              </button>
            </span>
          </div>
        ) : null}

        {outcome ? <WriteOutcome {...outcome} className="pw-outcome" /> : null}

        {open ? (
          <p className="n pw-where">
            Writes <code>[mqtt] password</code> to the config file with the same <code>.bak</code>{" "}
            and <code>0600</code> receipt as every edit; a refusal leaves it byte-identical.
          </p>
        ) : null}
      </div>
    </details>
  );
}

/** The box every write ends in: `Config updated` and the button that makes it
 * live. Which credential is now in use is the card's own line above, and the
 * daemon's `warnings` — that a named variable won, or that a dead one was
 * dropped — go in verbatim. */
function describe(res: MqttWriteResult, reload: () => void): WriteOutcomeProps {
  return {
    kind: "ok",
    title: res.changed ? "Config updated" : "Config unchanged",
    line: null,
    details: [],
    warnings: res.warnings ?? [],
    wrote: res.written ?? null,
    backup: res.backup ?? null,
    children:
      res.changed && res.restart_required ? <RestartButton onDone={reload} /> : null,
  };
}
