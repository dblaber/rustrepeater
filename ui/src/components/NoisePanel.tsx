/**
 * Channel condition: the noise floor, the cadence and the channel utilization of
 * each slot, as the scan loop measured them.
 *
 * Two surfaces share this module, and they answer different questions:
 *
 * - [`NoisePanel`] is the `/metrics` section — the full read, one compact block
 *   per slot. The rule it is written under: **numbers and terms, sentences only
 *   inside a disclosure.** Every caveat the daemon sent is printed verbatim
 *   (they are part of the data), but under a closed `<details>` per block, so
 *   the wall of prose this section used to open with is one click away instead
 *   of the default view. A value the daemon did not measure prints an em dash
 *   with a short qualifier in its `title` — never 0, never a invented bar.
 * - [`NoiseBrief`] is the overview's table: one row per slot, the same numbers
 *   in columns, and a button to the full panel.
 */
import { Activity, AlertTriangle, ArrowRight, Gauge, Timer } from "lucide-react";
import {
  type CadenceRow,
  type ConditionSlot,
  type ConditionView,
  type NoiseRow,
  type UsageRow,
} from "../api";
import { useRoute } from "../router";
import { clock, formatNumber, freqMHz, ms, period, protocolLabel, relative, utilPct } from "../format";
import "../styles/noise.css";

/** The grid `server::dbm_hist` builds: 16 buckets, 4 dB wide, from −124 dBm.
 * Same grid as the packet-RSSI histogram, so both fit on one axis. */
const HIST_FLOOR = -124;
const HIST_DB = 4;
const HIST_SPAN = 64; // 16 buckets × 4 dB

/** What a floor *is*, in the daemon's terms, per the `source` it named. An
 * unknown source is printed with its caveats and characterised as unknown —
 * guessing here would put words in the daemon's mouth. */
const SOURCES: Record<string, { label: string; tone: string; qualifier: string }> = {
  rssi_inst: {
    label: "instantaneous RSSI",
    tone: "teal",
    qualifier: "median instantaneous RSSI readings while receiving, with no frame pending",
  },
  heard_frames: {
    label: "estimated from received packets",
    tone: "amber",
    qualifier:
      "10th percentile of received-packet RSSI — an upper bound on the noise floor, not an idle measurement",
  },
  unavailable: {
    label: "no measurement",
    tone: "red",
    qualifier: "nothing was measured for this slot in the window — the daemon's caveats say why",
  },
};

const UNKNOWN_SOURCE = {
  label: "unknown measurement source",
  tone: "dim",
  qualifier: "an unknown measurement source — value and caveats printed without guessing",
};

const isNum = (v: number | undefined | null): v is number =>
  v !== undefined && v !== null;

/** One dBm bucket strip with the axis marked. Empty buckets get `.no`, never the
 * global `.empty` block. */
function FloorHist({ row, thermal }: { row: NoiseRow; thermal: boolean }) {
  const max = Math.max(1, ...row.hist.map((b) => b.n));
  const total = row.hist.reduce((a, b) => a + b.n, 0);
  const pct = (dbm: number) => ((dbm - HIST_FLOOR) / HIST_SPAN) * 100;
  const thermalIn =
    thermal && row.thermal_floor_dbm >= HIST_FLOOR && row.thermal_floor_dbm < HIST_FLOOR + HIST_SPAN;
  const floorIn = isNum(row.floor_dbm) && row.floor_dbm >= HIST_FLOOR && row.floor_dbm < HIST_FLOOR + HIST_SPAN;
  return (
    <div className="noise-hist-wrap">
      <div
        className="noise-hist"
        role="img"
        aria-label={`Noise floor histogram, ${row.hist.length} bins of ${HIST_DB} dB from ${HIST_FLOOR} dBm, ${formatNumber(
          total,
        )} samples.`}
      >
        {row.hist.map((b) => (
          <div
            key={b.dbm}
            className={`noise-b${b.n === 0 ? " no" : ""}`}
            style={{ height: `${b.n === 0 ? 6 : Math.max(8, (b.n / max) * 100)}%` }}
            title={`${b.dbm} to ${b.dbm + HIST_DB} dBm: ${formatNumber(b.n)} sample${b.n === 1 ? "" : "s"}`}
          />
        ))}
        {thermalIn ? (
          <span
            className="noise-tick"
            style={{ left: `${Math.min(100, Math.max(0, pct(row.thermal_floor_dbm)))}%` }}
            title={`thermal floor ${row.thermal_floor_dbm.toFixed(1)} dBm — arithmetic, not a measurement`}
          />
        ) : null}
        {floorIn ? (
          <span
            className="noise-tick floor"
            style={{ left: `${pct(row.floor_dbm as number)}%` }}
            title={`noise floor ${row.floor_dbm} dBm`}
          />
        ) : null}
      </div>
      <div className="noise-axis">
        <span>{row.hist.length > 0 ? row.hist[0].dbm : HIST_FLOOR}</span>
        <span>dBm</span>
        <span>{row.hist.length > 0 ? row.hist[row.hist.length - 1].dbm + HIST_DB : HIST_FLOOR + HIST_SPAN}</span>
      </div>
      <p className="noise-legend">
        4 dB bins (packet-RSSI grid) · ▏thermal {thermal ? `${row.thermal_floor_dbm.toFixed(1)} dBm` : "n/a"}
        {floorIn ? ` · ▏noise floor ${row.floor_dbm} dBm` : ""}
      </p>
    </div>
  );
}

