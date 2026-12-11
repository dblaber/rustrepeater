import { useEffect, useRef, useState } from "react";
import { Eye, EyeOff, KeyRound, RotateCcw } from "lucide-react";
import { ApiError, postMqtt, type MqttFile, type MqttWrite, type MqttWriteResult } from "../api";
import { RestartButton } from "./RestartButton";
import { WriteOutcome, type WriteOutcomeProps } from "./WriteOutcome";
import "../styles/password.css";

/**
 * The broker password — the shared one, or an airframe's own — as a card of its
 * own.
 *
 * It used to be one input inside the MQTT panel, and that panel's **Save button
 * only appeared once another field had moved** — so typing a password into a form
 * nobody had touched left the operator with a filled field and no button. The
 * admin credential has had its own card here for a while (`PasswordCard`), and the
 * broker password is the same kind of thing: one secret, written and never read.
 * The bus is per airframe, so the card writes one of three credentials — the
 * shared `[mqtt]` password or an airframe's slice — picked by a button row at the
 * top of the body.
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
 * * **One write, one key.** The body carries the target's `password` and nothing
 *   else — at the top level for the shared broker, inside its slice key for an
 *   airframe (`""` is the route's removal) — so this card can never carry an
 *   unrelated half-edited field into the file.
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

/** Which credential the card writes: the shared `[mqtt] password`, or one
 * airframe's own slice key. */
type Target = "shared" | "meshtastic" | "meshcore";

export function MqttPasswordCard({ file, onWritten }: MqttPasswordCardProps) {
  const [open, setOpen] = useState(false);
  const [target, setTarget] = useState<Target>("shared");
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

  // The credential state is the target's own: the shared table's keys, or the
  // airframe's slice. An airframe with neither inherits the shared credential,
  // and the body's sentence says so.
  const air =
    target === "meshtastic" ? file?.meshtastic : target === "meshcore" ? file?.meshcore : undefined;
  const pwStated = (target === "shared" ? file?.password : air?.password)?.set === true;
  const pwEnvRaw = target === "shared" ? file?.password_env : air?.password_env;
  const pwEnv = typeof pwEnvRaw === "string" ? pwEnvRaw : null;
  const mismatch = confirm.length > 0 && confirm !== next;
  const ready = next.length > 0 && next === confirm;

  // A password typed for one broker must never be submittable to another, so
  // switching clears the fields and the ask-clear step. The outcome stays.
  const switchTarget = (t: Target) => {
    setTarget(t);
    setNext("");
    setConfirm("");
    setAskClear(false);
    setShow(false);
  };

  /** The write's body: the password under the target's own key and nothing
   * else — one write, one key, whichever credential it is. */
  const bodyFor = (password: string): MqttWrite =>
    target === "shared"
      ? { password }
      : target === "meshtastic"
        ? { meshtastic: { password } }
        : { meshcore: { password } };

  const send = async (body: MqttWrite, mode: "set" | "clear") => {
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

  // The title follows the target's own `password` line — a file that names a
  // variable this daemon never saw holds nothing, so its verb is *set*. The badge
  // is the other half: where a credential would come from.
  const name = target === "meshtastic" ? "Meshtastic" : target === "meshcore" ? "MeshCore" : "";
  const badge = pwEnv ? (pwStated ? "env + file" : "env var") : pwStated ? "password set" : "no password";
  /** The key this card writes, for the two lines that name it. */
  const keyPath = target === "shared" ? "[mqtt] password" : `[mqtt.${target}] password`;

  return (
    <details
      className="pw"
      ref={closer}
      onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)}
    >
      <summary className="pw-sum">
        <KeyRound size={12} aria-hidden="true" />
        <span className="pw-title">
          {pwStated ? "Change" : "Set"} the {name === "" ? "" : `${name} `}broker password
        </span>
        <span className={`badge ${pwStated || pwEnv ? "teal" : "amber"}`}>{badge}</span>
      </summary>

      <div className="pw-body">
        <div className="pw-row">
          {(
            [
              ["shared", "Default"],
              ["meshtastic", "Meshtastic"],
              ["meshcore", "MeshCore"],
            ] as const
          ).map(([id, word]) => (
            <button
              key={id}
              type="button"
              className={`btn sm ${target === id ? "primary" : "ghost"}`}
              aria-pressed={target === id}
              onClick={() => switchTarget(id)}
            >
              {word}
            </button>
          ))}
        </div>

        <p className="n">
          {target === "shared" ? (
            pwEnv
              ? pwStated
                ? `The file names ${pwEnv} and holds a password.`
                : `The file names ${pwEnv} and holds no password.`
              : pwStated
                ? "The file holds a password."
                : "No password is set."
          ) : pwEnv ? (
            `The file names ${pwEnv} for this protocol.`
          ) : pwStated ? (
            `The file holds a ${name} broker password.`
          ) : (
            `No ${name} broker password is stored — it inherits the shared one.`
          )}
        </p>

        <form
          className="pw-form"
          onSubmit={(e) => {
            e.preventDefault();
            void send(bodyFor(next), "set");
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
              {busy === "set"
                ? "Writing…"
                : name === ""
                  ? "Save broker password"
                  : `Save ${name} password`}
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
              Removes <code>{keyPath}</code>.{" "}
              <button
                type="button"
                className="btn sm ghost"
                disabled={busy !== ""}
                onClick={() => void send(bodyFor(""), "clear")}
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
            Writes <code>{keyPath}</code> to the config file.
          </p>
        ) : null}
      </div>
    </details>
  );
}

/** The box every write ends in: `Config updated` and the button that makes it
 * live. Which credential is now in use is the card's own line above; the
 * daemon's `warnings` go in verbatim when there are any. */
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
