/**
 * Hand-rolled minute-column charts. No chart dependency: the shapes needed here
 * are columns and one step line, and a library that draws them would own the
 * axis, the legend and the colours — which are exactly the parts this project
 * has rules about (one accent, state never carried by colour alone, no
 * gradients).
 *
 * The plot is SVG at a fixed 150 px height with `preserveAspectRatio="none"`,
 * so it fills whatever width the card gives it; every label is HTML, so type
 * stays inside the design system instead of being stretched by the viewBox.
 *
 * Every value is summed into at most `MAX_COLUMNS` columns. A 12-hour window is
 * 720 minutes, and 720 DOM nodes per chart per poll is both slow and unreadable;
 * binning is stated in the chart's own caption, because "each column is 3
 * minutes" changes how a spike should be read.
 */
import "../styles/charts.css";

const MAX_COLUMNS = 240;
const W = 720;
const H = 150;

export interface Series {
  name: string;
  /** A CSS colour — a token from `styles.css`, not a new hue. */
  color: string;
  values: number[];
  /** Stacked on the previous series instead of drawn from the baseline. */
  stack?: boolean;
}

export interface ChartBin {
  /** Unix seconds of the first minute in the column. */
  from: number;
  /** Unix seconds of the last minute in the column, inclusive. */
  to: number;
}

export interface ColumnChartProps {
  series: Series[];
  bins: ChartBin[];
  /** Minutes each column covers; only used to word the caption. */
  minutesPerColumn: number;
  yLabel: string;
}

function niceMax(v: number): number {
  if (v <= 4) return Math.max(1, Math.ceil(v));
  const mag = 10 ** Math.floor(Math.log10(v));
  for (const step of [1, 2, 2.5, 5, 10]) {
    if (v <= step * mag) return step * mag;
  }
  return 10 * mag;
}

