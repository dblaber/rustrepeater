/**
 * The sidebar's live strip: the run's counters, visible on every page.
 *
 * It polls `/api/status` (5 s) and `/api/noise` (10 s) — the same two endpoints
 * the pages read — and prints the numbers in the columns convention: a term and
 * a value per row, no sentences. RX/TX are the engine's since-start counters;
 * the per-row floor/gap/channel-utilization come from the scan loop's own
 * condition rings, one row per slot, so "is this air busy *right now*" is
 * answerable without opening /metrics. Everything absent renders as an em dash,
 * never 0; a utilization floor prints the `≥` the daemon's own `lower_bound`
 * flag justifies.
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
import { formatNumber, ms, protocolLabel } from "../format";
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
    counters.push({ k: "RX", v: formatNumber(stats.rx), title: "packets received since this run started; CRC/header failures separate" });
    counters.push({
      k: "MT/MC",
      v: `${Math.max(0, stats.rx - stats.mc_raw)}/${stats.mc_raw}`,
      title: "Meshtastic / MeshCore packets; CRC/header failures are separate",
    });
    counters.push({ k: "TX", v: formatNumber(stats.relayed), title: "relay packets transmitted since this run started" });
    counters.push({ k: "CRC", v: formatNumber(stats.crc_err), title: "LoRa CRC or header failures; counted separately from protocol packets" });
    counters.push({
      k: "Duty",
      v: `${ms(s?.duty.used_ms ?? 0)}/${ms(s?.duty.budget_ms ?? 0)}`,
      title: "TX airtime in the current duty cycle / its budget",
    });
    counters.push({ k: "Nodes", v: formatNumber(stats.neighbours), title: "nodes heard" });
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
          title="per slot, last 5 min: noise floor (dBm) / median frame gap / channel utilization"
        >
          <tbody>
            {noise.data.slots.map((row) => {
              const util =
                typeof row.usage.channel_util_pct === "number"
                  ? `${row.usage.lower_bound ? "≥" : ""}${row.usage.channel_util_pct.toFixed(0)}%`
                  : "—";
              const gap = typeof row.cadence.median_gap_ms === "number" ? ms(row.cadence.median_gap_ms) : "—";
              const floor = typeof row.noise.floor_dbm === "number" ? `${row.noise.floor_dbm}` : "—";
              return (
                <tr key={`${row.protocol}-${row.slot}`} title={`${row.slot} · ${protocolLabel(row.protocol)}`}>
                  <th scope="row">{row.slot}</th>
                  <td className={typeof row.noise.floor_dbm === "number" ? "" : "na"}>{floor}</td>
                  <td className={typeof row.cadence.median_gap_ms === "number" ? "" : "na"}>{gap}</td>
                  <td className={typeof row.usage.channel_util_pct === "number" ? "" : "na"}>{util}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      ) : null}
    </div>
  );
}