/** A `dl` row: term, value, and the qualifier in the `title` — the sentence
 * lives on hover, not on the page. */
function Term({ k, v, title, na }: { k: string; v: string; title?: string; na?: boolean }) {
  return (
    <div className="noise-line" title={title}>
      <dt>{k}</dt>
      <dd className={na ? "noise-na" : "mono"}>{v}</dd>
    </div>
  );
}

/** Caveats, verbatim, attached to the block they qualify — collapsed by
 * default, because they are the daemon's sentences and the numbers are the
 * answer. */
function Caveats({ whose, items }: { whose: string; items: string[] }) {
  if (items.length === 0) return null;
  return (
    <details className="noise-caveats">
      <summary>{items.length} caveat{items.length === 1 ? "" : "s"} — {whose}</summary>
      {items.map((c, i) => (
        <p className="noise-caveat" key={i}>
          {c}
        </p>
      ))}
    </details>
  );
}

/** A block's readout: the big number, the short term that names it, and the
 * source badge. */
function Readout({ value, term, badge }: { value: string; term: string; badge?: React.ReactNode }) {
  return (
    <div className="noise-readout">
      <span className={`noise-big${value.endsWith("—") ? " unset" : ""}`}>{value}</span>
      <span className="noise-sub">
        {term}
        {badge}
      </span>
    </div>
  );
}

function NoiseBlock({ row, now }: { row: NoiseRow; now: number }) {
  const src = SOURCES[row.source] ?? UNKNOWN_SOURCE;
  // `thermal_floor_dbm` is `round1(-174 + 10·log10(bw))`, and the function
  // returns 0.0 when it is handed no bandwidth at all. 0 dBm is not a thermal
  // floor — it is a room-temperature heater — so a zero here is the sentinel and
  // is printed as one rather than as a level on the axis or a margin.
  const thermal = row.thermal_floor_dbm !== 0;
  const hasFloor = isNum(row.floor_dbm);
  const hasNow = isNum(row.now_dbm);
  const hasRange = isNum(row.min_dbm) && isNum(row.max_dbm);
  const samples = formatNumber(row.samples);
  const lastAt = isNum(row.last_sample_epoch) ? relative(row.last_sample_epoch, now) : null;
  return (
    <div className="noise-block">
      <div className="noise-block-head">
        <Gauge size={13} aria-hidden="true" />
        <h3>Noise floor</h3>
        <span className={`badge ${src.tone}`} title={src.qualifier}>
          {src.label}
        </span>
      </div>

      <Readout
        value={hasFloor ? `${row.floor_dbm} dBm` : "—"}
        term={src.label === "no measurement" ? "no measurement in window" : "median noise floor"}
      />

      <dl className="noise-lines">
        <Term
          k="latest"
          v={hasNow ? `${row.now_dbm} dBm${lastAt ? ` · ${lastAt}` : ""}` : "—"}
          na={!hasNow}
          title={
            hasNow
              ? "the most recent plausible level read, with when it was taken"
              : row.source === "heard_frames"
                ? "a distribution has no instant — only the frames that arrived do"
                : "no plausible level read recorded in the window"
          }
        />
        <Term
          k="range"
          v={hasRange ? `${row.min_dbm} … ${row.max_dbm} dBm` : "—"}
          na={!hasRange}
          title={hasRange ? "min … max of the samples in the window" : "no samples of this kind in the window"}
        />
        <Term
          k="samples"
          v={`${samples}${lastAt ? ` · ${lastAt}` : ""}`}
          title={
            row.source === "heard_frames"
              ? "packets this slot heard in the window"
              : row.source === "rssi_inst"
                ? "instantaneous RSSI readings inside the window"
                : "samples of the kind this block would use"
          }
        />
        <Term
          k="thermal floor"
          v={thermal ? `${row.thermal_floor_dbm.toFixed(1)} dBm` : "—"}
          na={!thermal}
          title={thermal ? "arithmetic for this slot's bandwidth — not a measurement" : "the answer carries no bandwidth for this slot"}
        />
        <Term
          k="above thermal"
          v={isNum(row.margin_db) && thermal ? `${row.margin_db.toFixed(1)} dB` : "—"}
          na={!(isNum(row.margin_db) && thermal)}
          title={
            isNum(row.margin_db) && thermal
              ? "noise floor − thermal floor: an upper bound on the radio and environment contribution"
              : thermal
                ? "no measured noise floor to subtract the thermal floor from"
                : "no thermal floor to subtract"
          }
        />
      </dl>

      <FloorHist row={row} thermal={thermal} />
      <Caveats whose="noise floor" items={row.caveats} />
    </div>
  );
}

