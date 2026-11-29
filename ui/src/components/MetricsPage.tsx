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
  Ban,
  Gauge,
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
        <div className="page-head">
          <div>
            <h1>Metrics</h1>
            <div className="sub">Minute buckets from the engine's counters</div>
          </div>
        </div>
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
  const crc = one((b) => b.crc);
  const txRelay = binMinutes(series, (i) => [
    series[i].relayed,
    Math.max(0, series[i].tx - series[i].relayed),
  ]);
  const duty = one((b) => b.duty_ms);
  const unused = binMinutes(series, (i) => [series[i].dup, series[i].drop, series[i].errors]);
  const neighbours = one((b) => b.neighbours);
  const rxBySlot = slotSeries(series, order, "rx");
  const txBySlot = slotSeries(series, order, "tx");

  const short = data && data.window.retained_minutes < data.window.minutes;
  const otherTx = summary ? Math.max(0, summary.tx - summary.relayed) : 0;

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Metrics</h1>
          <div className="sub">
            One-minute buckets of the counters <code>ctl status</code> reports, so a chart and a
            total cannot disagree. <span className="mono">{span}</span>
          </div>
        </div>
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
      </div>

      {data && summary ? (
        <div className="stat-grid">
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
          <StatCard
            k="Duplicates"
            v={summary.dup.toLocaleString()}
            n={`${summary.drop.toLocaleString()} dropped · ${summary.crc.toLocaleString()} CRC-failed · ${summary.errors.toLocaleString()} TX failures`}
            icon={<Ban size={13} />}
          />
          <StatCard
            k="Busiest minute"
            v={`${summary.peak_frames_per_minute}/min`}
            n={`${ms(summary.duty_ms)} of TX airtime in the window`}
            icon={<Gauge size={13} />}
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

      <div className="notice">
        <Activity size={16} />
        <span>
          A minute's count is what the engine <b>observed</b> in it. The counters are sampled when
          something happens, so movement spread over several quiet minutes lands in the minute it
          was finally seen — the only claim a passive reader can make. <code>decoded</code> is
          counted where the decrypt happens and <code>neighbours</code> is a gauge, not a count of
          events. Nothing here is persisted: a restart starts a new series, because subtracting one
          process's totals from another's would print a fiction.
        </span>
      </div>

      <div className="section-title">
        <h2>Heard</h2>
        <span className="hist-label">what the PHY delivered</span>
        <span className="rule" />
      </div>

      <div className="two-col">
        <ChartCard
          title="Frames per minute"
          hint="three terms that sum to the frame count"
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
            <code>frames == mt + mc + crc</code>, which is why a MeshCore frame appears once and a
            CRC failure is not counted as an airframe. Repeats are counted, because the engine
            counts hearings: a frame three repeaters copy arrives three times.
          </div>
        </ChartCard>

        <ChartCard title="Opened by an armed channel" hint="the only counter driven by the decoder">
          <ColumnChart
            series={[{ name: "decrypted", color: TEAL, values: decoded.columns.map((c) => c[0]) }]}
            bins={decoded.bins}
            minutesPerColumn={decoded.minutesPerColumn}
            yLabel="frames"
          />
          <div className="chart-note">
            A Meshtastic frame whose PSK we hold, or a MeshCore group text whose MAC checks.
            Repeats decrypt again, so this tracks hearings too — {summary?.decoded.toLocaleString()}{" "}
            of {summary?.frames.toLocaleString()} frames in the window.
          </div>
        </ChartCard>
      </div>

      <div className="two-col">
        <ChartCard title="RX per slot" hint={`${order.length} slot(s), plan order`}>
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

        <ChartCard
          title="Frames the PHY could not read"
          hint="the third term, on its own scale"
        >
          <ColumnChart
            series={[{ name: "CRC / header failed", color: RED, values: crc.columns.map((c) => c[0]) }]}
            bins={crc.bins}
            minutesPerColumn={crc.minutesPerColumn}
            yLabel="frames"
          />
          <div className="chart-note">
            {crc.columns.reduce((a, c) => a + c[0], 0).toLocaleString()} in the window, drawn again
            here because on a busy hour that term is a few pixels tall in the stack above. These are
            mostly the noise floor of a slot: the RSSI histograms below include them, because a
            failed read is still a measurement.
          </div>
        </ChartCard>
      </div>

      <div className="section-title">
        <h2>Sent</h2>
        <span className="hist-label">what this radio put on air</span>
        <span className="rule" />
      </div>

      <div className="two-col">
        <ChartCard title="Transmits per minute" hint="relayed, plus adverts and operator sends">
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
            A transmit is one burst that left the chip. The <code>on air</code> log line beside it
            carries <code>mode=</code> and <code>irq=</code>: <code>irq=0x0000</code> there means a
            transmit that never happened.
          </div>
        </ChartCard>

        <ChartCard title="TX airtime charged" hint="what the duty meter spent, per column">
          <ColumnChart
            series={[{ name: "airtime", color: AMBER, values: duty.columns.map((c) => c[0]) }]}
            bins={duty.bins}
            minutesPerColumn={duty.minutesPerColumn}
            yLabel="ms"
          />
          <div className="chart-note">
            The enforced sliding window right now holds {ms(data?.duty.used_ms ?? 0)} of{" "}
            {ms(data?.duty.budget_ms ?? 0)} ({dutyPct(data?.duty.used_ms ?? 0, data?.duty.budget_ms ?? 0)}
            ) — that is the daemon's regulatory window, not this chart's window.
          </div>
        </ChartCard>
      </div>

      <ChartCard title="TX per slot" hint={`${order.length} slot(s), plan order`}>
        {order.length === 0 ? (
          <div className="chart-empty">No slots armed.</div>
        ) : (
          <ColumnChart
            series={txBySlot.series}
            bins={txBySlot.bins}
            minutesPerColumn={txBySlot.minutesPerColumn}
            yLabel="tx"
          />
        )}
      </ChartCard>

      <div className="section-title">
        <h2>Why a chart is quiet</h2>
        <span className="hist-label">the counters that answer that</span>
        <span className="rule" />
      </div>

      <div className="two-col">
        <ChartCard title="Heard, not repeated" hint="stacked · three reasons a frame stopped here">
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
            A duplicate is the loop guard working: we heard a frame whose packet hash we already
            hold — including our own copy coming back.
          </div>
        </ChartCard>

        <ChartCard title="Neighbours known" hint="a gauge — the count at the end of each minute">
          <StepChart
            values={neighbours.columns.map((c) => c[0])}
            bins={neighbours.bins}
            label="neighbours"
            minutesPerColumn={neighbours.minutesPerColumn}
          />
          <div className="chart-note">
            Names and node ids this run has heard, not a count of events. A node that goes quiet is
            still in the number until the run forgets it.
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

      <div className="card">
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
                    {freqMHz(s.freq_hz)} MHz · SF{s.sf}/
                    {s.bw_khz === 62 ? "62.5" : s.bw_khz}k · CR{s.cr} · sw 0x
                    {s.sync_word.toString(16).toUpperCase()}
                    <div className="hist-label">
                      dwell {ms(s.dwell_ms)} · duty {ms(s.duty_used_ms)} / {ms(s.duty_budget_ms)}
                    </div>
                    <div className="hist-label">
                      {s.role ? (
                        <>
                          role <b>{s.role.replace(/_/g, " ")}</b>
                          {s.role_source === "relay"
                            ? " — takes [relay] role; the window is drawn from it"
                            : s.role_source === "slot"
                              ? " — this slot’s own role key"
                              : // A role with no provenance is still the role in force, but
                                // the page may not name a source the daemon did not answer.
                                " — source not reported"}
                        </>
                      ) : (
                        // MeshCore answers no role, so the row says what that air is
                        // instead of printing the Meshtastic default it ignores.
                        "no device role — MeshCore’s forward delay is [mc_relay]"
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
        <span className="hist-label">how loud the air is · GET /api/noise</span>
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
