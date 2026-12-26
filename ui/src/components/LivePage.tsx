import { useRoute, type Route } from "../router";
import { get, type Status } from "../api";
import { useAuth } from "../context/AuthContext";
import { usePoll } from "../hooks/usePoll";
import { useSpectrum } from "../hooks/useSpectrum";
import { EventsConsoleBody } from "./EventsConsole";
import { SnoopBody } from "./SnoopPage";
import { SpectrumAnalyzer } from "./SpectrumAnalyzer";
import { PageTitle } from "./PageTitle";
import "../styles/live.css";

type LiveView = "packets" | "raw" | "spectrum";

/** The analyzer owns its live socket only while this view is mounted. */
function SpectrumLiveBody() {
  const credential = useAuth().version();
  const { data: status } = usePoll<Status>(() => get<Status>("/api/status"), 4000, [credential]);
  const spectrum = useSpectrum();
  return <SpectrumAnalyzer api={spectrum} radioLink={status?.radio_link} />;
}

/**
 * The consolidated Live screen: one page head, one view switch, three bodies.
 *
 * **Packets** is the heard-traffic feed (newest first) and the default view;
 * **Raw log** is the daemon's event console (oldest first); **Spectrum** is the
 * RX-only sequential analyzer. The switch is the route itself — `/events` is
 * packets, `/log` is raw and `/spectrum` is the analyzer — so a deep link keeps
 * working and the back button steps between views. `/snoop` is the old deep
 * link and resolves to packets. All three light the one Live nav item
 * (`tabOf` in nav.ts); the bodies render without a page head, so this page
 * owns the only title.
 */
export function LivePage({ view }: { view: LiveView }) {
  const { navigate } = useRoute();
  const go = (to: Route) => () => navigate(to);
  const summary = view === "packets"
    ? "Every packet heard on every slot — open a row to see it."
    : view === "raw"
      ? "The daemon's raw event log, oldest first."
      : "Sequential RX-only sweeps; partial traces update as bins arrive.";
  const help = view === "spectrum"
    ? <p>Starting the analyzer pauses relaying; stopping resumes the previous mode.</p>
    : <p>Scrolling up pauses following; <b>Follow live</b> jumps back. Clear hides the events.</p>;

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
          <button
            type="button"
            className={`live-pick${view === "spectrum" ? " on" : ""}`}
            aria-pressed={view === "spectrum"}
            onClick={go("/spectrum")}
          >
            Spectrum
          </button>
        </div>
      </PageTitle>

      {view === "packets" ? <SnoopBody /> : view === "raw" ? <EventsConsoleBody /> : <SpectrumLiveBody />}
    </div>
  );
}
