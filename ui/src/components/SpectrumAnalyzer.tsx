import { useEffect, useMemo, useRef, useState } from "react";
import { freqMHz } from "../format";
import type { SpectrumApi } from "../hooks/useSpectrum";
import { spectrumSweepKey } from "../api";
import type { RadioLink, SpectrumBin, SpectrumConf, SpectrumMethod, SpectrumSweep } from "../api";
import "../styles/spectrum.css";

const W = 720;
const TRACE_H = 220;
const WATERFALL_ROWS = 32;
const WATERFALL_HEIGHT = 180;
const WATERFALL_ROW_HEIGHT = WATERFALL_HEIGHT / WATERFALL_ROWS;
const POWER_BIN_COUNT = 33;
const EXPERIMENTAL_NOTE = "Experimental volatile patch; power histogram, not calibrated dBm";

/** One row per sweep at a center. A partial snapshot replaces its sweep's older
 * partial row; a completed sweep always wins over its partial snapshots. */
function recentWaterfallRows(sweeps: SpectrumSweep[]): SpectrumSweep[] {
  const bySweep = new Map<string, SpectrumSweep>();
  for (const sweep of sweeps) {
    const key = spectrumSweepKey(sweep);
    const previous = bySweep.get(key);
    if (!previous
      || (previous.partial && !sweep.partial)
      || (previous.partial === sweep.partial && sweep.ts_ms >= previous.ts_ms)) {
      bySweep.set(key, sweep);
    }
  }
  return [...bySweep.values()]
    .sort((a, b) => a.ts_ms - b.ts_ms || a.sweep_id - b.sweep_id || a.seq - b.seq)
    .slice(-WATERFALL_ROWS);
}

/** Fixed-height rows are bottom-aligned, so each arrival moves history upward. */
function waterfallRowGeometry(row: number, count: number): [number, number] {
  return [(WATERFALL_ROWS - count + row) * WATERFALL_ROW_HEIGHT, WATERFALL_ROW_HEIGHT - 0.25];
}

function dbm(v: number | null | undefined): string {
  return v === null || v === undefined ? "—" : `${v} dBm`;
}

function methodName(method: string): string {
  if (method === "cad") return "CAD activity";
  if (method === "spectral-scan") return "Power histogram (experimental)";
  return "RSSI sweep";
}