function clock(unix: number): string {
  return new Date(unix * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

function axis(bins: ChartBin[]): string[] {
  const n = bins.length;
  if (n <= 1) return [clock(bins[0]?.from ?? 0)];
  return [clock(bins[0].from), clock(bins[Math.floor(n / 2)].from), clock(bins[n - 1].to)];
}

export function ColumnChart({ series, bins, minutesPerColumn, yLabel }: ColumnChartProps) {
  const n = bins.length;
  if (n === 0) return <div className="chart-empty">No minutes to draw yet.</div>;

  // Stack offsets are computed up front: the top of the tallest bar is what has
  // to fit under the axis ceiling, and drawing order then has nothing to do with
  // how the scale was chosen.
  const offsets: number[][] = [];
  let running = new Array(n).fill(0);
  for (const s of series) {
    offsets.push(running.slice());
    if (s.stack) running = running.map((v, i) => v + (s.values[i] ?? 0));
  }
  const tops = new Array(n).fill(0);
  series.forEach((s, si) => {
    s.values.forEach((v, i) => {
      // A stacked column's visual top is its running total; an unstacked
      // series' is its own value, so a chart of one series reads its own peak.
      const top = s.stack ? offsets[si][i] + v : v;
      if (top > tops[i]) tops[i] = top;
    });
  });
  const peak = Math.max(1, ...series.flatMap((s) => s.values), ...tops);
  const max = niceMax(peak);

  const colW = W / n;
  const barW = Math.max(1.2, colW * 0.72);
  const y = (v: number) => H - (v / max) * H;
  const span = minutesPerColumn > 1 ? `each column is ${minutesPerColumn} min` : "1-minute columns";

  return (
    <div className="chart">
      <div className="chart-plot">
        <span className="chart-y chart-y-top">{max.toLocaleString()}</span>
        <span className="chart-y chart-y-unit">{yLabel}</span>
        <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-hidden="true" focusable="false">
          {[0, 0.25, 0.5, 0.75].map((f) => (
            <line key={f} x1={0} x2={W} y1={H * f} y2={H * f} className="grid" />
          ))}
          {series.map((s, si) =>
            s.values.map((v, i) => {
              if (v === 0) return null;
              const bottom = s.stack ? offsets[si][i] : 0;
              return (
                <rect
                  key={`${s.name}-${i}`}
                  x={i * colW + (colW - barW) / 2}
                  y={y(bottom + v)}
                  width={barW}
                  height={Math.max(1.5, (v / max) * H)}
                  fill={s.color}
                >
                  <title>{`${clock(bins[i].from)}${
                    minutesPerColumn > 1 ? ` – ${clock(bins[i].to)}` : ""
                  } · ${s.name} ${v.toLocaleString()}`}</title>
                </rect>
              );
            }),
          )}
        </svg>
      </div>
      <div className="chart-x">
        {axis(bins).map((t, i) => (
          <span key={i}>{t}</span>
        ))}
      </div>
      <div className="chart-foot">
        <span className="chart-legend">
          {series.map((s) => (
            <span key={s.name} className="chart-key">
              <span className="chart-swatch" style={{ background: s.color }} />
              {s.name}
              <b>{s.values.reduce((a, b) => a + b, 0).toLocaleString()}</b>
            </span>
          ))}
        </span>
        <span className="chart-note">
          {span} · peak {Math.max(...tops).toLocaleString()} per column
        </span>
      </div>
    </div>
  );
}

/**
 * A gauge over time (neighbours known), drawn as a step line: the value is a
 * reading taken at the end of a minute, so connecting the readings with slopes
 * would invent a change that was never observed.
 */
export function StepChart({
  values,
  bins,
  label,
  minutesPerColumn,
}: {
  values: number[];
  bins: ChartBin[];
  label: string;
  minutesPerColumn: number;
}) {
  const n = values.length;
  if (n === 0) return <div className="chart-empty">No minutes to draw yet.</div>;
  const max = niceMax(Math.max(1, ...values));
  const colW = W / n;
  const y = (v: number) => H - (v / max) * H;
  const pts = values
    .map((v, i) => `${i * colW},${y(v)} ${(i + 1) * colW},${y(v)}`)
    .join(" ");

  return (
    <div className="chart">
      <div className="chart-plot">
        <span className="chart-y chart-y-top">{max.toLocaleString()}</span>
        <span className="chart-y chart-y-unit">{label}</span>
        <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-hidden="true" focusable="false">
          {[0, 0.5].map((f) => (
            <line key={f} x1={0} x2={W} y1={H * f} y2={H * f} className="grid" />
          ))}
          <polyline points={pts} className="step" />
        </svg>
      </div>
      <div className="chart-x">
        {axis(bins).map((t, i) => (
          <span key={i}>{t}</span>
        ))}
      </div>
      <div className="chart-foot">
        <span className="chart-legend">
          <span className="chart-key">
            <span className="chart-swatch line" />
            {label}
            <b>{values[n - 1].toLocaleString()}</b> at the last retained minute
          </span>
        </span>
        <span className="chart-note">
          {minutesPerColumn > 1 ? `each column is ${minutesPerColumn} min` : "1-minute readings"} ·
          high {Math.max(...values).toLocaleString()}
        </span>
      </div>
    </div>
  );
}

/**
 * Sum per-minute buckets into at most MAX_COLUMNS columns. `get` returns one
 * number per series for a bucket, so all charts on a page bin identically and
 * their columns still line up with each other.
 */
export function binMinutes(
  buckets: Array<{ minute: number }>,
  get: (i: number) => number[],
): { bins: ChartBin[]; columns: number[][]; minutesPerColumn: number } {
  const n = buckets.length;
  const size = Math.max(1, Math.ceil(n / MAX_COLUMNS));
  const bins: ChartBin[] = [];
  const columns: number[][] = [];
  // The width comes from the first bucket — but a page that opens before the
  // first poll has *no* buckets, and calling the accessor to learn a width the
  // loop will never use is how an empty ring crashed the page instead of
  // drawing an empty chart.
  const width = n > 0 ? get(0).length : 0;
  for (let i = 0; i < n; i += size) {
    const end = Math.min(n, i + size);
    bins.push({ from: buckets[i].minute * 60, to: buckets[end - 1].minute * 60 + 59 });
    const acc = new Array(width).fill(0);
    for (let j = i; j < end; j++) {
      const vals = get(j);
      for (let k = 0; k < width; k++) acc[k] += vals[k];
    }
    columns.push(acc);
  }
  return { bins, columns, minutesPerColumn: size };
}
