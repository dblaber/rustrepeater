/**
 * The sidebar's live strip: the run's counters, visible on every page.
 *
 * It polls `/api/status` (5 s) and `/api/noise` (10 s) — the same two endpoints
 * the pages read — and prints the numbers in the columns convention: a term and
 * a value per row, no sentences. RX/TX are the engine's since-start counters;
 * the per-row floor/gap/use come from the scan loop's own condition rings, one
 * row per slot, so "is this air busy *right now*" is answerable without opening
 * /metrics. Everything absent renders as an em dash, never 0.
 */
import { usePoll } from "../hooks/usePoll";
import { get, getNoise, type ConditionView, type Status } from "../api";
import { useToken } from "../context/TokenContext";
import { formatNumber, ms } from "../format";
import { useRoute } from "../router";
import "../styles/sidebar-metrics.css";

export function SidebarMetrics() {
  const { token } = useToken();
  const { navigate } = useRoute();
  const status = usePoll<Status>(() => get<Status>("/api/status", token), 5000, [token]);
  const noise = usePoll<ConditionView>(() => getNoise(token, 300), 10000, [token]);
  const s = status.data;
  const stats = s?.stats;

  const rows: Array<{ k: string; v: string; title?: string }> = [];
  if (stats) {
    rows.push({ k: "RX", v: formatNumber(stats.rx), title: "frames heard since the run started" });
    const mt = stats.rx - stats.mc_raw;
    rows.push({
      k: "MT / MC",
      v: `${formatNumber(mt)} / ${formatNumber(stats.mc_raw)}`,
      title: "Meshtastic / MeshCore frames of the RX count (frames == mt + mc + crc)",
    });
    rows.push({ k: "TX", v: formatNumber(stats.relayed), title: "relayed frames transmitted since the run started" });
    rows.push({
      k: "CRC",
      v: formatNumber(stats.crc_err),
      title: "hearings the PHY could not read — counted, never an airframe",
    });
    rows.push({
      k: "Duty",
      v: `${ms(s?.duty.used_ms ?? 0)} / ${ms(s?.duty.budget_ms ?? 0)}`,
      title: "TX airtime charged in the current duty window / its budget",
    });
    rows.push({ k: "Nodes", v: formatNumber(stats.neighbours), title: "neighbours known" });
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
        <table className="side-metrics-table">
          <tbody>
            {rows.map((r) => (
              <tr key={r.k} title={r.title}>
                <th scope="row">{r.k}</th>
                <td>{r.v}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {noise.data && noise.data.slots.length > 0 ? (
        <table
          className="side-metrics-table side-metrics-air"
          title="per slot, last 5 min: floor dBm / median gap / channel use"
        >
          <tbody>
            {noise.data.slots.map((row) => {
              const busy = typeof row.usage.busy_pct === "number" ? `${row.usage.busy_pct.toFixed(0)}%` : "—";
              const gap = typeof row.cadence.median_gap_ms === "number" ? ms(row.cadence.median_gap_ms) : "—";
              const floor = typeof row.noise.floor_dbm === "number" ? `${row.noise.floor_dbm}` : "—";
              return (
                <tr key={`${row.protocol}-${row.slot}`}>
                  <th scope="row" title={`${row.slot} · ${row.protocol}`}>
                    {row.slot}
                  </th>
                  <td className={typeof row.noise.floor_dbm === "number" ? "" : "na"} title="floor dBm">
                    {floor}
                  </td>
                  <td
                    className={typeof row.cadence.median_gap_ms === "number" ? "" : "na"}
                    title="median gap between heard frames"
                  >
                    {gap}
                  </td>
                  <td
                    className={typeof row.usage.busy_pct === "number" ? "" : "na"}
                    title="channel use — CAD probes busy or aired ÷ watched"
                  >
                    {busy}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      ) : null}
    </div>
  );
}