function timeOf(sweep: SpectrumSweep | undefined): string {
  if (!sweep) return "no sweep yet";
  return new Date(sweep.ts_ms).toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function validLevels(bins: SpectrumBin[]): number[] {
  return bins.flatMap((b) => (b.rssi_dbm === null ? [] : [b.rssi_dbm]));
}

function rangeOf(bins: SpectrumBin[]): [number, number] {
  if (bins.length === 0) return [902_000_000, 928_000_000];
  return [bins[0].freq_hz, bins[bins.length - 1].freq_hz];
}

/** The plan's axis when no completed sweep exists yet. An empty band is an
 * explicit frequencies-only plan, not a request for the default band. */
function plannedRange(plan: SpectrumConf | undefined): [number, number] {
  const frequencies = [...(plan?.freqs ?? [])];
  const band = plan?.band;
  if (band && band.length === 2) {
    const step = Math.max(1, (plan?.step_khz ?? 250) * 1000);
    for (let f = band[0]; f <= band[1]; f += step) frequencies.push(f);
  }
  if (frequencies.length === 0) return [902_000_000, 928_000_000];
  frequencies.sort((a, b) => a - b);
  return [frequencies[0], frequencies[frequencies.length - 1]];
}

/** Keep the loudest bin when several frequencies share one screen column. */
function columns(bins: SpectrumBin[], max = 120): SpectrumBin[] {
  if (bins.length <= max) return bins;
  const size = bins.length / max;
  return Array.from({ length: max }, (_, i) => {
    const group = bins.slice(Math.floor(i * size), Math.max(Math.floor(i * size) + 1, Math.floor((i + 1) * size)));
    return group.reduce((best, b) => {
      if (!best) return b;
      if (b.detected === true) return b;
      if (best.detected === true) return best;
      return (b.rssi_dbm ?? -999) > (best.rssi_dbm ?? -999) ? b : best;
    }, null as SpectrumBin | null) ?? group[0];
  });
}

function Trace({
  sweep,
  plan,
  method,
}: {
  sweep?: SpectrumSweep;
  plan?: SpectrumConf;
  method: string;
}) {
  const bins = sweep ? columns(sweep.bins) : [];
  const [lo, hi] = sweep?.partial
    ? plannedRange(plan)
    : bins.length ? rangeOf(bins) : plannedRange(plan);
  const levels = validLevels(bins);
  const isCad = (sweep?.method ?? method) === "cad";
  const min = levels.length ? Math.min(...levels) : -110;
  const max = levels.length ? Math.max(...levels) : -70;
  const floor = Math.min(min, max - 30);
  const ceiling = Math.max(max, floor + 30);
  const x = (f: number) => (hi === lo ? W / 2 : ((f - lo) / (hi - lo)) * W);
  const y = (v: number) => TRACE_H - ((v - floor) / (ceiling - floor)) * TRACE_H;
  const points = bins
    .map((b, i) => ({ b, i, px: x(b.freq_hz), py: b.rssi_dbm === null ? null : y(b.rssi_dbm) }))
    .filter((p) => p.py !== null);
  // A missing bin is a gap, not permission to draw a line through it.
  const pathSegments: string[] = [];
  let segment: string[] = [];
  for (const b of bins) {
    const py = b.rssi_dbm === null ? null : y(b.rssi_dbm);
    if (py === null) {
      if (segment.length) pathSegments.push(segment.join(" "));
      segment = [];
      continue;
    }
    segment.push(`${segment.length ? "L" : "M"} ${x(b.freq_hz).toFixed(2)} ${py.toFixed(2)}`);
  }
  if (segment.length) pathSegments.push(segment.join(" "));
  const path = pathSegments.join(" ");
  const peak = points.reduce<(typeof points)[number] | null>((best, p) => {
    if (!best || (p.b.rssi_dbm ?? -999) > (best.b.rssi_dbm ?? -999)) return p;
    return best;
  }, null);

  return (
    <div className="spectrum-plot">
      <div className="spectrum-y" aria-hidden="true">
        <span>{dbm(ceiling)}</span>
        <span>{dbm(floor)}</span>
      </div>
      <svg
        viewBox={`0 0 ${W} ${TRACE_H}`}
        preserveAspectRatio="none"
        role="img"
        aria-label={`${methodName(sweep?.method ?? method)} from ${freqMHz(lo)} to ${freqMHz(hi)} MHz${sweep ? "" : " — no completed sweep"}`}
      >
        <title>{`${methodName(sweep?.method ?? method)}; peak ${peak ? dbm(peak.b.rssi_dbm) : "not measured"}`}</title>
        {[0.25, 0.5, 0.75].map((p) => (
          <line key={p} x1="0" x2={W} y1={TRACE_H * p} y2={TRACE_H * p} className="spectrum-grid" />
        ))}
        {isCad ? (
          bins.map((b) => (
            <g key={b.freq_hz}>
              <line x1={x(b.freq_hz)} x2={x(b.freq_hz)} y1="0" y2={TRACE_H} className="spectrum-grid" />
              {b.detected === true ? (
                <circle cx={x(b.freq_hz)} cy={TRACE_H / 2} r="5" className="spectrum-hit" />
              ) : b.detected === false ? (
                <circle cx={x(b.freq_hz)} cy={TRACE_H / 2} r="2" className="spectrum-clear" />
              ) : null}
            </g>
          ))
        ) : (
          <>
            <path d={path} className="spectrum-trace" />
            {peak ? <circle cx={peak.px} cy={peak.py!} r="4" className="spectrum-peak" /> : null}
          </>
        )}
      </svg>
      <div className="spectrum-x" aria-hidden="true">
        <span>{freqMHz(lo)} MHz</span>
        <span>{freqMHz((lo + hi) / 2)} MHz</span>
        <span>{freqMHz(hi)} MHz</span>
      </div>
      <div className="spectrum-legend">
        {isCad ? (
          <><span className="spectrum-key hit">● detected</span><span className="spectrum-key clear">○ clear</span><span>— no reading</span></>
        ) : (
          <><span className="spectrum-key trace">— median RSSI</span><span className="spectrum-key peak">● peak</span><span>— no reading</span></>
        )}
      </div>
    </div>
  );
}

function Waterfall({ sweeps, plan }: { sweeps: SpectrumSweep[]; plan?: SpectrumConf }) {
  const rows = recentWaterfallRows(sweeps);
  const all = rows.flatMap((s) => validLevels(s.bins));
  const floor = all.length ? Math.min(...all) : -110;
  const ceiling = all.length ? Math.max(...all, floor + 20) : -70;
  const height = WATERFALL_HEIGHT;
  const frequencies = rows.flatMap((sweep) => sweep.bins.map((bin) => bin.freq_hz));
  const planned = plannedRange(plan);
  const hasPlan = plan !== undefined
    && (plan.freqs.length > 0 || plan.band?.length === 2);
  const [lo, hi] = hasPlan
    ? [Math.min(planned[0], ...frequencies), Math.max(planned[1], ...frequencies)]
    : frequencies.length
      ? [Math.min(...frequencies), Math.max(...frequencies)]
      : planned;
  const span = hi - lo;
  const hasPartial = rows.some((sweep) => sweep.partial);
  return (
    <div className="spectrum-waterfall" aria-label="Waterfall of recent sweeps">
      <svg
        viewBox={`0 0 ${W} ${height}`}
        preserveAspectRatio="none"
        role="img"
        aria-label={`Frequency by time waterfall${hasPartial ? "; includes a live partial sweep" : ""}`}
      >
        <title>Newest sweep at the bottom; the current sweep updates in place; completed rows scroll history upward</title>
        {rows.map((sweep, row) => {
          const [y, cellHeight] = waterfallRowGeometry(row, rows.length);
          const step = Math.max(1, sweep.step_hz || (span > 0 ? span / 120 : 1));
          const pitch = span === 0 ? W : Math.min(W, Math.max(1, (step / span) * W));
          const width = span === 0 ? W : Math.max(0.5, pitch - 0.25);
          const x = (frequency: number) => span === 0
            ? 0
            : ((frequency - lo) / span) * (W - width);
          return sweep.bins.map((b) => {
            const value = b.rssi_dbm;
            const isCad = sweep.method === "cad";
            const opacity = value === null
              ? (isCad ? 0.35 : 0.25)
              : Math.max(0.08, Math.min(0.95, (value - floor) / Math.max(1, ceiling - floor)));
            const tone = b.detected === true
              ? "spectrum-water-hit"
              : b.detected === false ? "spectrum-clear" : value === null ? "spectrum-missing" : "spectrum-water";
            return (
              <rect
                key={`${sweep.sweep_id}-${sweep.method}-${sweep.ts_ms}-${sweep.bins.length}-${b.freq_hz}`}
                x={x(b.freq_hz).toFixed(2)}
                y={y.toFixed(2)}
                width={width.toFixed(2)}
                height={cellHeight.toFixed(2)}
                className={tone}
                fillOpacity={opacity}
                data-partial={sweep.partial ? "true" : undefined}
                data-sweep={sweep.sweep_id}
                data-snapshot={sweep.ts_ms}
                data-waterfall="rssi"
                data-row={row}
              >
                <title>{`${sweep.partial ? "partial · " : ""}${timeOf(sweep)} · ${freqMHz(b.freq_hz)} MHz · ${dbm(value)}${b.detected === true ? " · CAD detected" : ""}`}</title>
              </rect>
            );
          });
        })}
      </svg>
      <div className="spectrum-x" aria-hidden="true">
        <span>{freqMHz(lo)} MHz</span>
        <span>{hasPartial ? "current sweep updates in place · completed rows scroll upward" : "newest at bottom · scrolls upward"}</span>
        <span>{freqMHz(hi)} MHz</span>
      </div>
    </div>
  );
}

function PowerWaterfall({ sweeps, center }: { sweeps: SpectrumSweep[]; center: number | null }) {
  const rows = recentWaterfallRows(sweeps);
  const allValues = rows.flatMap((sweep) => sweep.power_bins ?? []);
  const max = Math.max(1, ...allValues);
  const hasPartial = rows.some((sweep) => sweep.partial);
  const pitch = W / POWER_BIN_COUNT;
  const centerLabel = center === null ? "" : `Center ${freqMHz(center)} MHz`;
  return (
    <div
      className="spectrum-waterfall spectrum-power-waterfall"
      role="img"
      aria-label={`Experimental power-bin waterfall${centerLabel}; counts over time, not frequency or dBm`}
    >
      <svg viewBox={`0 0 ${W} ${WATERFALL_HEIGHT}`} preserveAspectRatio="none">
        <title>Newest sweep at the bottom; colour shows power-bin sample counts; zero bins are baseline ticks; missing bins are not measured</title>
        {rows.map((sweep, row) => {
          const [rowY, rowHeight] = waterfallRowGeometry(row, rows.length);
          const values = sweep.power_bins ?? [];
          return Array.from({ length: POWER_BIN_COUNT }, (_, bin) => {
            const value = values[bin];
            const numericValue = typeof value === "number" ? value : null;
            const zero = numericValue === 0;
            const opacity = numericValue === null
              ? 0.16
              : zero ? 1 : Math.max(0.08, Math.min(0.95, numericValue / max));
            const tone = numericValue === null
              ? "spectrum-missing"
              : zero ? "spectrum-power-zero" : "spectrum-water-power";
            const rectY = zero ? rowY + rowHeight - 1 : rowY;
            const rectHeight = zero ? 1 : rowHeight;
            return (
              <rect
                key={`${sweep.sweep_id}-${sweep.method}-${sweep.ts_ms}-${bin}`}
                x={(bin * pitch).toFixed(2)}
                y={rectY.toFixed(2)}
                width={Math.max(0.5, pitch - 0.25).toFixed(2)}
                height={rectHeight.toFixed(2)}
                className={tone}
                fillOpacity={opacity}
                data-partial={sweep.partial ? "true" : undefined}
                data-sweep={sweep.sweep_id}
                data-snapshot={sweep.ts_ms}
                data-waterfall="power"
                data-row={row}
                data-bin={bin}
                data-value={numericValue ?? undefined}
              >
                <title>{`${sweep.partial ? "partial · " : ""}${timeOf(sweep)} · bin ${bin}: ${numericValue === null ? "not measured" : `${numericValue} samples`}`}</title>
              </rect>
            );
          });
        })}
      </svg>
      <div className="spectrum-power-caption">
        {centerLabel ? `${centerLabel} · ` : ""}power-bin counts · {hasPartial ? "current scan updates in place" : "one row per completed scan at this center"}
      </div>
      <div className="spectrum-power-caption">newest at bottom · scrolls upward</div>
      <div className="spectrum-x spectrum-power-axis" aria-hidden="true">
        <span>bin 0</span><span>bin 8</span><span>bin 16</span><span>bin 24</span><span>bin 32</span>
      </div>
    </div>
  );
}

type CenterActivityRow = {
  center: number;
  latest: SpectrumSweep;
  latestResult: SpectrumSweep | null;
  nonzero: number;
  max: number | null;
};

const FREQUENCY_MAP_W = 720;
const FREQUENCY_MAP_H = 150;
const FREQUENCY_MAP_BASELINE = 104;
const FREQUENCY_MAP_BAR_MAX = 76;

/** Center-level activity on a real MHz axis. The 33 power bins remain a
 * separate histogram: this map never claims that they are frequency bins. */
function CenterFrequencyMap({
  activity,
  selected,
  onSelect,
}: {
  activity: CenterActivityRow[];
  selected: number | null;
  onSelect: (center: number) => void;
}) {
  const rows = [...activity].sort((a, b) => a.center - b.center);
  if (rows.length === 0) return null;
  const minCenter = rows[0].center;
  const maxCenter = rows[rows.length - 1].center;
  const frequencySpan = maxCenter - minCenter;
  const pitch = Math.min(40, FREQUENCY_MAP_W / rows.length);
  const width = Math.max(2, Math.min(pitch * 0.72, 40));
  const xFor = (center: number) => frequencySpan === 0
    ? (FREQUENCY_MAP_W - width) / 2
    : ((center - minCenter) / frequencySpan) * (FREQUENCY_MAP_W - width);
  const chooseIndex = (index: number) => {
    const row = rows[Math.max(0, Math.min(rows.length - 1, index))];
    if (row) onSelect(row.center);
  };
  const chooseNearest = (fraction: number) => {
    const clamped = Math.max(0, Math.min(1, fraction));
    const frequency = minCenter + clamped * frequencySpan;
    let best = rows[0];
    for (const row of rows) {
      if (Math.abs(row.center - frequency) < Math.abs(best.center - frequency)) best = row;
    }
    onSelect(best.center);
  };
  const tickCount = Math.min(5, rows.length);
  const ticks = Array.from({ length: tickCount }, (_, index) =>
    rows[Math.round((index * (rows.length - 1)) / Math.max(1, tickCount - 1))],
  ).filter((row, index, all) => all.findIndex((candidate) => candidate.center === row.center) === index);
  const selectedRow = rows.find((row) => row.center === selected);

  return (
    <div className="spectrum-frequency">
      <div className="spectrum-power-caption">Center-frequency activity · MHz · center-level only</div>
      <div
        className="spectrum-frequency-map"
        role="slider"
        tabIndex={0}
        aria-label="Experimental center-frequency activity map"
        aria-orientation="horizontal"
        aria-valuemin={minCenter}
        aria-valuemax={maxCenter}
        aria-valuenow={selectedRow?.center}
        aria-valuetext={selectedRow ? `${freqMHz(selectedRow.center)} MHz` : "no center selected"}
        onClick={(event) => {
          const bounds = event.currentTarget.getBoundingClientRect();
          if (bounds.width > 0) chooseNearest((event.clientX - bounds.left) / bounds.width);
        }}
        onKeyDown={(event) => {
          const current = rows.findIndex((row) => row.center === selected);
          let next: number | null = null;
          if (event.key === "ArrowLeft") next = current <= 0 ? rows.length - 1 : current - 1;
          else if (event.key === "ArrowRight") next = current < 0 ? 0 : current === rows.length - 1 ? 0 : current + 1;
          else if (event.key === "Home") next = 0;
          else if (event.key === "End") next = rows.length - 1;
          if (next !== null) {
            event.preventDefault();
            chooseIndex(next);
          }
        }}
      >
        <svg viewBox={`0 0 ${FREQUENCY_MAP_W} ${FREQUENCY_MAP_H}`} preserveAspectRatio="none" aria-hidden="true" focusable="false">
          <line x1="0" x2={FREQUENCY_MAP_W} y1={FREQUENCY_MAP_BASELINE} y2={FREQUENCY_MAP_BASELINE} className="spectrum-grid" />
          {rows.map((row) => {
            const values = row.latest.power_bins ?? [];
            const hasResult = values.length > 0;
            const nonzero = hasResult ? values.filter((value) => value > 0).length : 0;
            const max = hasResult ? Math.max(...values) : null;
            const missing = !hasResult;
            const zero = hasResult && nonzero === 0;
            const x = xFor(row.center);
            const height = hasResult
              ? Math.max(2, (nonzero / POWER_BIN_COUNT) * FREQUENCY_MAP_BAR_MAX)
              : 6;
            const y = FREQUENCY_MAP_BASELINE - height;
            return (
              <rect
                key={row.center}
                x={x.toFixed(2)}
                y={y.toFixed(2)}
                width={width.toFixed(2)}
                height={height.toFixed(2)}
                className={missing ? "spectrum-frequency-missing" : zero ? "spectrum-frequency-zero" : "spectrum-frequency-bar"}
                fillOpacity={missing ? 1 : zero ? 1 : 0.35 + 0.65 * (nonzero / POWER_BIN_COUNT)}
                data-center={row.center}
                data-nonzero={hasResult ? nonzero : undefined}
                data-max={max ?? undefined}
                data-missing={missing ? "true" : undefined}
                data-selected={selected === row.center ? "true" : undefined}
              >
                <title>{`${freqMHz(row.center)} MHz center · ${missing ? "latest attempt missing" : `${nonzero} nonzero / ${max}`}`}</title>
              </rect>
            );
          })}
          {selectedRow ? (
            <>
              <line
                x1={xFor(selectedRow.center) + width / 2}
                x2={xFor(selectedRow.center) + width / 2}
                y1="20"
                y2={FREQUENCY_MAP_BASELINE + 8}
                className="spectrum-frequency-selected"
              />
              <text
                x={xFor(selectedRow.center) + width / 2}
                y="14"
                textAnchor={selectedRow.center === minCenter ? "start" : selectedRow.center === maxCenter ? "end" : "middle"}
                className="spectrum-frequency-selected-label"
              >{freqMHz(selectedRow.center)} MHz</text>
            </>
          ) : null}
          {ticks.map((row, index) => (
            <text
              key={row.center}
              x={xFor(row.center) + width / 2}
              y="136"
              textAnchor={index === 0 ? "start" : index === ticks.length - 1 ? "end" : "middle"}
              className="spectrum-frequency-tick"
            >{freqMHz(row.center)}</text>
          ))}
        </svg>
      </div>
      <div className="spectrum-power-caption">Bar height = nonzero power bins · hollow = missing · click or arrow keys to select</div>
    </div>
  );
}

function CenterActivity({
  sweeps,
  selected,
  onSelect,
}: {
  sweeps: SpectrumSweep[];
  selected: number | null;
  onSelect: (center: number) => void;
}) {
  const byCenter = new Map<number, SpectrumSweep[]>();
  for (const sweep of sweeps) {
    if (sweep.center_freq_hz === null) continue;
    const rows = byCenter.get(sweep.center_freq_hz) ?? [];
    rows.push(sweep);
    byCenter.set(sweep.center_freq_hz, rows);
  }
  const activity = [...byCenter.entries()].map(([center, rows]) => {
    rows.sort((a, b) => a.seq - b.seq);
    const latest = rows[rows.length - 1];
    const latestResult = [...rows].reverse().find((row) => (row.power_bins?.length ?? 0) > 0) ?? null;
    const values = latestResult?.power_bins ?? [];
    return {
      center,
      latest,
      latestResult,
      nonzero: values.filter((value) => value > 0).length,
      max: values.length > 0 ? Math.max(...values) : null,
    };
  }).sort((a, b) => b.latest.seq - a.latest.seq);
  if (activity.length === 0) return null;
  const shown = activity.slice(0, 12);
  if (selected !== null && !shown.some((row) => row.center === selected)) {
    const selectedRow = activity.find((row) => row.center === selected);
    if (selectedRow && shown.length > 0) shown[shown.length - 1] = selectedRow;
  }
  return (
    <section className="spectrum-center-activity" aria-label="Experimental center activity">
      <CenterFrequencyMap activity={activity} selected={selected} onSelect={onSelect} />
      <div className="spectrum-power-caption">Center activity · latest attempt per center · counts, not dBm</div>
      <div className="table-wrap">
        <table className="data">
          <thead><tr><th>Center</th><th>Last result</th><th className="num">Nonzero / max</th><th>Action</th></tr></thead>
          <tbody>{shown.map(({ center, latest, latestResult, nonzero, max }) => (
            <tr key={center}>
              <td>{freqMHz(center)} MHz</td>
              <td>{latestResult
                ? `sweep ${latestResult.sweep_id}${latest.power_bins?.length ? "" : " · latest failed"}`
                : latest.note ? "latest attempt failed" : "no result"}</td>
              <td className="num">{latestResult ? `${nonzero} / ${max}` : "—"}</td>
              <td><button
                type="button"
                className="btn sm ghost"
                aria-label={`Use center ${freqMHz(center)} MHz`}
                disabled={selected === center}
                onClick={() => onSelect(center)}
              >{selected === center ? "selected" : "use"}</button></td>
            </tr>
          ))}</tbody>
        </table>
      </div>
      {activity.length > shown.length
        ? <div className="spectrum-power-caption">Showing the {shown.length} most recent of {activity.length} centers.</div>
        : null}
    </section>
  );
}

function PowerHistogram({ sweep }: { sweep: SpectrumSweep }) {
  const values = sweep.power_bins ?? [];
  const max = Math.max(1, ...values);
  const center = sweep.center_freq_hz === null ? "" : ` at ${freqMHz(sweep.center_freq_hz)} MHz`;
  return (
    <div className="spectrum-power" role="img" aria-label={`Experimental ${POWER_BIN_COUNT}-bin power histogram${center}`}>
      <svg viewBox="0 0 660 180" preserveAspectRatio="none">
        <title>{`Power-bin counts${center}, not frequency and not calibrated dBm`}</title>
        {values.map((v, i) => {
          const h = v === 0 ? 2 : Math.max(2, (v / max) * 160);
          return (
            <rect
              key={i}
              x={i * 20}
              y={170 - h}
              width="16"
              height={h}
              className={v === 0 ? "spectrum-power-zero" : "spectrum-power-bar"}
              data-bin={i}
              data-value={v}
            >
              <title>{`bin ${i}: ${v} samples`}</title>
            </rect>
          );
        })}
      </svg>
      <div className="spectrum-power-caption">{center ? `${center} · ` : ""}{POWER_BIN_COUNT} power bins · counts, not dBm</div>
      <div className="spectrum-x spectrum-power-axis" aria-hidden="true">
        <span>bin 0</span><span>bin 8</span><span>bin 16</span><span>bin 24</span><span>bin 32</span>
      </div>
    </div>
  );
}

export function SpectrumAnalyzer({ api, radioLink }: { api: SpectrumApi; radioLink?: RadioLink }) {
  const { view, status, error, pending, partialSweeps } = api;
  const [method, setMethod] = useState<SpectrumMethod>("rssi");
  const [center, setCenter] = useState<number | null>(null);
  const [defaultCenter, setDefaultCenter] = useState<number | null>(null);
  const methodTouched = useRef(false);
  useEffect(() => {
    if (methodTouched.current) return;
    const configured = view?.plan.method;
    if (configured === "cad" || configured === "spectral-scan") setMethod(configured);
    else if (configured === "rssi" || configured === "both") setMethod("rssi");
  }, [view?.plan.method]);

  const sweeps = useMemo(
    () => (view?.sweeps ?? []).filter((s) => s.method === method && !s.partial),
    [view?.sweeps, method],
  );
  const centers = useMemo(
    () => Array.from(new Set(sweeps.map((s) => s.center_freq_hz).filter((f): f is number => f !== null)))
      .sort((a, b) => a - b),
    [sweeps],
  );
  const latestMeasuredCenter = useMemo(() => {
    for (let i = sweeps.length - 1; i >= 0; i--) {
      const sweep = sweeps[i];
      if (sweep.center_freq_hz !== null && (sweep.power_bins?.length ?? 0) > 0) {
        return sweep.center_freq_hz;
      }
    }
    return null;
  }, [sweeps]);
  useEffect(() => {
    if (defaultCenter === null && latestMeasuredCenter !== null) {
      setDefaultCenter(latestMeasuredCenter);
    }
  }, [defaultCenter, latestMeasuredCenter]);
  const activeDefault = defaultCenter ?? latestMeasuredCenter;
  const activeCenter = center !== null && centers.includes(center)
    ? center
    : activeDefault !== null && centers.includes(activeDefault)
      ? activeDefault
      : centers[0] ?? null;
  const waterfallSweeps = useMemo(() => {
    const rows = [...sweeps, ...partialSweeps.filter((partial) => partial.method === method)];
    if (method !== "spectral-scan" || activeCenter === null) return rows;
    return rows.filter((sweep) => sweep.center_freq_hz === activeCenter);
  }, [sweeps, partialSweeps, method, activeCenter]);
  const current = view?.current?.method === method ? view.current : undefined;
  const latest = method === "spectral-scan"
    ? sweeps.filter((s) => s.center_freq_hz === activeCenter).at(-1)
    : current ?? sweeps[sweeps.length - 1];
  const partial = latest?.partial === true;
  const updatedDetail = latest
    ? partial
      ? `partial ${latest.bins.length}${latest.expected_bins ? `/${latest.expected_bins}` : ""} · sweep ${latest.sweep_id}`
      : `sweep ${latest.sweep_id} · seq ${latest.seq}`
    : "waiting for first sweep";
  const configuredMethod = view?.plan.method;
  const analyzerActive = view?.active === true && view.mode === "spectrum";
  const activeMethods = analyzerActive
    ? [configuredMethod, view.current?.method].filter((value): value is string => Boolean(value))
    : [];
  const modeRunning = method === "spectral-scan"
    ? activeMethods.includes("spectral-scan")
    : method === "rssi"
      ? activeMethods.includes("rssi") || activeMethods.includes("both")
      : activeMethods.includes("cad") || activeMethods.includes("both");
  const startLabel = method === "spectral-scan"
    ? "Start power histogram (experimental)"
    : method === "cad" ? "Start CAD sweep" : `Start ${methodName(method)}`;
  const runningLabel = method === "spectral-scan"
    ? "Power histogram (experimental) · running"
    : method === "cad" ? "CAD sweep running" : `${methodName(method)} running`;
  const levels = latest ? validLevels(latest.bins) : [];
  const peak = latest?.bins
    .filter((b) => b.rssi_dbm !== null)
    .reduce<SpectrumBin | null>((best, b) => {
      if (!best || (b.rssi_dbm ?? -999) > (best.rssi_dbm ?? -999)) return b;
      return best;
    }, null) ?? null;
  const floor = levels.length ? [...levels].sort((a, b) => a - b)[Math.floor(levels.length / 2)] : null;
  const detected = latest?.bins.filter((b) => b.detected === true).length ?? 0;
  const measured = latest?.bins.filter((b) => b.samples > 0).length ?? 0;
  const linkLost = radioLink?.state === "lost";
  const stale = linkLost || (status !== "live" && latest !== undefined);
  const top = latest?.bins
    .filter((b) => b.rssi_dbm !== null)
    .sort((a, b) => (b.rssi_dbm ?? 0) - (a.rssi_dbm ?? 0))
    .slice(0, 5) ?? [];

  return (
    <section className="spectrum-card card pad" aria-labelledby="spectrum-title">
      <div className="section-title">
        <h2 id="spectrum-title">Spectrum analyzer</h2>
        <span className="hist-label">live sequential RX sweeps</span>
        <span className="rule" />
        {view?.active ? (
          <div className="spectrum-actions">
            <button
              type="button"
              className="btn sm"
              disabled={pending !== null || status === "offline"}
              onClick={() => void api.stop()}
            >
              {pending === "stop" ? "Stopping…" : "Stop analyzer"}
            </button>
          </div>
        ) : null}
      </div>
      <div className="spectrum-toolbar">
        <div className="window-pick" role="group" aria-label="spectrum result view">
          {(["rssi", "cad", "spectral-scan"] as const).map((m) => (
            <button
              key={m}
              type="button"
              className={`btn sm ghost${method === m ? " on" : ""}`}
              aria-pressed={method === m}
              title={m === "spectral-scan" ? "View the experimental power histogram" : "View this measurement"}
              onClick={() => {
                methodTouched.current = true;
                setMethod(m);
              }}
            >
              {methodName(m)}
            </button>
          ))}
        </div>
        {method === "spectral-scan" && centers.length > 0 ? (
          <label className="spectrum-center">
            <span>Center</span>
            <select
              aria-label="Experimental center frequency"
              value={activeCenter ?? ""}
              onChange={(event) => setCenter(Number(event.target.value))}
            >
              {centers.map((frequency) => (
                <option key={frequency} value={frequency}>{freqMHz(frequency)} MHz</option>
              ))}
            </select>
          </label>
        ) : null}
        <span className={`spectrum-status ${status}${stale ? " stale" : ""}`}>
          <b>{pending ? "switching" : linkLost ? "radio lost" : status}</b> · {pending ? (pending === "experimental" ? "starting power histogram (experimental)" : pending === "start" ? "starting analyzer" : "resuming previous mode") : linkLost ? "showing the last sweep" : stale ? "stale · stream offline" : view?.active ? "analyzing" : "idle"}
        </span>
      </div>
      <div className="spectrum-mode-actions">
        <button
          type="button"
          className="btn sm primary"
          disabled={pending !== null || status === "offline" || modeRunning}
          onClick={() => method === "spectral-scan" ? void api.tryExperimental() : void api.start(method)}
        >
          {pending === "experimental"
            ? "Starting power histogram (experimental)…"
            : pending === "start"
              ? "Starting…"
              : modeRunning ? runningLabel : startLabel}
        </button>
      </div>
      <details className="inline-help spectrum-help">
        <summary>About this scan</summary>
        <div className="n spectrum-help-body">
          <p>RSSI sweep measures signal level; CAD activity measures LoRa detections.</p>
          <p>Power histogram (experimental) uses a research patch and returns 33 power-bin counts per center. Bins are not frequencies or calibrated dBm.</p>
        </div>
      </details>
      {method === "spectral-scan" ? (
        <p className="spectrum-experimental-note">
          Research-only RX sweep; power-bin counts, not frequency or dBm.
        </p>
      ) : null}
      {error ? <div className="notice spectrum-error" role="status">{error}</div> : null}
      <div className="spectrum-stats">
        <div><span>Peak</span><b>{peak ? dbm(peak.rssi_dbm) : "—"}</b><small>{peak ? `${freqMHz(peak.freq_hz)} MHz` : "not measured"}</small></div>
        <div><span>Floor</span><b>{dbm(floor)}</b><small>median of valid bins</small></div>
        <div><span>CAD hits</span><b>{method === "cad" ? detected : "—"}</b><small>{method === "cad" ? `${measured} measured bins` : "RSSI view"}</small></div>
        <div><span>Updated</span><b>{timeOf(latest)}</b><small>{updatedDetail}</small></div>
      </div>
      {method === "spectral-scan" ? (
        latest?.power_bins?.length ? <PowerHistogram sweep={latest} /> : (
          <div className="chart-empty">
            {latest ? "The latest experimental sweep has no power-bin result." : `No completed experimental sweep yet${activeCenter !== null ? ` at ${freqMHz(activeCenter)} MHz` : ""}.`}
          </div>
        )
      ) : (
        <>
          {latest || view ? <Trace sweep={latest} plan={view?.plan} method={method} /> : <div className="chart-empty">Reading analyzer plan…</div>}
          {!latest && view ? <div className="chart-empty">No completed {methodName(method).toLowerCase()} yet. Use {startLabel} or wait for the current run.</div> : null}
        </>
      )}
      {method === "spectral-scan" && sweeps.some((sweep) => sweep.center_freq_hz !== null)
        ? <CenterActivity sweeps={sweeps} selected={activeCenter} onSelect={setCenter} />
        : null}
      {method === "spectral-scan"
        ? waterfallSweeps.some((sweep) => (sweep.power_bins?.length ?? 0) > 0)
          ? <PowerWaterfall sweeps={waterfallSweeps} center={activeCenter} />
          : null
        : waterfallSweeps.length > 0 ? <Waterfall sweeps={waterfallSweeps} plan={view?.plan} /> : null}
      <div className="spectrum-foot">
        <span>{view?.note}</span>
        {partial ? <span className="spectrum-warning">Partial sweep — unmeasured frequencies are not drawn.</span> : null}
        {linkLost ? <span className="spectrum-warning">Radio link lost{ radioLink?.last_error ? ` — ${radioLink.last_error}` : "" }; {latest ? "showing the last sweep" : "no new sweep can be measured"}.</span> : stale ? <span className="spectrum-warning">Showing the last sweep; live updates are offline.</span> : null}
        {latest?.note && (method !== "spectral-scan" || latest.note !== EXPERIMENTAL_NOTE) ? <span className="spectrum-warning">{latest.note}</span> : null}
      </div>
      {top.length > 0 ? (
        <details className="spectrum-peaks">
          <summary>Peak frequencies</summary>
          <div className="table-wrap"><table className="data"><thead><tr><th>Frequency</th><th className="num">RSSI</th><th className="num">Samples</th></tr></thead><tbody>
            {top.map((b) => <tr key={b.freq_hz}><td className="mono">{freqMHz(b.freq_hz)} MHz</td><td className="num">{dbm(b.rssi_dbm)}</td><td className="num">{b.samples}{b.rejected ? ` · ${b.rejected} rejected` : ""}</td></tr>)}
          </tbody></table></div>
        </details>
      ) : null}
    </section>
  );
}
