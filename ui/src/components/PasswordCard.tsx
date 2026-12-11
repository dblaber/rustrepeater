/**
 * The panel that sets or changes the admin password — the only credential this
 * daemon has.
 *
 * It exists because every other way to set one (the CLI's `passwd`, an editor on
 * the config file) requires shell access to the machine the radio is bolted to,
 * which is exactly what an operator standing in front of the dashboard does not
 * have. Three rules shape it, and they all come from the route's own shape
 * (`crates/rr-daemon/src/web/password_api.rs`):
 *
 * * **A held password must be typed again.** The route refuses `200` without
 *   `current` once a credential exists, because the header gate only proves
 *   *someone* with the credential opened a page — not that the person now typing
 *   is the one who is replacing it. With no password set there is nothing to
 *   confirm, and sending a `current` there is refused (`no_current_needed`)
 *   rather than waved through.
 * * **There is no restart.** Unlike every other config writer, this one swaps the
 *   running listener's verifier, so the page must not print the "restart to arm
 *   it" sentence it uses everywhere else — the new password is the one to type
 *   from the response on, including in this tab.
 * * **The value never comes back.** No echo in the notice, no hash rendered,
 *   nothing kept in component state after submit. The response's `diff` and
 *   `new_toml` carry `[redacted]` on the hash line server-side; this page does
 *   not print them at all, for the same reason `/channels` does not: a page must
 *   not paint server text on the assumption the server masked the secret line.
 */
import { useRef, useState } from "react";
import { KeyRound, Eye, EyeOff } from "lucide-react";
import { ApiError, postPassword, type PasswordResult } from "../api";
import { auth } from "../authStore";
import { WriteOutcome, type WriteOutcomeProps } from "./WriteOutcome";
import "../styles/password.css";

export interface PasswordCardProps {
  /** `effective.authenticated`: does this daemon guard its API at all? */
  configured: boolean;
  /** Where the credential lives now, from `/api/config`'s redacted view:
   * `"hash"`, `"env"`, `"plaintext"` or `null`. It changes the copy, because
   * "an environment variable is providing this" is a fact the operator has to
   * act on differently from "the file holds a hash". */
  source?: string | null;
  /** What a successful write should make the page do (re-read `/api/config`). */
  onWritten: () => void;
}

/** Fields the route refuses, phrased once so the two forms cannot disagree. */
const MIN_LEN = 6;

export function PasswordCard({ configured, source, onWritten }: PasswordCardProps) {
  const [open, setOpen] = useState(false);
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [show, setShow] = useState(false);
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);
  const closer = useRef<HTMLDetailsElement | null>(null);

  const mismatch = confirm.length > 0 && confirm !== next;
  const tooShort = next.length > 0 && next.length < MIN_LEN;
  const ready =
    next.length >= MIN_LEN && next === confirm && (!configured || current.length > 0);

  const submit = async () => {
    if (!ready || busy) return;
    setBusy(true);
    setOutcome(null);
    try {
      const res = await postPassword(configured ? current : null, next);
      // The typed values are gone the moment the write is issued: a panel that
      // keeps them so the operator can "copy it back out" is a panel that holds a
      // second copy of the credential in the page for no reason.
      setCurrent("");
      setNext("");
      setConfirm("");
      setShow(false);
      // The browser's own copy has to move with it, or this tab is logged out by
      // its own successful write — the response says so in as many words.
      if (res.now_enforced) auth.setPassword(next);
      setOutcome(describe(res));
      closer.current?.removeAttribute("open");
      onWritten();
    } catch (e) {
      // The daemon's sentence, verbatim: `bad_current` and `too_short` name the
      // field and the remedy, and paraphrasing loses which one to fix.
      // The daemon's sentence, verbatim: `bad_current` and `too_short` name the
      // field and the remedy, and paraphrasing loses which one to fix.
      setOutcome({
        kind: "err",
        title: "Not written",
        line: e instanceof ApiError ? e.message : (e as Error).message,
      });
    } finally {
      setBusy(false);
    }
  };

  const summary = configured
    ? "Change the admin password"
    : "Set an admin password";

  return (
    <details
      className="pw"
      ref={closer}
      onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)}
    >
      <summary className="pw-sum">
        <KeyRound size={12} aria-hidden="true" />
        <span className="pw-title">{summary}</span>
        <span className={`badge ${configured ? "teal" : "amber"}`}>
          {configured ? "password set" : "no password"}
        </span>
      </summary>

      <div className="pw-body">
        <p className="n">
          {configured ? (
            <>
              One credential opens this API — HTTP Basic, user <code>admin</code>; scripts use{" "}
              <code>curl -u admin:…</code>.
              {source === "env" ? (
                <>
                  {" "}
                  An environment variable currently provides it — a write lands a hash in the file,
                  which outranks the variable at next start. Unset the variable or delete{" "}
                  <code>admin_password_hash</code> to hand it back.
                </>
              ) : null}
            </>
          ) : (
            <>
              This listener answers anyone who can reach the port. Setting a password arms it from
              this response on — <b>no restart</b> — and this tab will sign in with it.
            </>
          )}
        </p>

        <form
          className="pw-form"
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          {configured ? (
            <label className="pw-field">
              <span>Current password</span>
              <input
                className="input"
                type={show ? "text" : "password"}
                autoComplete="current-password"
                value={current}
                onChange={(e) => setCurrent(e.target.value)}
                required
              />
            </label>
          ) : null}

          <label className="pw-field">
            <span>New password</span>
            <input
              className="input"
              type={show ? "text" : "password"}
              // `new-password`: the browser's own autofill offering the old one
              // here would put a credential the operator is replacing into the
              // field that is supposed to replace it.
              autoComplete="new-password"
              value={next}
              onChange={(e) => setNext(e.target.value)}
              minLength={MIN_LEN}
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
            <button type="submit" className="btn sm primary" disabled={!ready || busy}>
              <KeyRound size={13} />
              {busy ? "Writing…" : configured ? "Change password" : "Set password"}
            </button>
          </div>
        </form>

        {tooShort || mismatch ? (
          <p className="n pw-hint">
            {tooShort
              ? `The route refuses anything under ${MIN_LEN} characters — the listener can be bound to every interface.`
              : "The two do not match yet."}
          </p>
        ) : null}

        {outcome ? <WriteOutcome {...outcome} className="pw-outcome" /> : null}

        {open ? (
          <p className="n pw-where">
            Writes the Argon2id hash to <code>[web] admin_password_hash</code> — never the
            password — with the same <code>.bak</code> and <code>0600</code> receipt as every edit; a
            refusal leaves the file byte-identical.
          </p>
        ) : null}
      </div>
    </details>
  );
}

/** The closing notice, built only from what the daemon answered.
 *
 * The one sentence this card must never drop is that there is **no restart**:
 * this route swaps the running listener's verifier, which is why the shared
 * `restartLine` is not what answers a successful write here. Everything else the
 * old box said — that the file was written, that a `.bak` was taken — is in the
 * chips or in `changed`. */
function describe(res: PasswordResult): WriteOutcomeProps {
  if (!res.changed) {
    return {
      kind: "ok",
      title: "Already set",
      line: res.note ?? "the file already held this password",
      warnings: res.warnings ?? [],
    };
  }
  return {
    kind: "ok",
    title: "Password set",
    line:
      res.note ??
      (res.now_enforced
        ? "checks now — no restart; this tab signs in with it"
        : "written — this listener keeps checking the old one until restart"),
    warnings: res.warnings ?? [],
    wrote: res.written,
    backup: res.backup,
  };
}
