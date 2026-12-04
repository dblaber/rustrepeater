import { useEffect, useState } from "react";
import { Download, LogOut } from "lucide-react";
import { installPrompt, useInstall } from "../pwa";
import type { AuthApi } from "../authStore";

/**
 * `Install app` for the two places the shell can offer it: the desktop sidebar's
 * foot (`foot`) and the phone's More sheet (`sheet`).
 *
 * The browser owns the decision, so this renders only what it can back up. Three
 * states have to be *said*, not designed around, because a button that is absent
 * reads as an oversight:
 *  - a prompt exists → one button, no paragraph;
 *  - already the installed app → a sentence, no control;
 *  - no prompt → why. Two reasons look identical from here and are not: Safari
 *    has no prompt event at all (its route is Share ▸ Add to Home Screen / File ▸
 *    Add to Dock), and a page served on plain `http` from a LAN is not a secure
 *    context, so no browser will accept a worker there however complete the
 *    manifest is. The sheet names the one that applies.
 */
export function InstallApp({ variant }: { variant: "foot" | "sheet" }) {
  const { installable, installed, manual } = useInstall();

  if (variant === "foot") {
    // The foot shows the control exactly when pressing it does something.
    if (!installable || installed) return null;
    return (
      <button
        type="button"
        className="btn sm ghost install-btn"
        title="Install rustrepeater as its own window: no browser chrome, one click from the dock or taskbar"
        onClick={() => void installPrompt()}
      >
        <Download size={13} />
        Install app
      </button>
    );
  }

  if (installed) {
    return (
      <p className="install-say">
        <b>Installed.</b> This window is running as the app — no browser chrome, straight onto the console.
      </p>
    );
  }
  if (installable) {
    return (
      <div className="install-row">
        <button type="button" className="btn primary install-btn" onClick={() => void installPrompt()}>
          <Download size={15} />
          Install app
        </button>
        <p className="install-say">Its own window and icon, opened with one tap. The daemon keeps serving it.</p>
      </div>
    );
  }
  // `isSecureContext` is the fact the browser's install gate is built on, and it
  // is false for every plain-`http` address except localhost — so a dashboard at
  // `http://10.0.1.9:8099/` gets the LAN sentence, never a manual instruction
  // that would fail.
  if (manual || !window.isSecureContext) {
    return window.isSecureContext ? (
      <p className="install-say">
        <b>Install:</b> iPhone/iPad — Share ▸ <b>Add to Home Screen</b>; Mac Safari — File ▸ <b>Add to Dock</b>.
      </p>
    ) : (
      <p className="install-say">
        <b>Install:</b> this page is served over plain <code>http</code>, and a browser refuses a service worker
        there — so it cannot be installed from this address. Put it behind <code>https</code> (a TLS proxy, or a
        terminator in front of the daemon) and the install control appears.
      </p>
    );
  }
  return (
    <p className="install-say">
      No install prompt from this browser yet. Chrome's menu ▸ <b>Install rustrepeater</b> works once the daemon
      answers on <code>https</code> or <code>localhost</code>.
    </p>
  );
}

/**
 * The credential line: **Logout** — drop what this browser holds and the gate
 * comes back on the next refusal. It used to read "Forget credential", which
 * named the mechanism instead of the act, and it used to live in the sidebar's
 * constant chrome: a credential is a property of the *browser*, so the control
 * belongs where a session's end belongs, not above every page.
 *
 * It renders nothing when the browser holds nothing, because a logout button
 * with nothing to log out of is a lie.
 */
export function Logout({ auth }: { auth: AuthApi }) {
  const [, setTick] = useState(0);
  useEffect(() => auth.subscribe(() => setTick((n) => n + 1)), [auth]);
  if (!auth.hasCredential()) return null;
  return (
    <button
      type="button"
      className="btn sm ghost"
      style={{ justifyContent: "flex-start" }}
      title="Log out: drop the credential this browser holds and sign in again"
      onClick={() => auth.forget()}
    >
      <LogOut size={13} />
      Logout
    </button>
  );
}
