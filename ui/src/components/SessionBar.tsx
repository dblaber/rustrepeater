import { InstallApp, Logout } from "./InstallApp";
import { ThemePicker } from "./ThemePicker";
import { BuildVersionButton } from "./BuildAboutDialog";
import { useAuth } from "../context/AuthContext";
import type { Hello } from "../hooks/useEvents";
import "../styles/session.css";

/**
 * The desk shell's session bar: one right-aligned row over every page holding
 * the four facts that belong to **this browser** — the stream's state, the
 * colour theme, the install offer, the credential this window holds — and the
 * one server fact the browser was told at connect: the build line.
 *
 * It used to be the left rail's foot: a stack of full-width rows that, on a
 * 1366×768 laptop, is what pushed the section list and the run controls past the
 * bottom of the screen. The operator's ask was to move the theme switcher,
 * Install and Logout somewhere else and make the dashboard work at resolutions
 * below their own; this is that, with the status dot and build line coming along
 * so the rail has no session facts left to carry.
 *
 * The phone has all of this already — the header row's status word and the More
 * sheet's theme, install, Logout and version — so the sheet hides this row
 * rather than duplicating it.
 */
export function SessionBar({
  build,
  dotClass,
  dotLabel,
  onShowBuild,
}: {
  /** The stream's `hello`: the build the daemon behind this socket answers. */
  build: Hello | null;
  /** The live-dot modifier (`live` | `offline` | ""). */
  dotClass: string;
  /** The same word the phone's header row prints. */
  dotLabel: string;
  /** Opens the shared build dialog. */
  onShowBuild: () => void;
}) {
  const auth = useAuth();
  return (
    <header className="session-bar">
      <div className="session-inner">
        <span className={`live-dot ${dotClass}`}>
          <span className="pulse" aria-hidden="true" />
          <span>{dotLabel}</span>
        </span>
        <ThemePicker compact />
        <InstallApp variant="bar" />
        <Logout auth={auth} />
        <BuildVersionButton build={build} onOpen={onShowBuild} />
      </div>
    </header>
  );
}
