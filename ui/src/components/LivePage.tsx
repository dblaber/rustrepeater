import { useRoute, type Route } from "../router";
import { EventsConsoleBody } from "./EventsConsole";
import { SnoopBody } from "./SnoopPage";
import { PageTitle } from "./PageTitle";
import "../styles/live.css";

/**
 * The consolidated Live screen: one page head, one view switch, two bodies.
 *
 * **Log** is the daemon's event console (oldest first); **Frames** is the
 * snoop feed of heard frames (newest first). The switch is the route itself —
 * `/events` and `/snoop` — so a deep link keeps working, the back button steps
 * between views, and the URL never lies about what is on screen. Both routes
 * light the one Live nav item (`tabOf` in nav.ts); the bodies render without a
 * page head, so this page owns the only title.
 */
export function LivePage({ view }: { view: "log" | "frames" }) {
  const { navigate } = useRoute();
  const go = (to: Route) => () => navigate(to);

  return (
    <div className="live-page">
      <PageTitle
        title="Live"
        summary={
          view === "log"
            ? "The daemon's event log, oldest first."
            : "Every frame heard on every slot — open a row to see it."
        }
        help={
          <p>
            Scrolling up parks the view; <em>Follow live</em> jumps back. Clear hides the rows.
          </p>
        }
      >
        <div className="live-seg" role="group" aria-label="Live view">
          <button
            type="button"
            className={`live-pick${view === "log" ? " on" : ""}`}
            aria-pressed={view === "log"}
            onClick={go("/events")}
          >
            Log
          </button>
          <button
            type="button"
            className={`live-pick${view === "frames" ? " on" : ""}`}
            aria-pressed={view === "frames"}
            onClick={go("/snoop")}
          >
            Frames
          </button>
        </div>
      </PageTitle>

      {view === "log" ? <EventsConsoleBody /> : <SnoopBody />}
    </div>
  );
}
