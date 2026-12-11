/**
 * The sidebar's live strip: the run's counters, visible on every page.
 *
 * It polls `/api/status` (5 s) and `/api/noise` (10 s) — the same two endpoints
 * the pages read — and prints the numbers in the columns convention: a term and
 * a value per row, no sentences. RX/TX are the engine's since-start counters;
 * the per-row floor/gap/use come from the scan loop's own condition rings, one
 * row per slot, so "is this air busy *right now*" is answerable without opening
 * /metrics. Everything absent renders as an em dash, never 0.
 *
 * Space is the constraint: this sits under a nav that already scrolls, so the
 * six counters are one line of `term value` pairs (not six rows), the per-slot
 * table keeps only the three columns that change minute to minute, and the
 * whole strip is hidden under 1200 px — a narrow window has neither the width
 * nor the vertical room, and the pages carry the same numbers.
 */
import { usePoll } from "../hooks/usePoll";
import { get, getNoise, type ConditionView, type Status } from "../api";
import { useAuth } from "../context/AuthContext";
import { formatNumber, ms } from "../format";
import { useRoute } from "../router";
import "../styles/sidebar-metrics.css";

export function SidebarMetrics() {
  const credential = useAuth().version();
  const { navigate } = useRoute();
  const status = usePoll<Status>(() => get<Status>("/api/status"), 5000, [credential]);
  const noise = usePoll<ConditionView>(() => getNoise(300), 10000, [credential]);
  const s = status.data;
  const stats = s?.stats;

  const counters: Array<{ k: string; v: string; title?: string }> = [];
  if (stats) {
    counters.push({ k: "RX", v: formatNumber(stats.rx), title: "frames heard since the run started" });
    counters.push({
      k: "MT/MC",
      v: `${Math.max(0, stats.rx - stats.mc_raw)}/${stats.mc_raw}`,
      title: "Meshtastic / MeshCore frames of the RX count (frames == mt + mc + crc)",
    });
    counters.push({ k: "TX", v: formatNumber(stats.relayed), title: "relayed frames transmitted since the run started" });
    counters.push({ k: "CRC", v: formatNumber(stats.crc_err), title: "hearings the PHY could not read — counted, not attributed to a protocol" });
    counters.push({
      k: "Duty",
      v: `${ms(s?.duty.used_ms ?? 0)}/${ms(s?.duty.budget_ms ?? 0)}`,
      title: "TX airtime charged in the current duty window / its budget",
    });
    counters.push({ k: "Nodes", v: formatNumber(stats.neighbours), title: "neighbours known" });
  }

  return (
    <div className="side-metrics" aria-label="live metrics">
      <div className="side-metrics-head">
        <span className="hist-label">Live</span>
        <button
          type="button"
          className="side-metrics-more"
          onClick={() => navigate("/metrics")}
          title="Open the metrics page"
        >
          /metrics
        </button>
      </div>
      {!s ? (
        <p className="side-metrics-na">{status.error ? "no answer" : "reading…"}</p>
      ) : (
        <div className="side-metrics-counters">
          {counters.map((c) => (
            <span className="side-counter" key={c.k} title={c.title}>
              <b className="side-counter-k">{c.k}</b>
              <b className="side-counter-v">{c.v}</b>
            </span>
          ))}
        </div>
      )}
      {noise.data && noise.data.slots.length > 0 ? (
        <table
          className="side-metrics-table"
          title="per slot, last 5 min: floor dBm / median gap / channel use"
        >
          <tbody>
            {noise.data.slots.map((row) => {
              const busy = typeof row.usage.busy_pct === "number" ? `${row.usage.busy_pct.toFixed(0)}%` : "—";
              const gap = typeof row.cadence.median_gap_ms === "number" ? ms(row.cadence.median_gap_ms) : "—";
              const floor = typeof row.noise.floor_dbm === "number" ? `${row.noise.floor_dbm}` : "—";
              return (
                <tr key={`${row.protocol}-${row.slot}`} title={`${row.slot} · ${row.protocol}`}>
                  <th scope="row">{row.slot}</th>
                  <td className={typeof row.noise.floor_dbm === "number" ? "" : "na"}>{floor}</td>
                  <td className={typeof row.cadence.median_gap_ms === "number" ? "" : "na"}>{gap}</td>
                  <td className={typeof row.usage.busy_pct === "number" ? "" : "na"}>{busy}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      ) : null}
    </div>
  );
}