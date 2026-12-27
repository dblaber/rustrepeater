import { useRoute, type Route } from "../router";
import { EventsConsoleBody } from "./EventsConsole";
import { SnoopBody } from "./SnoopPage";
import { PageTitle } from "./PageTitle";
import "../styles/live.css";

type LiveView = "packets" | "raw";

/**
 * The consolidated Live screen: one page head and two traffic views.
 *
 * **Packets** is the heard-traffic feed (newest first) and the default view;
 * **Raw log** is the daemon's event console (oldest first). The switch is the
 * route itself — `/events` is packets and `/log` is raw — so a deep link keeps
 * working and the back button steps between views. `/snoop` is the old deep
 * link and resolves to packets. Both light the one Live nav item (`tabOf` in
 * nav.ts); the bodies render without a page head, so this page owns the only
 * title. RF analysis lives under Scan → Spectrum instead.
 */
export function LivePage({ view }: { view: LiveView }) {
  const { navigate } = useRoute();
  const go = (to: Route) => () => navigate(to);
  const summary = view === "packets"
    ? "Every packet heard on every slot — open a row to see it."
    : "The daemon's raw event log, oldest first.";
  const help = <p>Scrolling up pauses following; <b>Follow live</b> jumps back. Clear hides the events.</p>;

  return (
    <div className="live-page">
      <PageTitle title="Live" summary={summary} help={help}>
        <div className="live-seg" role="group" aria-label="Live view">
          <button
            type="button"
            className={`live-pick${view === "packets" ? " on" : ""}`}
            aria-pressed={view === "packets"}
            onClick={go("/events")}
          >
            Packets
          </button>
          <button
            type="button"
            className={`live-pick${view === "raw" ? " on" : ""}`}
            aria-pressed={view === "raw"}
            onClick={go("/log")}
          >
            Raw log
          </button>
        </div>
      </PageTitle>

      {view === "packets" ? <SnoopBody /> : <EventsConsoleBody />}
    </div>
  );
}
