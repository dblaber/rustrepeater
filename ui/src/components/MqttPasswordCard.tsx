import { useEffect, useRef, useState } from "react";
import { Eye, EyeOff, KeyRound, RotateCcw } from "lucide-react";
import {
  ApiError,
  postMqtt,
  type BusAirName,
  type MqttFile,
  type MqttWrite,
  type MqttWriteResult,
} from "../api";
import { WriteOutcome, type WriteOutcomeProps, writeOutcome } from "./WriteOutcome";
import "../styles/password.css";

/**
 * One protocol's broker password, as a card of its own — **one card per
 * protocol**, mounted inside that protocol's section of the bus panel with its
 * target fixed by the `air` prop. There is no picker: the operator asked for the
 * credential to be per broker, and a card that could be aimed at three
 * credentials was how a password ended up written to the wrong one. The body is
 * always `{ <air>: { password } }` — never a top-level password, which the route
 * now refuses.
 *
 * It is a card at all because a secret written on its own needs a button of its
 * own: as a field in the section grid it was saved by a Save button that only
 * appeared once some other field had moved. The admin credential has had its own
 * card (`PasswordCard`) for a while, and this is the same kind of thing: one
 * secret, written and never read.
 *
 * Rules it keeps:
 *
 * * **The value never comes back.** No echo, no byte length, nothing in
 *   `localStorage`; the fields are cleared on submit and on unmount. The route's
 *   `new_toml` and `diff` are deliberately not rendered, as on `/channels` — a page
 *   must not paint server text that carries the secret line on the assumption the
 *   server masked it.
 * * **A refusal is the daemon's sentence, verbatim.** A peer the listener will not
 *   take a secret from (`[web] key_edits = "loopback"`) says which door to use;
 *   paraphrasing it loses the remedy.
 * * **One write, one key.** The body carries this protocol's `password` and
 *   nothing else (`""` is the route's removal), so the card can never carry an
 *   unrelated half-edited field into the file.
 * * **It needs the restart the admin password does not.** Each publisher thread
 *   reads its credential once at startup, so the confirmation ends in a
 *   `Restart daemon` button instead of "checks now" — said in a few words, not a
 *   paragraph.
 */
export interface MqttPasswordCardProps {
  /** The protocol this card writes — fixed by the section that mounts it. */
  air: BusAirName;
  /** The file's `[mqtt]` table — the half this card reads and writes. */
  file?: MqttFile | null;
  /** Re-read it after a write, so the badge describes the file as it is now. */
  onWritten: () => void;
}

export function MqttPasswordCard({ air, file, onWritten }: MqttPasswordCardProps) {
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

  const name = air === "meshtastic" ? "Meshtastic" : "MeshCore";
  // The credential state is this protocol's slice's own: its `password` line and
  // the variable it names. What a slice with neither inherits is the badge's
  // business, not a sentence here.
  const slice = file?.[air];
  const pwStated = slice?.password?.set === true;
  const pwEnvRaw = slice?.password_env;
  const pwEnv = typeof pwEnvRaw === "string" && pwEnvRaw.length > 0 ? pwEnvRaw : null;
  const inheritsShared =
    !pwStated &&
    !pwEnv &&
    (file?.password?.set === true ||
      (typeof file?.password_env === "string" && file.password_env.length > 0));
  const mismatch = confirm.length > 0 && confirm !== next;
  const ready = next.length > 0 && next === confirm;

  /** The write's body: this protocol's `password` and nothing else — one write,
   * one key, never the top level. */
  const bodyFor = (password: string): MqttWrite =>
    air === "meshtastic" ? { meshtastic: { password } } : { meshcore: { password } };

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
        title: "Not saved",
        line: e instanceof ApiError ? e.message : (e as Error).message,
      });
    } finally {
      setBusy("");
    }
  };

  // The title follows the slice's own `password` line — a file that names a
  // variable this daemon never saw holds nothing, so its verb is *set*. The badge
  // is the other half: where a credential would come from.
  const badge = pwEnv
    ? pwStated
      ? "environment variable + file"
      : "environment variable"
    : pwStated
      ? "password in file"
      : inheritsShared
        ? "inherits shared credential"
        : "no password";
  /** The key this card writes, for the two lines that name it. */
  const keyPath = `[mqtt.${air}] password`;

  return (
    <details
      className="pw"
      ref={closer}
      onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)}
    >
      <summary className="pw-sum">
        <KeyRound size={12} aria-hidden="true" />
        <span className="pw-title">
          {pwStated ? "Change" : "Set"} the {name} broker password
        </span>
        <span className={`badge ${pwStated || pwEnv ? "teal" : "amber"}`}>{badge}</span>
      </summary>

      <div className="pw-body">
        <p className="n">
          {pwEnv
            ? `from environment variable ${pwEnv}`
            : pwStated
              ? "stored in the configuration file"
              : inheritsShared
                ? "inherits the shared broker credential"
                : "no password stored"}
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
              placeholder={pwStated ? "enter a new password" : "enter a broker password"}
              required
            />
          </label>

          <label className="pw-field">
            <span>Repeat password</span>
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
              {busy === "set" ? "Writing…" : `Save ${name} broker password`}
            </button>
          </div>
        </form>

        {mismatch ? <p className="n pw-hint">The passwords do not match.</p> : null}

        {pwStated && !askClear ? (
          <button
            type="button"
            className="btn sm ghost"
            disabled={busy !== ""}
            onClick={() => setAskClear(true)}
          >
            <RotateCcw size={13} />
            Remove the password from this configuration
          </button>
        ) : null}
        {askClear ? (
          <div className="notice warn" role="status">
            <span>
              Remove <code>{keyPath}</code> from the saved configuration.{" "}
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
            Saves <code>{keyPath}</code> — MQTT publishing reads it at startup.
          </p>
        ) : null}
      </div>
    </details>
  );
}

/** The box every write ends in: `Config updated` and the live line that waits for
 * the daemon to reload — the publisher reads its credential at startup, so unlike
 * the admin password this one is not hot-swapped. Which credential is now in use
 * is the card's own line above; the daemon's `warnings` go in verbatim. */
function describe(res: MqttWriteResult, reload: () => void): WriteOutcomeProps {
  return writeOutcome(res, reload);
}
