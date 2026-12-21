import { useEffect, useRef } from "react";
import { X } from "lucide-react";
import type { Route } from "../router";
import { NAV, tabOf } from "../nav";
import { RunControls } from "./RunControls";
import { InstallApp, Logout } from "./InstallApp";
import { ThemePicker } from "./ThemePicker";
import { useAuth } from "../context/AuthContext";
import { useEvents } from "../hooks/useEvents";
import { useMedia } from "../hooks/useMedia";
import { BuildVersionButton } from "./BuildAboutDialog";

/**
 * The phone's More sheet: every section, the run controls and the two app-only
 * actions, over a backdrop.
 *
 * It is a *sheet*, the mobile-app shape — it comes up from the bottom, the page
 * behind it stays where the reader left it, and Escape or the backdrop closes
 * it. All sections are listed, not just the seven the tab bar has no room for:
 * a list that starts halfway is a list whose first rows look like the ones that
 * did exist. A route outside the four tabs lights More (App.tsx owns that rule).
 *
 * Why a sheet and not a native `<dialog>`: `showModal()` would be the right
 * thing in principle and gives focus trapping for free, but this dashboard is
 * also opened as an installed PWA over plain `http` on a LAN, where the
 * browser's own install gates do not apply but a modal-dialog polyfill's could.
 * `role="dialog" aria-modal="true"` over an overlay is what the auth gate and
 * the packet viewer already use, so this is the third surface of one shape, not
 * a second convention.
 */
export function MoreSheet({
  open,
  route,
  navigate,
  onClose,
  onShowBuild,
}: {
  open: boolean;
  route: Route;
  navigate: (to: Route) => void;
  onClose: () => void;
  /** Opens the shared build dialog; the sheet's version line is the phone's
   * route to it (the desk sidebar's foot is the other). */
  onShowBuild: () => void;
}) {
  const auth = useAuth();
  // The daemon's version and build, read from the stream's hello — the same
  // source the desk sidebar's foot uses, so the two never disagree.
  const { hello } = useEvents();
  // The sheet is rendered at desk width but never visible there; its run card
  // would be a second poller of `/api/status` for a card the sidebar already
  // shows. Mount it for the width it is for; the CSS keeps it out of sight.
  const phone = useMedia("(max-width: 760px)");
  const closeRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!open) return;
    closeRef.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    // The sheet is inside a `position: fixed` overlay over the whole viewport,
    // so it scrolls on its own; the page behind it must not move under a finger
    // that is dragging the list. The class restores the body's scroll position
    // when it is dropped — see `styles/shell.css`.
    document.body.classList.add("sheet-open");
    return () => {
      window.removeEventListener("keydown", onKey);
      document.body.classList.remove("sheet-open");
    };
  }, [open, onClose]);

  if (!open) return null;

  return (
    <div className="sheet-gate" role="presentation">
      <button type="button" className="sheet-scrim" aria-label="Close the More sheet" onClick={onClose} tabIndex={-1} />
      <div className="sheet" role="dialog" aria-modal="true" aria-label="All sections">
        <div className="sheet-grab" aria-hidden="true" />
        <div className="sheet-head">
          <div>
            <b>More</b>
            <span className="sheet-sub">Every section and run control</span>
          </div>
          <button ref={closeRef} type="button" className="btn icon-only ghost sheet-x" aria-label="Close" onClick={onClose}>
            <X size={17} />
          </button>
        </div>
        <div className="sheet-body">
          <nav className="sheet-nav" aria-label="All sections">
            {NAV.map((item) => (
              <button
                key={item.to}
                type="button"
                className={`sheet-link${tabOf(route) === item.to ? " active" : ""}`}
                aria-current={tabOf(route) === item.to ? "page" : undefined}
                onClick={() => {
                  navigate(item.to);
                  onClose();
                }}
              >
                <item.icon size={18} aria-hidden="true" />
                <span>{item.label}</span>
              </button>
            ))}
          </nav>

          {phone ? <RunControls onQueued={onClose} destructive /> : null}
          <div className="sheet-sep" role="presentation" />
          {/* The theme belongs to this browser, like the credential: both are
              session facts and both live where the session can end. */}
          <ThemePicker onPicked={onClose} />
          <div className="sheet-sep" role="presentation" />
          <InstallApp variant="sheet" />
          <div className="sheet-foot">
            <Logout auth={auth} />
            <BuildVersionButton build={hello} onOpen={onShowBuild} />
          </div>
        </div>
      </div>
    </div>
  );
}
