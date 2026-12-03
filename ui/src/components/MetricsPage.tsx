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
  getMetrics,
  getNoise,
  type MetricBucket,
  type MetricsData,
  type SlotRow,
} from "../api";
import { usePoll } from "../hooks/usePoll";
import { useToken } from "../context/TokenContext";
import { StatCard } from "./StatCard";
import { SignalHistogram } from "./SignalHistogram";
import { NoisePanel } from "./NoisePanel";
import { PageTitle } from "./PageTitle";
import {
  ColumnChart,
  StepChart,
  binMinutes,
  type ChartBin,
  type Series,
} from "./TimeSeriesChart";
import { dutyPct, freqMHz, ms } from "../format";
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
      Every series is a delta of the same minute counters, so a chart and a total cannot
      disagree. A move spread over quiet minutes lands in the minute the engine saw it.
    </p>
    <p>
      <code>decoded</code> is counted where the decrypt happens; <code>neighbours</code> is a
      gauge, not a delta. Nothing persists — a restart starts a new series. The condition
      panel has its own window in seconds and prints it.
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
  const { token } = useToken();
  const [windowMin, setWindowMin] = useState(60);
  const { data, error } = usePoll<MetricsData>(
    () => getMetrics(token, windowMin),
    5000,
    [token, windowMin],
  );

  // The condition rings are their own window, in seconds, and deliberately not
  // tied to `windowMin`: `COND_SEC_CAP` is 900 rows, so a condition question
  // longer than fifteen minutes has no answer to give, and a control that offered
  // one would be a lie. Changing it re-keys the poll.
  const [noiseWin, setNoiseWin] = useState(300);
  const noise = usePoll(() => getNoise(token, noiseWin), 10000, [token, noiseWin]);

  if (error && !data) {
    return (
      <>
        <PageTitle title="Metrics" summary="Minute buckets from the engine's counters" help={PAGE_HELP} />
        <div className="card pad">
          <div className="empty">
            <div className="big">⚠</div>
            <b>Could not read the metrics ring</b>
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
  const decoded = one((b) => b.decoded);
  const txRelay = binMinutes(series, (i) => [
    series[i].relayed,
    Math.max(0, series[i].tx - series[i].relayed),
  ]);
  const duty = one((b) => b.duty_ms);
  const unused = binMinutes(series, (i) => [series[i].dup, series[i].drop, series[i].errors]);
  const neighbours = one((b) => b.neighbours);
  const rxBySlot = slotSeries(series, order, "rx");

  const short = data && data.window.retained_minutes < data.window.minutes;
  const otherTx = summary ? Math.max(0, summary.tx - summary.relayed) : 0;

  return (
    <>
      <PageTitle
        title="Metrics"
        summary={
          <>
            One-minute buckets of the counters <code>ctl status</code> reports —
            window <span className="mono">{span}</span>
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
            n={`${summary.active_minutes} of ${data.window.minutes} min active`}
            tone="teal"
            icon={<Activity size={13} />}
          />
          <StatCard
            k="Airframes"
            v={`${summary.mt.toLocaleString()} / ${summary.mc.toLocaleString()}`}
            n={`Meshtastic / MeshCore · ${summary.crc.toLocaleString()} never parsed`}
            icon={<Radio size={13} />}
          />
          <StatCard
            k="Decrypted"
            v={summary.decoded.toLocaleString()}
            n="frames an armed channel opened"
            tone="blue"
            icon={<ShieldCheck size={13} />}
          />
          <StatCard
            k="Transmits"
            v={summary.tx.toLocaleString()}
            n={`${summary.relayed.toLocaleString()} relayed, ${otherTx.toLocaleString()} advert or send`}
            tone="amber"
            icon={<ArrowDownUp size={13} />}
          />

        </div>
      ) : null}

      {short ? (
        <div className="notice">
          <AlertTriangle size={16} />
          <span>
            The ring holds <b>{data?.window.retained_minutes}</b> of the{" "}
            <b>{data?.window.minutes}</b> minutes asked for (capacity{" "}
            {data?.window.capacity_minutes}). The rest of the window is drawn as zeros — that is a
            young run, not an hour that was quiet.
          </span>
        </div>
      ) : null}


      <div className="section-title">
        <h2>Heard</h2>
        <span className="hist-label">what the PHY delivered</span>
        <span className="rule" />
      </div>

      <div className="two-col">
        <ChartCard
          title="Frames per minute"
          hint="mt + mc + crc"
        >
          <ColumnChart
            series={[
              { name: "Meshtastic", color: BLUE, values: heard.columns.map((c) => c[0]), stack: true },
              { name: "MeshCore", color: VIOLET, values: heard.columns.map((c) => c[1]), stack: true },
              { name: "CRC failed", color: RED, values: heard.columns.map((c) => c[2]), stack: true },
            ]}
            bins={heard.bins}
            minutesPerColumn={heard.minutesPerColumn}
            yLabel="frames"
          />
          <div className="chart-note">
            <code>frames == mt + mc + crc</code> · peak {summary?.peak_frames_per_minute ?? 0}/min ·{" "}
            {summary?.crc.toLocaleString() ?? 0} CRC-failed, not counted as an airframe. Repeats are
            counted.
          </div>
        </ChartCard>

        <ChartCard title="Opened by an armed channel" hint="decoder-driven">
          <ColumnChart
            series={[{ name: "decrypted", color: TEAL, values: decoded.columns.map((c) => c[0]) }]}
            bins={decoded.bins}
            minutesPerColumn={decoded.minutesPerColumn}
            yLabel="frames"
          />
          <div className="chart-note">
            {summary?.decoded.toLocaleString() ?? 0} of {summary?.frames.toLocaleString() ?? 0} frames
            · repeats decrypt again.
          </div>
        </ChartCard>
      </div>

      <div className="two-col">
        <ChartCard title="RX per slot" hint={`${order.length} slot(s)`}>
          {order.length === 0 ? (
            <div className="chart-empty">No slots armed.</div>
          ) : (
            <ColumnChart
              series={rxBySlot.series}
              bins={rxBySlot.bins}
              minutesPerColumn={rxBySlot.minutesPerColumn}
              yLabel="rx"
            />
          )}
        </ChartCard>
      </div>

      <div className="section-title">
        <h2>Sent</h2>
        <span className="hist-label">what this radio put on air</span>
        <span className="rule" />
      </div>

      <div className="two-col">
        <ChartCard title="Transmits per minute" hint="relayed + adverts">
          <ColumnChart
            series={[
              { name: "relayed", color: TEAL, values: txRelay.columns.map((c) => c[0]), stack: true },
              {
                name: "advert or operator send",
                color: AMBER,
                values: txRelay.columns.map((c) => c[1]),
                stack: true,
              },
            ]}
            bins={txRelay.bins}
            minutesPerColumn={txRelay.minutesPerColumn}
            yLabel="transmits"
          />
          <div className="chart-note">
            {summary?.tx.toLocaleString() ?? 0} transmits · {summary?.relayed.toLocaleString() ?? 0} relayed ·{" "}
            {otherTx.toLocaleString()} advert or send. <code>irq=0</code> in a log line means a
            transmit that never happened.
          </div>
        </ChartCard>

        <ChartCard title="TX airtime charged" hint="what duty spent">
          <ColumnChart
            series={[{ name: "airtime", color: AMBER, values: duty.columns.map((c) => c[0]) }]}
            bins={duty.bins}
            minutesPerColumn={duty.minutesPerColumn}
            yLabel="ms"
          />
          <div className="chart-note">
            the daemon&rsquo;s duty window now holds {ms(data?.duty.used_ms ?? 0)} of{" "}
            {ms(data?.duty.budget_ms ?? 0)} (
            {dutyPct(data?.duty.used_ms ?? 0, data?.duty.budget_ms ?? 0)}).
          </div>
        </ChartCard>
      </div>

      <div className="section-title">
        <h2>Why a chart is quiet</h2>
        <span className="hist-label">the counters that answer that</span>
        <span className="rule" />
      </div>

      <div className="two-col">
        <ChartCard title="Heard, not repeated" hint="why a frame stopped">
          <ColumnChart
            series={[
              {
                name: "duplicate hearing",
                color: AMBER,
                values: unused.columns.map((c) => c[0]),
                stack: true,
              },
              {
                name: "dropped (bridge / budget)",
                color: DIM,
                values: unused.columns.map((c) => c[1]),
                stack: true,
              },
              { name: "TX failure", color: RED, values: unused.columns.map((c) => c[2]), stack: true },
            ]}
            bins={unused.bins}
            minutesPerColumn={unused.minutesPerColumn}
            yLabel="frames"
          />
          <div className="chart-note">
            {summary?.dup.toLocaleString() ?? 0} duplicates, {summary?.drop.toLocaleString() ?? 0}{" "}
            dropped, {summary?.errors.toLocaleString() ?? 0} TX failures.
          </div>
        </ChartCard>

        <ChartCard title="Neighbours known" hint="a gauge, end of each minute">
          <StepChart
            values={neighbours.columns.map((c) => c[0])}
            bins={neighbours.bins}
            label="neighbours"
            minutesPerColumn={neighbours.minutesPerColumn}
          />
          <div className="chart-note">
            the count at the end of each minute — not a count of events.
          </div>
        </ChartCard>
      </div>

      <div className="section-title">
        <h2>Slots</h2>
        <span className="hist-label">
          armed plan and rebroadcast role · the window above, and since the run started
        </span>
        <span className="rule" />
      </div>

      <div className="card table-wrap">
        {data && data.slots.length > 0 ? (
          <table className="data">
            <thead>
              <tr>
                <th>Slot</th>
                <th>Armed as</th>
                <th className="num">RX in window</th>
                <th className="num">TX in window</th>
                <th className="num">RX total</th>
                <th className="num">TX total</th>
                <th>Signal of arriving frames</th>
              </tr>
            </thead>
            <tbody>
              {data.slots.map((s: SlotRow) => (
                <tr key={s.name}>
                  <td>
                    <b>{s.name}</b>
                    <div className="hist-label">{s.protocol}</div>
                  </td>
                  <td className="mono">
                    {freqMHz(s.freq_hz)} MHz · SF{s.sf}/{s.bw_khz === 62 ? "62.5" : s.bw_khz}k · CR{s.cr} · sw 0x
                    {s.sync_word.toString(16).toUpperCase().padStart(4, "0")}
                    <div className="hist-label">
                      dwell {ms(s.dwell_ms)} · duty {ms(s.duty_used_ms)} / {ms(s.duty_budget_ms)}
                    </div>
                    <div className="hist-label" title={s.role ? `role source: ${s.role_source ?? "not reported"}` : undefined}>
                      {s.role ? (
                        <>
                          role <b>{s.role.replace(/_/g, " ")}</b>
                          {s.role_source === "slot" ? " (slot)" : ""}
                        </>
                      ) : (
                        "no role — MeshCore delay is [mc_relay]"
                      )}
                    </div>
                  </td>
                  <td className="num">{slotTotal(series, s.name, "rx").toLocaleString()}</td>
                  <td className="num">{slotTotal(series, s.name, "tx").toLocaleString()}</td>
                  <td className="num">
                    {s.rx.toLocaleString()}
                    {s.active ? (
                      <div>
                        <span className="badge teal">armed now</span>
                      </div>
                    ) : null}
                  </td>
                  <td className="num">
                    {s.tx.toLocaleString()}
                    <div className="hist-label">{ms(s.tx_ms)} on air</div>
                  </td>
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
            <b>No slots armed</b>
            <p className="n">Nothing to bucket until the scan loop has a plan.</p>
          </div>
        )}
      </div>

      <div className="section-title">
        <h2>Channel condition</h2>
        <span className="hist-label">how loud the air is</span>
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
      <p className="n metrics-note">
        Floor, inter-frame gaps and channel use, as the scan loop measured them — its own window,
        printed by the panel.
      </p>

      <NoisePanel
        data={noise.data}
        loading={noise.loading}
        error={noise.error?.message ?? null}
        askedS={noiseWin}
      />

      <div className="page-foot">
        {data ? (
          <>
            Since the run started: {data.totals.rx.toLocaleString()} RX,{" "}
            {data.totals.relayed.toLocaleString()} relayed, {data.totals.mc_dup.toLocaleString()}{" "}
            MeshCore duplicates, {data.totals.neighbours.toLocaleString()} neighbours · counters
            polled every 5 s, channel condition every 10 s
          </>
        ) : (
          "loading…"
        )}
      </div>
    </>
  );
}
