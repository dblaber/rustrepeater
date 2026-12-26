/**
 * Metrics: the engine's own counters, bucketed per minute.
 *
 * The page reads two endpoints and invents nothing from either. Every minute
 * bucket is a delta of a counter `ctl status` also reports (`GET
 * /api/metrics?minutes=`), so a chart and a total cannot disagree about a sum.
 * The channel-condition panel below reads `GET /api/noise?window_s=`, which is a
 * separate set of rings with a separate window in seconds — its own control, and
 * its own printed `window_s`. The two things in the series that are not deltas —
 * `decoded` (counted where the decrypt happens) and `neighbours` (a gauge) — are
 * labelled as such where they are drawn.
 */
import { useState, type ReactNode } from "react";
import {
  Activity,
  AlertTriangle,
  ArrowDownUp,
  Radio,
  ShieldCheck,
  Users,
} from "lucide-react";
import {
  get,
  getMetrics,
  getNoise,
  getPhyFailures,
  type MetricBucket,
  type MetricsData,
  type SlotRow,
  type Status,
  type UsageRow,
} from "../api";
import { usePoll } from "../hooks/usePoll";
import { useSpectrum } from "../hooks/useSpectrum";
import { useAuth } from "../context/AuthContext";
import { StatCard } from "./StatCard";
import { SignalHistogram } from "./SignalHistogram";
import { NoisePanel } from "./NoisePanel";
import { SpectrumAnalyzer } from "./SpectrumAnalyzer";
import { PageTitle } from "./PageTitle";
import {
  ColumnChart,
  StepChart,
  binMinutes,
  type ChartBin,
  type Series,
} from "./TimeSeriesChart";
import { dutyPct, freqMHz, ms, period, protocolLabel, utilPct, utilWhy } from "../format";
import "../styles/metrics.css";

/** The windows the page offers. 720 is the ring's own capacity (`METRIC_CAP`),
 * so the longest question is exactly as long as the answer can be. */
const WINDOWS: Array<[number, string]> = [
  [15, "15 min"],
  [60, "1 hour"],
  [180, "3 hours"],
  [360, "6 hours"],
  [720, "12 hours"],
];

/** The condition window the panel offers. `COND_WINDOW_S` is the daemon's
 * default and `COND_MAX_WINDOW_S` the widest its rings answer, so 60/300/900 s
 * are the short answer, the default, and the longest honest one — and the panel
 * still prints the `window_s` it was given, because a clamped answer says so. */
const NOISE_WINDOWS: Array<[number, string]> = [
  [60, "1 min"],
  [300, "5 min"],
  [900, "15 min"],
];

const PAGE_HELP = (
  <>
    <p>
      Every series is a delta of the same counters, so a chart and a total cannot disagree; a
      spike lands in its own minute.
    </p>
    <p>
      Decoded events are counted when the daemon parses a packet or identity broadcast; Nodes is a gauge.
      Counters poll every 5 s; a restart starts a new series.
    </p>
  </>
);

/** Existing tokens only, and every legend key carries its own total: a series
 * is never identifiable by hue alone. */
const TEAL = "var(--teal)";
const BLUE = "var(--blue)";
const VIOLET = "var(--violet)";
const AMBER = "var(--amber)";
const RED = "var(--red)";
const DIM = "var(--dim)";
const SLOT_COLORS = [TEAL, BLUE, VIOLET, AMBER, DIM, "var(--border-strong)"];

function hhmm(unixSeconds: number): string {
  return new Date(unixSeconds * 1000).toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
  });
}

/** A field of one slot, summed across the window — looked up by name, so a
 * renamed or reordered plan cannot shuffle the columns between refreshes. */
function slotTotal(
  buckets: MetricBucket[],
  name: string,
  which: "rx" | "tx",
): number {
  return buckets.reduce((a, b) => a + (b.slots.find((s) => s.name === name)?.[which] ?? 0), 0);
}

/** One slot's channel-use cell in the Slots table. Per slot only — each slot is
 * a different air, so no plan-wide figure exists on this page. The value comes
 * from the same `/api/noise` answer the Channel conditions panel below prints,
 * over that panel's window, and the window is printed in the column header. An
 * unmeasured slot is an em dash, never 0 %. */
function UtilCell({
  usage,
  scanMode,
  windowS,
}: {
  usage?: UsageRow | null;
  scanMode: string;
  windowS?: number;
}) {
  return (
    <td
      className="num"
      title={
        usage
          ? `${windowS ? `${period(windowS)} · ` : ""}${utilWhy(scanMode === "cad", usage.lower_bound)}`
          : "no channel-use reading for this slot yet"
      }
    >
      {utilPct(usage?.channel_util_pct, usage?.lower_bound)}
    </td>
  );
}

