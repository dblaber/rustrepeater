import { useEffect, useState } from "react";
import { Download, LogOut } from "lucide-react";
import { installPrompt, useInstall } from "../pwa";
import type { AuthApi } from "../authStore";

/**
 * `Install app` for the two places the shell can offer it: the desk session
 * bar (`bar`) and the phone's More sheet (`sheet`).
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
 *
 * The bar only ever carries the first state: it is one line of chrome, and the
 * sentences that explain why there is no button belong to the sheet, where there
 * is room to read them.
 */
export function InstallApp({ variant }: { variant: "bar" | "sheet" }) {
  const { installable, installed, manual } = useInstall();

  if (variant === "bar") {
    // The bar shows the control exactly when pressing it does something.
    if (!installable || installed) return null;
    return (
      <button
        type="button"
        className="btn sm ghost install-btn"
        title="Install rustrepeater: opens in a standalone window"
        onClick={() => void installPrompt()}
      >
        <Download size={13} />
        Install
      </button>
    );
  }

  if (installed) {
    return (
      <p className="install-say">
        <b>Installed.</b> This window is rustrepeater.
      </p>
    );
  }
  if (installable) {
    return (
      <div className="install-row">
        <button type="button" className="btn primary install-btn" onClick={() => void installPrompt()}>
          <Download size={15} />
          Install rustrepeater
        </button>
        <p className="install-say">Standalone window and icon, one tap.</p>
      </div>
    );
  }
  // `isSecureContext` is the fact the browser's install gate is built on, and it
  // is false for every plain-`http` address except localhost — so a dashboard at
  // `http://192.0.2.10:8099/` gets the LAN sentence, never a manual instruction
  // that would fail.
  if (manual || !window.isSecureContext) {
    if (!window.isSecureContext) {
      return (
        <p className="install-say">
          <b>Install:</b> installation requires <code>https</code> or <code>localhost</code>; the browser then
          offers the install control.
        </p>
      );
    }
    // No prompt event exists in this browser. The sheet is the phone surface, so
    // the route is named for the platform it is on: iOS Safari has Share ▸ Add to
    // Home Screen; Safari on a Mac has File ▸ Add to Dock; every other browser
    // that ships no prompt (Firefox Android) installs from its own menu.
    const ua = navigator.userAgent;
    if (/iPhone|iPad|iPod/i.test(ua)) {
      return (
        <p className="install-say">
          <b>Install:</b> iPhone/iPad — Share ▸ <b>Add to Home Screen</b>.
        </p>
      );
    }
    if (/Macintosh|Mac OS X/i.test(ua) && /Safari/i.test(ua) && !/(Chrome|Chromium|Edg|Firefox)/i.test(ua)) {
      return (
        <p className="install-say">
          <b>Install:</b> Mac Safari — File ▸ <b>Add to Dock</b>.
        </p>
      );
    }
    return (
      <p className="install-say">
        <b>Install:</b> browser menu ▸ <b>Add to Home screen</b>.
      </p>
    );
  }
  // Chromium in a secure context, but no prompt event has fired yet (Chrome's
  // engagement heuristic can delay it; the listener above stays wired, so the
  // Install button appears the moment the event does). Until then the browser's
  // own menu route is the honest instruction, not "no prompt yet".
  return (
    <p className="install-say">
      <b>Install:</b> browser menu ▸ <b>Add to Home screen</b>.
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
      title="Forget the password saved in this browser"
      onClick={() => auth.forget()}
    >
      <LogOut size={13} />
      Logout
    </button>
  );
}
