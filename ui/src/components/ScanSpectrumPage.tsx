import { get, type Status } from "../api";
import { useAuth } from "../context/AuthContext";
import { usePoll } from "../hooks/usePoll";
import { useSpectrum } from "../hooks/useSpectrum";
import { PageTitle } from "./PageTitle";
import { ScanViewSwitch } from "./ScanViewSwitch";
import { ScanStatusBadge } from "./ScanStatusBadge";
import { SpectrumAnalyzer } from "./SpectrumAnalyzer";
import "../styles/live.css";

/** Spectrum lives under Scan: the analyzer owns its socket only while this
 * route is mounted, just as the survey owns its polling only on /scan. */
export function ScanSpectrumPage() {
  const credential = useAuth().version();
  const { data: status } = usePoll<Status>(() => get<Status>("/api/status"), 4000, [credential]);
  const spectrum = useSpectrum();
  return (
    <div className="live-page scan-spectrum-page">
      <PageTitle
        title="Scan"
        summary="Spectrum · sequential RX-only sweeps; partial traces update as bins arrive."
        help={<p>Starting the analyzer pauses relaying; stopping resumes the previous mode.</p>}
      >
        <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
          <ScanViewSwitch current="spectrum" />
          <ScanStatusBadge current="spectrum" mode={status?.mode} />
        </div>
      </PageTitle>
      <SpectrumAnalyzer api={spectrum} radioLink={status?.radio_link} />
    </div>
  );
}
