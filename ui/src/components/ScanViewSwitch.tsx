import { useRoute } from "../router";
import "../styles/live.css";

export type ScanView = "survey" | "spectrum";

/** The two RF analysis surfaces under Scan. The route itself owns the selected
 * view, so desktop, phone, and deep links cannot disagree about which is active. */
export function ScanViewSwitch({ current }: { current: ScanView }) {
  const { navigate } = useRoute();
  return (
    <div className="live-seg scan-view-switch" role="group" aria-label="Scan view">
      <button
        type="button"
        className={`live-pick${current === "survey" ? " on" : ""}`}
        aria-pressed={current === "survey"}
        onClick={() => navigate("/scan")}
      >Survey</button>
      <button
        type="button"
        className={`live-pick${current === "spectrum" ? " on" : ""}`}
        aria-pressed={current === "spectrum"}
        onClick={() => navigate("/scan/spectrum")}
      >Spectrum</button>
    </div>
  );
}