function CadenceBlock({ row }: { row: CadenceRow }) {
  const gaps = row.gap_hist.reduce((a, b) => a + b.n, 0);
  const max = Math.max(1, ...row.gap_hist.map((b) => b.n));
  const none = gaps === 0;
  const noWhy = row.frames < 2 ? "fewer than two packets in window" : "packets heard, but no gap history";
  return (
    <div className="noise-block">
      <div className="noise-block-head">
        <Timer size={13} aria-hidden="true" />
        <h3>Frame gaps</h3>
        <span className="badge dim" title="every radio event this slot heard, including CRC/header failures">
          {formatNumber(row.frames)} heard
        </span>
      </div>

      <Readout
        value={isNum(row.median_gap_ms) ? ms(row.median_gap_ms) : "—"}
        term="median time between packets"
      />

      <dl className="noise-lines">
        <Term
          k="last"
          v={isNum(row.last_gap_ms) ? ms(row.last_gap_ms) : noWhy}
          na={!isNum(row.last_gap_ms)}
          title={isNum(row.last_gap_ms) ? "time before the most recent packet" : noWhy}
        />
        <Term
          k="mean"
          v={isNum(row.mean_gap_ms) ? ms(row.mean_gap_ms) : "—"}
          na={!isNum(row.mean_gap_ms)}
        />
        <Term
          k="max"
          v={isNum(row.max_gap_ms) ? ms(row.max_gap_ms) : "—"}
          na={!isNum(row.max_gap_ms)}
        />
        <Term k="gaps" v={formatNumber(gaps)} title="time intervals inside the window, counted into the bins below" />
      </dl>

      <div className="noise-gaps" role="img" aria-label={`Frame gap distribution, ${formatNumber(gaps)} intervals over ${row.gap_hist.length} bins.`}>
        {row.gap_hist.map((b) => (
          <div className={`noise-gap${b.n === 0 ? " no" : ""}`} key={b.bucket} title={`${b.bucket}: ${formatNumber(b.n)}`}>
            <span className="noise-gap-label">{b.bucket}</span>
            <span className="noise-gap-track">
              <span className="noise-gap-fill" style={{ width: `${(b.n / max) * 100}%` }} />
            </span>
            <span className="noise-gap-n">{formatNumber(b.n)}</span>
          </div>
        ))}
      </div>
      {none ? <p className="noise-na">no gaps measured — fewer than two packets or no gap history</p> : null}
      <Caveats whose="frame gaps" items={row.caveats} />
    </div>
  );
}

/** Why a utilization figure is (or is not) a floor, in the shape the daemon
 * answered. `null` is unmeasured, not a complete window. A measured CAD row is
 * a floor; a dwell row is one only beyond the daemon's edge tolerance. */