function ChartCard({
  title,
  hint,
  children,
}: {
  title: string;
  hint: string;
  children: ReactNode;
}) {
  return (
    <div className="card pad chart-card">
      <div className="section-title">
        <h2>{title}</h2>
        <span className="hist-label">{hint}</span>
        <span className="rule" />
      </div>
      {children}
    </div>
  );
}

/** A stacked chart over the plan: one series per slot, per-minute columns. */
function slotSeries(buckets: MetricBucket[], order: string[], which: "rx" | "tx"): {
  bins: ChartBin[];
  series: Series[];
  minutesPerColumn: number;
} {
  const binned = binMinutes(buckets, (i) =>
    order.map((name) => buckets[i].slots.find((s) => s.name === name)?.[which] ?? 0),
  );
  return {
    bins: binned.bins,
    minutesPerColumn: binned.minutesPerColumn,
    series: order.map((name, k) => ({
      name,
      color: SLOT_COLORS[k % SLOT_COLORS.length],
      values: binned.columns.map((c) => c[k] ?? 0),
      stack: true,
    })),
  };
}

export function MetricsPage() {
  const credential = useAuth().version();
  const { data: status } = usePoll<Status>(() => get<Status>("/api/status"), 4000, [credential]);
  const [windowMin, setWindowMin] = useState(60);
  const { data, error } = usePoll<MetricsData>(
    () => getMetrics(windowMin),
    5000,
    [credential, windowMin],
  );

  // The condition rings are their own window, in seconds, and deliberately not
  // tied to `windowMin`: `COND_SEC_CAP` is 900 rows, so a condition question
  // longer than fifteen minutes has no answer to give, and a control that offered
  // one would be a lie. Changing it re-keys the poll.
  const [noiseWin, setNoiseWin] = useState(300);
  const noise = usePoll(() => getNoise(noiseWin), 10000, [credential, noiseWin]);

  // The tally is ring-wide, not a window series, so the strip beside the CRC
  // chart labels itself "retained ring" and cannot be read as part of the
  // chart's window. `n=1` keeps the payload small; the tally is the point.
  const { data: phySummary } = usePoll(() => getPhyFailures(1), 10000, [credential]);
  const spectrum = useSpectrum();
  const phyTop = (phySummary?.sources ?? []).slice(0, 3);
  const phyUnsourced = phySummary?.unsourced ?? 0;

  if (error && !data) {
    return (
      <>
        <PageTitle title="Metrics" summary="Per-minute radio counters" help={PAGE_HELP} />
        <div className="card pad">
          <div className="empty">
            <div className="big">⚠</div>
            <b>Could not read metrics history</b>
            <p className="n">{error.message}</p>
          </div>
        </div>
      </>
    );
  }

  const series = data?.series ?? [];
  const order = data?.slot_order ?? [];
  const summary = data?.summary;
  const span =
    series.length > 0
      ? `${hhmm(series[0].minute * 60)} – ${hhmm(series[series.length - 1].minute * 60 + 59)}`
      : "no minutes yet";

  // One binning call per chart group, all with the same column width, so the
  // columns of one chart line up with the columns of the next and a spike can
  // be read across them.
  const one = (get: (b: MetricBucket) => number) => binMinutes(series, (i) => [get(series[i])]);
  // The stack is the identity the endpoint documents: frames == mt + mc + crc.
  // A MeshCore frame is only ever in one of the two shares, and a frame the PHY
  // could not read is its own term, so the column height *is* the frame count.
  const heard = binMinutes(series, (i) => [series[i].mt, series[i].mc, series[i].crc]);
  const hasHeaderSplit = summary?.hdr != null;
  const phyFailures = binMinutes(series, (i) => [
    series[i].crc,
    hasHeaderSplit ? (series[i].hdr ?? 0) : 0,
  ]);
  const decoded = one((b) => b.decoded);
  const txRelay = binMinutes(series, (i) => [
    series[i].relayed,
    Math.max(0, series[i].tx - series[i].relayed),
  ]);
  const duty = one((b) => b.duty_ms);
  const unused = binMinutes(series, (i) => [series[i].dup, series[i].drop, series[i].errors]);
  const neighbours = one((b) => b.neighbours);
  const rxBySlot = slotSeries(series, order, "rx");
  // Channel use is read per slot from the condition rings — the same answer the
  // Channel conditions panel below prints, over that panel's own window.
  const usageBySlot = new Map((noise.data?.slots ?? []).map((row) => [row.slot, row.usage]));
  const scanMode = noise.data?.scan_mode ?? "";

  const short = data && data.window.retained_minutes < data.window.minutes;
  const otherTx = summary ? Math.max(0, summary.tx - summary.relayed) : 0;

  return (
    <>
      <PageTitle
        title="Metrics"
        summary={
          <>
            Per-minute radio counters — window <span className="mono">{span}</span>
          </>
        }
        help={PAGE_HELP}
      >
        <div className="window-pick" role="group" aria-label="window">
          {WINDOWS.map(([m, label]) => (
            <button
              key={m}
              type="button"
              className={`btn sm ghost${windowMin === m ? " on" : ""}`}
              aria-pressed={windowMin === m}
              onClick={() => setWindowMin(m)}
            >
              {label}
            </button>
          ))}
        </div>
      </PageTitle>

      {data && summary ? (
        <div className="stat-grid four">
          <StatCard
            k="Frames"
            v={summary.frames.toLocaleString()}
            n={
              summary.active_minutes > 0
                ? `${summary.active_minutes} of ${data.window.minutes} min active`
                : "no minutes active"
            }
            tone="teal"
            icon={<Activity size={13} />}
          />
          <StatCard
            k="By protocol"
            v={`${summary.mt.toLocaleString()} / ${summary.mc.toLocaleString()}`}
            n={
              summary.mt === 0 && summary.mc === 0 && summary.crc === 0
                ? "no packets heard yet"
                : `Meshtastic / MeshCore · ${summary.crc.toLocaleString()} CRC/header failures`
            }
            icon={<Radio size={13} />}
          />
          <StatCard
            k="Decode events"
            v={summary.decoded.toLocaleString()}
            n={summary.decoded > 0 ? "events parsed by the daemon" : "no events decoded yet"}
            tone="blue"
            icon={<ShieldCheck size={13} />}
          />
          <StatCard
            k="Transmissions"
            v={summary.tx.toLocaleString()}
            n={
              summary.relayed === 0 && otherTx === 0
                ? "no transmissions yet"
                : `${summary.relayed.toLocaleString()} relays, ${otherTx.toLocaleString()} identity broadcasts or manual sends`
            }
            tone="amber"
            icon={<ArrowDownUp size={13} />}
          />

        </div>
      ) : null}

      {short ? (
        <div className="notice">
          <AlertTriangle size={16} />
          <span>
            Metrics history holds <b>{data?.window.retained_minutes}</b> of <b>{data?.window.minutes}</b>{" "}
            minutes (history limit {data?.window.capacity_minutes}) — earlier minutes show as zeros because
            this run is new.
          </span>
        </div>
      ) : null}


      <div className="section-title">
        <h2>Heard</h2>
        <span className="hist-label">frames received by the radio</span>
        <span className="rule" />
      </div>

      <div className="two-col">
        <ChartCard
          title="Frames per minute"
          hint="Meshtastic + MeshCore + CRC/header failures"
        >
          <ColumnChart
            series={[
              { name: "Meshtastic", color: BLUE, values: heard.columns.map((c) => c[0]), stack: true },
              { name: "MeshCore", color: VIOLET, values: heard.columns.map((c) => c[1]), stack: true },
              { name: "CRC/header failures", color: RED, values: heard.columns.map((c) => c[2]), stack: true },
            ]}
            bins={heard.bins}
            minutesPerColumn={heard.minutesPerColumn}
            yLabel="frames"
          />
          <div className="chart-note">
            peak {summary?.peak_frames_per_minute ?? 0}/min · repeats counted
          </div>
        </ChartCard>

        <ChartCard title="Decode events" hint="decoded">
          <ColumnChart
            series={[{ name: "decoded", color: TEAL, values: decoded.columns.map((c) => c[0]) }]}
            bins={decoded.bins}
            minutesPerColumn={decoded.minutesPerColumn}
            yLabel="frames"
          />
          <div className="chart-note">
            {summary?.decoded.toLocaleString() ?? 0} decoded events · {summary?.frames.toLocaleString() ?? 0} frames
            · repeated packets are decoded again
          </div>
        </ChartCard>
      </div>

      <ChartCard
        title="LoRa CRC/header failures"
        hint={hasHeaderSplit ? "CRC/combined + header-only per minute" : "total PHY failures per minute"}
      >
        <ColumnChart
          series={[
            {
              name: hasHeaderSplit ? "CRC / combined" : "CRC/header failures",
              color: RED,
              values: phyFailures.columns.map((column) =>
                hasHeaderSplit ? Math.max(0, column[0] - column[1]) : column[0],
              ),
              stack: hasHeaderSplit,
            },
            ...(hasHeaderSplit
              ? [
                  {
                    name: "Header only",
                    color: AMBER,
                    values: phyFailures.columns.map((column) => column[1]),
                    stack: true,
                  },
                ]
              : []),
          ]}
          bins={phyFailures.bins}
          minutesPerColumn={phyFailures.minutesPerColumn}
          yLabel="failures"
        />
        <div className="chart-note">
          {summary?.crc.toLocaleString() ?? 0} total ·{" "}
          {hasHeaderSplit
            ? `${summary?.hdr?.toLocaleString() ?? 0} header-only`
            : "header split unavailable from this daemon"}
        </div>
        {phyTop.length > 0 || phyUnsourced > 0 ? (
          <div className="chart-note">
            retained ring, not this window:{" "}
            {phyTop.length > 0
              ? phyTop.map((s, i) => (
                  <span key={s.from}>
                    {i > 0 ? " · " : ""}
                    <b>{s.name ?? s.from}</b> {s.count}
                  </span>
                ))
              : "no failure carries a readable sender"}
            {phyTop.length > 0 && phyUnsourced > 0
              ? ` · ${phyUnsourced} carry no readable sender`
              : ""}
          </div>
        ) : null}
      </ChartCard>

      {/* Full width on purpose. It used to sit alone in a two-column grid —
          the card that shared its row was dropped in an earlier round — and
          the empty half read as a card that had gone missing. The plan's own
          slots are its series, so the width is the chart's, not the grid's. */}
      <ChartCard title="RX per slot" hint={`${order.length} slot${order.length === 1 ? "" : "s"}`}>
        {order.length === 0 ? (
          <div className="chart-empty">No receive slots configured.</div>
        ) : (
          <ColumnChart
            series={rxBySlot.series}
            bins={rxBySlot.bins}
            minutesPerColumn={rxBySlot.minutesPerColumn}
            yLabel="rx"
          />
        )}
      </ChartCard>

      <div className="two-col">
        <ChartCard title="Relay and transmit outcomes" hint="why a packet was not sent">
          <ColumnChart
            series={[
              {
                name: "duplicate packet",
                color: AMBER,
                values: unused.columns.map((c) => c[0]),
                stack: true,
              },
              {
                name: "not sent (bridge / duty budget)",
                color: DIM,
                values: unused.columns.map((c) => c[1]),
                stack: true,
              },
              { name: "transmission failure", color: RED, values: unused.columns.map((c) => c[2]), stack: true },
            ]}
            bins={unused.bins}
            minutesPerColumn={unused.minutesPerColumn}
            yLabel="frames"
          />
          <div className="chart-note">
            {summary?.dup.toLocaleString() ?? 0} duplicates, {summary?.drop.toLocaleString() ?? 0} not sent,{" "}
            {summary?.errors.toLocaleString() ?? 0} transmission failures.
          </div>
        </ChartCard>

        <ChartCard title="Nodes heard" hint="end of each minute">
          <StepChart
            values={neighbours.columns.map((c) => c[0])}
            bins={neighbours.bins}
            label="nodes"
            minutesPerColumn={neighbours.minutesPerColumn}
          />
        </ChartCard>
      </div>

      <div className="section-title">
        <h2>Transmissions</h2>
        <span className="hist-label">what this radio sent</span>
        <span className="rule" />
      </div>

      <div className="two-col">
        <ChartCard title="Transmissions per minute" hint="relays + identity broadcasts/manual sends">
          <ColumnChart
            series={[
              { name: "relays", color: TEAL, values: txRelay.columns.map((c) => c[0]), stack: true },
              {
                name: "identity broadcast or manual send",
                color: AMBER,
                values: txRelay.columns.map((c) => c[1]),
                stack: true,
              },
            ]}
            bins={txRelay.bins}
            minutesPerColumn={txRelay.minutesPerColumn}
            yLabel="transmissions"
          />
          <div className="chart-note">
            {summary?.tx.toLocaleString() ?? 0} transmissions · {summary?.relayed.toLocaleString() ?? 0} relays,{" "}
            {otherTx.toLocaleString()} identity broadcasts or manual sends. <code>irq=0</code> in a log line means no
            transmission happened.
          </div>
        </ChartCard>

        <ChartCard title="TX airtime" hint="current duty cycle">
          <ColumnChart
            series={[{ name: "TX airtime", color: AMBER, values: duty.columns.map((c) => c[0]) }]}
            bins={duty.bins}
            minutesPerColumn={duty.minutesPerColumn}
            yLabel="ms"
          />
          <div className="chart-note">
            current duty cycle {ms(data?.duty.used_ms ?? 0)} of {ms(data?.duty.budget_ms ?? 0)} (
            {dutyPct(data?.duty.used_ms ?? 0, data?.duty.budget_ms ?? 0)})
          </div>
        </ChartCard>
      </div>

      <div className="section-title">
        <h2>Slots</h2>
        <span className="hist-label">
          running receive plan and Meshtastic rebroadcast role
        </span>
        <span className="rule" />
      </div>

      <div className="card table-wrap">
        {data && data.slots.length > 0 ? (
          <table className="data">
            <thead>
              <tr>
                <th>Slot</th>
                <th>Running as</th>
                <th className="num">RX in window</th>
                <th className="num">TX in window</th>
                <th className="num">RX total</th>
                <th className="num">TX total</th>
                <th className="num">
                  Channel util
                  <div className="hist-label">{noise.data ? period(noise.data.window_s) : null}</div>
                </th>
                <th>Received-packet RSSI</th>
              </tr>
            </thead>
            <tbody>
              {data.slots.map((s: SlotRow) => (
                <tr key={s.name}>
                  <td>
                    <b>{s.name}</b>
                    <div className="hist-label">{protocolLabel(s.protocol)}</div>
                  </td>
                  <td className="mono">
                    {freqMHz(s.freq_hz)} MHz · SF{s.sf}/{s.bw_khz === 62 ? "62.5" : s.bw_khz}k · CR{s.cr} · sw 0x
                    {s.sync_word.toString(16).toUpperCase().padStart(4, "0")}
                    <div className="hist-label">
                      RX dwell {ms(s.dwell_ms)} · duty cycle {ms(s.duty_used_ms)} / {ms(s.duty_budget_ms)}
                    </div>
                    <div className="hist-label" title={s.role ? `role from ${s.role_source === "slot" ? "this slot" : "the plan default"}` : undefined}>
                      {s.role ? (
                        <>
                          role <b>{s.role.replace(/_/g, " ")}</b>
                          {s.role_source === "slot" ? " (slot)" : ""}
                        </>
                      ) : (
                        "no Meshtastic role — MeshCore uses its relay delay"
                      )}
                    </div>
                  </td>
                  <td className="num">{slotTotal(series, s.name, "rx").toLocaleString()}</td>
                  <td className="num">{slotTotal(series, s.name, "tx").toLocaleString()}</td>
                  <td className="num">
                    {s.rx.toLocaleString()}
                    {s.active ? (
                      <div>
                        <span className="badge teal">receiving now</span>
                      </div>
                    ) : null}
                  </td>
                  <td className="num">
                    {s.tx.toLocaleString()}
                    <div className="hist-label">{ms(s.tx_ms)} TX airtime</div>
                  </td>
                  <UtilCell usage={usageBySlot.get(s.name) ?? null} scanMode={scanMode} windowS={noise.data?.window_s} />
                  <td>
                    <div className="slot-signal">
                      <SignalHistogram hist={s.signal.rssi_hist} />
                      <span className="mono">
                        {s.signal.samples.toLocaleString()} samples ·{" "}
                        {s.signal.rssi_last === null
                          ? "no measurement yet"
                          : `last ${s.signal.rssi_last} dBm, min ${s.signal.rssi_min}, max ${s.signal.rssi_max}`}
                      </span>
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : (
          <div className="empty">
            <div className="big">
              <Users size={22} />
            </div>
            <b>No receive slots configured</b>
            <p className="n">No frame counts to show until a receive plan is configured.</p>
          </div>
        )}
      </div>

      <div className="section-title">
        <h2>Channel conditions</h2>
        <span className="hist-label">noise floor, frame gaps and channel utilization per slot</span>
        <span className="rule" />
        <div className="window-pick" role="group" aria-label="condition window">
          {NOISE_WINDOWS.map(([s, label]) => (
            <button
              key={s}
              type="button"
              className={`btn sm ghost${noiseWin === s ? " on" : ""}`}
              aria-pressed={noiseWin === s}
              onClick={() => setNoiseWin(s)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      <NoisePanel
        data={noise.data}
        loading={noise.loading}
        error={noise.error?.message ?? null}
        askedS={noiseWin}
      />

      <SpectrumAnalyzer api={spectrum} radioLink={status?.radio_link} />
    </>
  );
}