function utilWhy(cad: boolean, lower: boolean | null | undefined): string {
  if (lower === undefined) return "heard + TX airtime over the window; floor status unknown";
  if (lower === null) return "heard + TX airtime over the window; unmeasured";
  if (cad) return "heard + TX airtime over the window; a floor, because CAD samples the air";
  return lower
    ? "heard + TX airtime over the window; a floor — the plan did not hold it"
    : "heard + TX airtime over the window; no floor marker after the edge tolerance";
}

function UsageBlock({ row, scanMode }: { row: UsageRow; scanMode: string }) {
  const probeBasis = row.basis === "cad";
  const cadMode = scanMode === "cad";
  // The utilization is the same arithmetic under both bases now (airtime over the
  // window, as Meshtastic reports it); what the basis still decides is whether the
  // probe counters exist at all, so the badge names that, not the formula. The
  // scan mode, not that fallback basis, decides the floor explanation.
  const basisLabel = probeBasis ? "CAD probes too" : "airtime only";
  const basisTone = probeBasis ? "teal" : row.basis === "heard_frames" ? "amber" : "dim";
  const basisWhy = utilWhy(cadMode, row.lower_bound);
  const util = row.channel_util_pct;
  const tx = isNum(row.tx_ms) ? ms(row.tx_ms) : "—";
  return (
    <div className="noise-block">
      <div className="noise-block-head">
        <Activity size={13} aria-hidden="true" />
        <h3>Channel utilization</h3>
        <span className={`badge ${basisTone}`} title={basisWhy}>
          {basisLabel}
        </span>
      </div>

      <Readout value={utilPct(util, row.lower_bound)} term="window occupied" />

      <dl className="noise-lines">
        <Term
          k="RX airtime"
          v={ms(row.occupied_ms)}
          title="transmit time of packets that completed in this slot's receive window"
        />
        <Term
          k="TX airtime"
          v={isNum(row.tx_util_pct) ? `${tx} · ${row.tx_util_pct.toFixed(1)} %` : tx}
          na={!isNum(row.tx_ms)}
          title="this radio's own transmissions on this slot, and their share of the window (Meshtastic's airUtilTX over the requested window)"
        />
        <Term
          k="RX busy"
          v={isNum(row.busy_pct) ? `${row.busy_pct.toFixed(1)} %` : "—"}
          na={!isNum(row.busy_pct)}
          title="busy share of the time this slot was actually receiving — a lower bound under a dwell scan"
        />
        <Term
          k="listening time"
          v={ms(row.listened_ms)}
          title="time this slot was receiving or being probed"
        />
        <Term
          k="CAD probes"
          v={
            isNum(row.cad_probes)
              ? `${isNum(row.cad_busy) ? formatNumber(row.cad_busy) : "—"} busy / ${formatNumber(row.cad_probes)}`
              : scanMode === "cad"
                ? "— (none counted)"
                : "— (dwell scan)"
          }
          na={!isNum(row.cad_probes)}
          title={
            isNum(row.cad_probes)
              ? "CAD probes on this slot in the window"
              : scanMode === "cad"
                ? "this plan CAD-probes, but no probe was counted for this slot in the window"
                : "a dwell scan issues no CAD probes"
          }
        />
      </dl>
      {/* The false-alarm accounting: three numbers in columns, each with its
          qualifier on hover and the denominator rule in the legend under them.
          A late CAD is no verdict and a false hit is not the noise floor, so
          the three never share a column with the probe fractions above. Only
          a daemon that grades probes sends them; an older one hides the group. */}
      {probeBasis && (isNum(row.cad_false_hits) || isNum(row.cad_false_pre) || isNum(row.cad_late)) ? (
        <div className="noise-false">
          <div className="noise-false-cols" role="group" aria-label="CAD false-alarm accounting">
            <span
              className="noise-false-c"
              title="CAD detections whose probe window closed with no header — a false detection is neither a packet nor the noise floor"
            >
              <b className={isNum(row.cad_false_hits) ? undefined : "na"}>
                {isNum(row.cad_false_hits) ? formatNumber(row.cad_false_hits) : "—"}
              </b>
              false detections
            </span>
            <span
              className="noise-false-c"
              title="false hits whose PREAMBLE_DETECTED bit was latched — noise that stopped the chip's RX timer without becoming a header"
            >
              <b className={isNum(row.cad_false_pre) ? undefined : "na"}>
                {isNum(row.cad_false_pre) ? formatNumber(row.cad_false_pre) : "—"}
              </b>
              preamble only
            </span>
            <span
              className="noise-false-c"
              title="CAD commands that produced no CAD_DONE within the visit's budget — not probes, and no verdict about the slot"
            >
              <b className={isNum(row.cad_late) ? undefined : "na"}>
                {isNum(row.cad_late) ? formatNumber(row.cad_late) : "—"}
              </b>
              incomplete CAD
            </span>
          </div>
          <p className="noise-legend">
            Of the probes that completed
            {isNum(row.false_pct) ? ` · ${row.false_pct.toFixed(1)} % false detections` : ""} · an incomplete CAD is no
            verdict
          </p>
        </div>
      ) : null}
      <Caveats whose="channel utilization" items={row.caveats} />
    </div>
  );
}

function SlotBlock({ row, view }: { row: ConditionSlot; view: ConditionView }) {
  return (
    <div className="noise-slot">
      <div className="noise-slot-head">
        <span className="noise-slot-name">{row.slot}</span>
        <span className="badge dim">{protocolLabel(row.protocol)}</span>
        <span className="badge mono">{freqMHz(row.freq_hz)} MHz</span>
        <span className="hist-label">last {period(view.window_s)}</span>
      </div>
      <div className="noise-cols">
        <NoiseBlock row={row.noise} now={view.now} />
        <CadenceBlock row={row.cadence} />
        <UsageBlock row={row.usage} scanMode={view.scan_mode} />
      </div>
    </div>
  );
}



export interface NoisePanelProps {
  /** The answer from `GET /api/noise`, or `null` when there is not one yet. */
  data: ConditionView | null;
  loading: boolean;
  error: string | null;
  /** The window the page asked for, so a clamped answer can say so. */
  askedS?: number;
}

export function NoisePanel({ data, loading, error, askedS }: NoisePanelProps) {
  if (!data) {
    if (error) {
      return (
        <div className="notice err" role="status">
          <AlertTriangle size={16} aria-hidden="true" />
          <div>
            <b>Channel conditions read failed.</b>
            <p className="n">
              {error} — a daemon older than this page has no <code>/api/noise</code>.
            </p>
          </div>
        </div>
      );
    }
    if (loading) return <div className="empty">Reading channel conditions…</div>;
    return null;
  }

  // The daemon clamps a request wider than its rings rather than refusing it, so
  // the page prints the width it *got* and says when the two differ.
  const clamped = askedS !== undefined && data.window_s !== askedS ? askedS : null;
  return (
    <div className="card pad noise-panel">
      {/* No heading of its own: the page that hosts it owns the section title and
          the window control, and a card that repeated both left the operator with
          two identical headings stacked a few pixels apart. */}
      <div className="chips">
        <span className="chip">
          window <b>{period(data.window_s)}</b>
        </span>
        <span className="chip">
          scan <b>{data.scan_mode === "cad" ? "CAD" : "time-sliced RX"}</b>
        </span>
        <span className="chip">
          updated <b>{clock(data.now)}</b>
        </span>
        <span className="chip">
          slots <b>{formatNumber(data.slots.length)}</b>
        </span>
      </div>

      <details className="inline-help noise-about">
        <summary>About these numbers</summary>
        <p className="n">
          Noise floor = instantaneous RSSI while receiving, with no frame pending — not packet RSSI; both use dBm.
        </p>
        <p className="n">
          Frame gaps include CRC/header failures; channel use = heard-frame airtime + TX airtime over
          the window, with CAD probes reported separately as busy_pct.
        </p>
      </details>

      {clamped !== null ? (
        <div className="notice warn">
          <AlertTriangle size={16} aria-hidden="true" />
          <span>
            Asked {period(clamped)}, daemon answered <b>{period(data.window_s)}</b> (history limit)
            — every number below covers {period(data.window_s)}.
          </span>
        </div>
      ) : null}

      {error ? (
        <div className="notice warn">
          <AlertTriangle size={16} aria-hidden="true" />
          <span>Last read failed ({error}) — below is the previous answer.</span>
        </div>
      ) : null}
      {data.slots.length === 0 ? (
        <div className="empty">
          <div className="big">
            <Gauge size={22} />
          </div>
          <b>No receive slots to measure</b>
          <p className="n">A receive plan with no slots has nothing to measure.</p>
        </div>
      ) : (
        data.slots.map((row) => <SlotBlock key={`${row.protocol}-${row.slot}`} row={row} view={data} />)
      )}
    </div>
  );
}

export interface NoiseBriefProps {
  data: ConditionView | null;
  loading: boolean;
  error: string | null;
}

/**
 * The overview's compact floor-and-cadence lines: one line per slot, each naming
 * the kind of number it is showing, and a button to the full panel. It carries no
 * control and no chart, because the window it describes is the daemon's, not the
 * page's — and a number you cannot interrogate is the one you should be able to
 * navigate to.
 */
export function NoiseBrief({ data, loading, error }: NoiseBriefProps) {
  const { navigate } = useRoute();
  return (
    <div className="noise-brief">
      <div className="noise-brief-head">
        <span className="hist-label">Noise floor · frame gaps · channel use</span>
        <span className="hist-label nbh-window">
          {data ? `${period(data.window_s)} · ${data.scan_mode === "cad" ? "CAD" : "time-sliced RX"}` : loading ? "reading…" : "no answer"}
        </span>
        <button type="button" className="btn sm ghost noise-see" onClick={() => navigate("/metrics")}>
          See more
          <ArrowRight size={12} />
        </button>
      </div>

      {error && !data ? (
        <p className="n">
          <AlertTriangle size={12} aria-hidden="true" /> The channel-conditions read failed ({error}
          ): a daemon older than this page has no <code>/api/noise</code>.
        </p>
      ) : !data ? (
        <p className="n">{loading ? "Reading channel conditions…" : "No channel-conditions answer yet."}</p>
      ) : data.slots.length === 0 ? (
        <p className="n">The run reports no receive slots, so there is nothing being measured.</p>
      ) : (
        <table className="nb-table">
          <thead>
            <tr>
              <th scope="col">Slot</th>
              <th scope="col">Noise floor</th>
              <th scope="col">Frame gap</th>
              <th scope="col">Packets</th>
              <th scope="col">Channel util</th>
              <th scope="col">Noise distribution</th>
            </tr>
          </thead>
          <tbody>
            {data.slots.map((row) => {
              const src = SOURCES[row.noise.source] ?? UNKNOWN_SOURCE;
              const utilKnown = isNum(row.usage.channel_util_pct);
              const utilHint = utilWhy(data.scan_mode === "cad", row.usage.lower_bound);
              const histMax = Math.max(1, ...row.noise.hist.map((b) => b.n));
              const histTotal = row.noise.hist.reduce((a, b) => a + b.n, 0);
              return (
                <tr key={`${row.protocol}-${row.slot}`}>
                  <th scope="row">
                    <span className="nb-slot">{row.slot}</span>
                    <span className={`badge ${src.tone} nb-src`} title={src.qualifier}>{src.label}</span>
                  </th>
                  <td className={isNum(row.noise.floor_dbm) ? "" : "na"}>
                    {isNum(row.noise.floor_dbm) ? `${row.noise.floor_dbm} dBm` : "—"}
                  </td>
                  <td className={isNum(row.cadence.median_gap_ms) ? "" : "na"}>
                    {isNum(row.cadence.median_gap_ms) ? ms(row.cadence.median_gap_ms) : "—"}
                  </td>
                  <td>{formatNumber(row.cadence.frames)}</td>
                  <td className={utilKnown ? "" : "na"} title={utilHint}>
                    {utilPct(row.usage.channel_util_pct, row.usage.lower_bound)}
                    <span className="nb-use-k"> RX+TX</span>
                  </td>
                  <td>
                    {histTotal > 0 ? (
                      <span
                        className="noise-brief-spark"
                        role="img"
                        aria-label={`Noise floor distribution for ${row.slot}, ${formatNumber(histTotal)} samples across ${row.noise.hist.length} bins of ${HIST_DB} dB`}
                        title={`Noise floor histogram — ${formatNumber(histTotal)} samples, ${row.noise.hist[0].dbm} to ${row.noise.hist[row.noise.hist.length - 1].dbm + HIST_DB} dBm`}
                      >
                        {row.noise.hist.map((b) => (
                          <span
                            key={b.dbm}
                            aria-hidden="true"
                            className={`noise-spark-b${b.n === 0 ? " no" : ""}`}
                            style={{ height: `max(3px, ${(b.n / histMax) * 100}%)` }}
                          />
                        ))}
                      </span>
                    ) : (
                      <span className="nb-none">no samples</span>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </div>
  );
}