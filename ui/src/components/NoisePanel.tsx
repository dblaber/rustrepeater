/**
 * Channel condition: the noise floor, the cadence and the channel usage of each
 * scanned air, from `GET /api/noise?window_s=`.
 *
 * `/api/status`'s `signal` block answers *how loud were the frames*. This answers
 * *how loud is the air*, which is a different question and needs its own surface:
 * the floor is a `GetRssiInst` read taken while a slot sat in RX with no frame
 * pending, the cadence is a distribution of what actually arrived, and the usage
 * is a ratio whose denominator is our own listening time. Three measurements,
 * three kinds of caveat — which is why the payload carries a `source`/`basis` and
 * a `caveats` list per block and this page prints all of them instead of
 * summarising them away.
 *
 * The rule the whole component is built around: **a value the daemon did not
 * measure renders as "not measured" with the daemon's own reason, never as 0 and
 * never as a zero-length bar.** A floor of `0 dBm` would be a number a chart
 * draws and an operator believes, and `thermal_floor_dbm` is arithmetic
 * (`−174 dBm/Hz + 10·log10(bw)`), so it is never presented as a floor.
 *
 * Both surfaces read the same payload: `NoisePanel` is the full panel on
 * `/metrics`, `NoiseBrief` is the compact two-lines block on the overview.
 * Neither fetches — the host owns the poll, so one request answers one view.
 */
import { Activity, AlertTriangle, Gauge, Info, Timer } from "lucide-react";
import { useRoute } from "../router";
import { clock, formatNumber, freqMHz, ms, period, relative } from "../format";
import type {
  CadenceRow,
  ConditionSlot,
  ConditionView,
  NoiseRow,
  UsageRow,
} from "../api";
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
    label: "idle-air read",
    tone: "teal",
    qualifier: "median of the GetRssiInst reads taken while this slot sat in RX with no frame pending",
  },
  heard_frames: {
    label: "bound from heard frames",
    tone: "amber",
    qualifier:
      "10th percentile of the RSSI of frames this slot heard — the quietest thing that ARRIVED, so an upper bound on the floor, not the idle-air level",
  },
  unavailable: {
    label: "no measurement",
    tone: "red",
    qualifier: "nothing was measured on this slot inside the window; the daemon's own sentences say why",
  },
};

const UNKNOWN_SOURCE = {
  label: "unknown source",
  tone: "dim",
  qualifier: "this answer names a floor source this page does not know, so the value and the caveats are printed without characterising it",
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
        aria-label={`Floor histogram, ${row.hist.length} buckets of ${HIST_DB} dB from ${HIST_FLOOR} dBm, ${formatNumber(
          total,
        )} samples.`}
      >
        {row.hist.map((b) => (
          <div
            key={b.dbm}
            className={`noise-b${b.n === 0 ? " no" : ""}`}
            style={{ height: `${b.n === 0 ? 6 : Math.max(8, (b.n / max) * 100)}%` }}
            title={`${b.dbm} to ${b.dbm + HIST_DB} dBm: ${formatNumber(b.n)} sample(s)`}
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
            title={`floor ${row.floor_dbm} dBm`}
          />
        ) : null}
      </div>
      <div className="noise-axis">
        <span>{row.hist.length > 0 ? row.hist[0].dbm : HIST_FLOOR}</span>
        <span>dBm</span>
        <span>{row.hist.length > 0 ? row.hist[row.hist.length - 1].dbm + HIST_DB : HIST_FLOOR + HIST_SPAN}</span>
      </div>
      <p className="noise-legend">
        The same 4 dB grid the packet-RSSI histograms on this page use, answering a different
        question: this one is{" "}
        {row.source === "rssi_inst"
          ? "the idle air"
          : row.source === "heard_frames"
            ? "the levels of frames that arrived"
            : "empty because nothing was measured"}
        .{" "}
        {thermal
          ? `Dashed mark = the thermal floor, ${row.thermal_floor_dbm.toFixed(1)} dBm, arithmetic${
              thermalIn ? "" : " and below this axis"
            }; `
          : "No thermal mark: this answer reports no bandwidth for the slot, so there is nothing to compute it from; "}
        solid mark = the floor named above, when it has one.
      </p>
    </div>
  );
}

/** Caveats, verbatim, attached to the block they qualify. */
function Caveats({ whose, items }: { whose: string; items: string[] }) {
  if (items.length === 0) return null;
  return (
    <div className="noise-caveats">
      <span className="hist-label">Caveats — {whose}</span>
      {items.map((c, i) => (
        <p className="noise-caveat" key={i}>
          <Info size={12} aria-hidden="true" />
          <span>{c}</span>
        </p>
      ))}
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
  return (
    <div className="noise-block">
      <div className="noise-block-head">
        <Gauge size={13} aria-hidden="true" />
        <h3>Noise floor</h3>
        <span className={`badge ${src.tone}`}>{src.label}</span>
      </div>

      <div className="noise-readout">
        <span className={`noise-big${isNum(row.floor_dbm) ? "" : " unset"}`}>
          {isNum(row.floor_dbm) ? `${row.floor_dbm} dBm` : "not measured"}
        </span>
        <span className="noise-sub">{src.qualifier}</span>
      </div>

      <dl className="noise-lines">
        <div className="noise-line">
          <dt>now</dt>
          <dd>
            {isNum(row.now_dbm) ? (
              <>
                <span className="mono">{row.now_dbm} dBm</span>
                {isNum(row.last_sample_epoch) ? (
                  <span className="n"> · {relative(row.last_sample_epoch, now)}</span>
                ) : null}
              </>
            ) : (
              <>
                <span className="noise-na">not measured</span>{" "}
                <span className="n">
                  {row.source === "heard_frames"
                    ? isNum(row.last_sample_epoch)
                      ? `a distribution has no instant; the most recent frame this slot heard was heard ${relative(row.last_sample_epoch, now)}`
                      : "a distribution has no instant, and no frame is in the window to date it"
                    : "no plausible level read has been recorded, so there is no most recent one to name"}
                </span>
              </>
            )}
          </dd>
        </div>
        <div className="noise-line">
          <dt>range</dt>
          <dd>
            {isNum(row.min_dbm) && isNum(row.max_dbm) ? (
              <span className="mono">
                {row.min_dbm} … {row.max_dbm} dBm
              </span>
            ) : (
              <>
                <span className="noise-na">not measured</span>{" "}
                <span className="n">no samples of this kind in the window</span>
              </>
            )}
          </dd>
        </div>
        <div className="noise-line">
          <dt>samples</dt>
          <dd>
            <span className="mono">{formatNumber(row.samples)}</span>{" "}
            <span className="n">
              {row.source === "heard_frames"
                ? "frames this slot heard in the window"
                : row.source === "rssi_inst"
                  ? "GetRssiInst reads inside the window"
                  : "samples of the kind this block would use"}
              {isNum(row.last_sample_epoch) ? ` · last ${relative(row.last_sample_epoch, now)}` : ""}
            </span>
          </dd>
        </div>
        <div className="noise-line">
          <dt>thermal</dt>
          <dd>
            {thermal ? (
              <>
                <span className="mono">{row.thermal_floor_dbm.toFixed(1)} dBm</span>{" "}
                <span className="n">
                  arithmetic for this slot&rsquo;s bandwidth — not a measurement of anything
                </span>
              </>
            ) : (
              <>
                <span className="noise-na">not computed</span>{" "}
                <span className="n">
                  the answer carries no bandwidth for this slot, and the thermal floor is arithmetic
                  over bandwidth
                </span>
              </>
            )}
          </dd>
        </div>
        <div className="noise-line">
          <dt>margin</dt>
          <dd>
            {isNum(row.margin_db) && thermal ? (
              <>
                <span className="mono">{row.margin_db.toFixed(1)} dB</span>{" "}
                <span className="n">
                  floor − thermal: an upper bound on how much of the floor is this radio and its
                  environment — no noise figure is measured anywhere here
                </span>
              </>
            ) : (
              <>
                <span className="noise-na">not computed</span>{" "}
                <span className="n">
                  {thermal
                    ? "there is no measured floor to subtract the thermal floor from"
                    : "there is no thermal floor to subtract"}
                </span>
              </>
            )}
          </dd>
        </div>
      </dl>

      <FloorHist row={row} thermal={thermal} />
      <Caveats whose="the floor" items={row.caveats} />
    </div>
  );
}

function CadenceBlock({ row }: { row: CadenceRow }) {
  const gaps = row.gap_hist.reduce((a, b) => a + b.n, 0);
  const max = Math.max(1, ...row.gap_hist.map((b) => b.n));
  const none = gaps === 0;
  // Two different absences of an interval, and only one of them is "the air was
  // quiet": a window with frames in it but no gaps is a run whose gap ring is
  // narrower than the window (`gap_shortfall` says so in the caveats).
  const noWhy =
    row.frames < 2
      ? "fewer than two frames reached this slot in the window, so no interval exists between them"
      : "the window reports frames but no interval between them — the caveats below name how many gaps this run keeps";
  return (
    <div className="noise-block">
      <div className="noise-block-head">
        <Timer size={13} aria-hidden="true" />
        <h3>Cadence</h3>
        <span
          className="badge dim"
          title="every hearing this slot's PHY reported inside the window, CRC failures included — not only frames that decoded"
        >
          {formatNumber(row.frames)} frames heard
        </span>
      </div>

      <div className="noise-readout">
        <span className={`noise-big${isNum(row.median_gap_ms) ? "" : " unset"}`}>
          {isNum(row.median_gap_ms) ? ms(row.median_gap_ms) : "not measured"}
        </span>
        <span className="noise-sub">
          median gap between frames <b>this slot heard</b> — not between frames that were on the air
        </span>
      </div>

      <dl className="noise-lines">
        <div className="noise-line">
          <dt>last gap</dt>
          <dd>
            {isNum(row.last_gap_ms) ? (
              <span className="mono">{ms(row.last_gap_ms)}</span>
            ) : (
              <>
                <span className="noise-na">not measured</span> <span className="n">{noWhy}</span>
              </>
            )}
          </dd>
        </div>
        <div className="noise-line">
          <dt>mean gap</dt>
          <dd>
            {isNum(row.mean_gap_ms) ? (
              <span className="mono">{ms(row.mean_gap_ms)}</span>
            ) : (
              <>
                <span className="noise-na">not measured</span> <span className="n">{noWhy}</span>
              </>
            )}
          </dd>
        </div>
        <div className="noise-line">
          <dt>longest</dt>
          <dd>
            {isNum(row.max_gap_ms) ? (
              <span className="mono">{ms(row.max_gap_ms)}</span>
            ) : (
              <>
                <span className="noise-na">not measured</span> <span className="n">{noWhy}</span>
              </>
            )}
          </dd>
        </div>
        <div className="noise-line">
          <dt>gaps kept</dt>
          <dd>
            <span className="mono">{formatNumber(gaps)}</span>{" "}
            <span className="n">intervals inside the window, counted into the buckets below</span>
          </dd>
        </div>
      </dl>

      <div className="noise-gaps" role="img" aria-label={`Gap distribution, ${formatNumber(gaps)} intervals over ${row.gap_hist.length} buckets.`}>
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
      {none ? <p className="n">Every bucket is empty: nothing was heard twice in this window.</p> : null}
      <Caveats whose="the cadence" items={row.caveats} />
    </div>
  );
}

function UsageBlock({ row, scanMode }: { row: UsageRow; scanMode: string }) {
  const cad = row.basis === "cad";
  const basisLabel = cad ? "CAD probe fraction" : row.basis === "heard_frames" ? "heard airtime ÷ watched" : row.basis;
  const basisTone = cad ? "teal" : row.basis === "heard_frames" ? "amber" : "dim";
  return (
    <div className="noise-block">
      <div className="noise-block-head">
        <Activity size={13} aria-hidden="true" />
        <h3>Channel use</h3>
        <span className={`badge ${basisTone}`}>{basisLabel}</span>
      </div>

      <div className="noise-readout">
        <span className={`noise-big${isNum(row.busy_pct) ? "" : " unset"}`}>
          {isNum(row.busy_pct) ? `${row.busy_pct.toFixed(1)} %` : "not measured"}
        </span>
        <span className="noise-sub">
          {cad
            ? "of the CAD probes on this slot found a preamble — how often the air was carrying something when we looked"
            : row.basis === "heard_frames"
              ? "a lower bound: airtime of frames that completed in RX, over the time this slot was armed in RX"
              : "this page does not know this basis, so it states nothing about what the number means"}
        </span>
      </div>

      <dl className="noise-lines">
        <div className="noise-line">
          <dt>occupied</dt>
          <dd>
            <span className="mono">{ms(row.occupied_ms)}</span>{" "}
            <span className="n">airtime of frames that completed in this slot's RX</span>
          </dd>
        </div>
        <div className="noise-line">
          <dt>watched</dt>
          <dd>
            <span className="mono">{ms(row.listened_ms)}</span>{" "}
            <span className="n">time this slot was armed in RX or being probed</span>
          </dd>
        </div>
        <div className="noise-line">
          <dt>probes</dt>
          <dd>
            {isNum(row.cad_probes) ? (
              <>
                <span className="mono">
                  {isNum(row.cad_busy) ? formatNumber(row.cad_busy) : "not counted"} busy /{" "}
                  {formatNumber(row.cad_probes)}
                </span>{" "}
                <span className="n">CAD probes on this slot in the window</span>
              </>
            ) : (
              <>
                <span className="noise-na">not measured</span>{" "}
                <span className="n">
                  {scanMode === "cad"
                    ? "this plan does CAD-probe, but no probe had been counted for this slot inside the window"
                    : "a dwell scan issues no CAD probes, so there is no probe fraction to report"}
                </span>
              </>
            )}
          </dd>
        </div>
        <div className="noise-line">
          <dt>busy</dt>
          <dd>
            {isNum(row.busy_pct) ? (
              <span className="n">
                the denominator is <span className="mono">{ms(row.listened_ms)}</span> of watching, not the window
                itself
              </span>
            ) : (
              <>
                <span className="noise-na">not measured</span>{" "}
                <span className="n">
                  {row.listened_ms === 0
                    ? "this slot was not armed in RX, or probed, for any part of the window"
                    : "the fraction could not be formed from the counters in the window"}
                </span>
              </>
            )}
          </dd>
        </div>
      </dl>
      <Caveats whose="the channel use" items={row.caveats} />
    </div>
  );
}

function SlotBlock({ row, view }: { row: ConditionSlot; view: ConditionView }) {
  return (
    <div className="noise-slot">
      <div className="noise-slot-head">
        <span className="noise-slot-name">{row.slot}</span>
        <span className="badge dim">{row.protocol}</span>
        <span className="badge mono">{freqMHz(row.freq_hz)} MHz</span>
        <span className="hist-label">over the last {period(view.window_s)}</span>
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
            <b>The channel-condition read failed.</b>
            <p className="n">
              {error} — a daemon older than this page has no <code>/api/noise</code>.
            </p>
          </div>
        </div>
      );
    }
    if (loading) return <div className="empty">Reading the condition rings…</div>;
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
          scan <b>{data.scan_mode}</b>
        </span>
        <span className="chip">
          answered <b>{clock(data.now)}</b>
        </span>
        <span className="chip">
          slots <b>{formatNumber(data.slots.length)}</b>
        </span>
      </div>

      <p className="n">
        The floor is what the radio hears when nothing is arriving: <code>GetRssiInst</code> read at
        most once a second on a slot that is armed in RX with no frame pending. It is not the RSSI of
        a packet — that is the <b>Signal of arriving frames</b> column in the table above — and the
        two share one dBm grid without measuring the same thing.
      </p>

      {clamped !== null ? (
        <div className="notice warn">
          <AlertTriangle size={16} aria-hidden="true" />
          <span>
            This page asked for {period(clamped)} and the daemon answered{" "}
            <b>{period(data.window_s)}</b>: its rings hold one row per second and reach back that
            far, so the request was clamped rather than refused, and every number below is over{" "}
            {period(data.window_s)}.
          </span>
        </div>
      ) : null}

      {error ? (
        <div className="notice warn">
          <AlertTriangle size={16} aria-hidden="true" />
          <span>
            The last read failed ({error}). Everything below is the previous answer, not a live one.
          </span>
        </div>
      ) : null}

      {data.slots.length === 0 ? (
        <div className="empty">
          <div className="big">
            <Gauge size={22} />
          </div>
          <b>No slots to measure</b>
          <p className="n">A scan plan with no slot has no air to answer about, so there is nothing here.</p>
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
        <span className="hist-label">Noise floor · cadence · channel use</span>
        <span className="hist-label">
          {data ? `last ${period(data.window_s)} · ${data.scan_mode} scan` : loading ? "reading…" : "no answer"}
        </span>
        <button type="button" className="btn sm ghost" onClick={() => navigate("/metrics")}>
          Full panel
        </button>
      </div>

      {error && !data ? (
        <p className="n">
          <AlertTriangle size={12} aria-hidden="true" /> The channel-condition read failed ({error}
          ): a daemon older than this page has no <code>/api/noise</code>.
        </p>
      ) : !data ? (
        <p className="n">{loading ? "Reading the condition rings…" : "No channel-condition answer yet."}</p>
      ) : data.slots.length === 0 ? (
        <p className="n">The run reports no slots, so there is no air being measured.</p>
      ) : (
        <ul className="noise-brief-rows">
          {data.slots.map((row) => {
            const src = SOURCES[row.noise.source] ?? UNKNOWN_SOURCE;
            const cad = row.usage.basis === "cad";
            // A CAD run's percentage is probes; a dwell run's is completed-frame
            // airtime over our own listening, which is a floor on the real
            // occupancy — and the ≥ belongs only when there is a number to bound.
            const busyKnown = isNum(row.usage.busy_pct);
            const busyLabel = cad ? "probes busy" : busyKnown ? "air busy ≥" : "air busy";
            const busyWhy = cad
              ? "CAD probes on this slot that found a preamble, over the probes made"
              : "airtime of completed frames over the time this slot listened — a lower bound, because a frame that started while another slot was being dwelt on is never counted";
            // The compact shape of the same histogram the full panel draws:
            // one strip of 4 dB buckets, pixels tall enough to be read but not
            // chart-sized. An empty window renders the reason, not blank bars.
            const histMax = Math.max(1, ...row.noise.hist.map((b) => b.n));
            const histTotal = row.noise.hist.reduce((a, b) => a + b.n, 0);
            return (
              <li className="noise-brief-row" key={`${row.protocol}-${row.slot}`}>
                <span className="noise-brief-slot">{row.slot}</span>
                <span className="noise-brief-facts">
                  <span className={`noise-fact${isNum(row.noise.floor_dbm) ? "" : " na"}`}>
                    floor{" "}
                    <b title={`${src.label}: ${src.qualifier}`}>
                      {isNum(row.noise.floor_dbm) ? `${row.noise.floor_dbm} dBm` : "not measured"}
                    </b>
                  </span>
                  <span className={`badge ${src.tone}`}>{src.label}</span>
                  <span className="noise-sep" aria-hidden="true">
                    ·
                  </span>
                  <span className={`noise-fact${isNum(row.cadence.median_gap_ms) ? "" : " na"}`}>
                    median gap{" "}
                    <b title="the interval between frames WE HEARD on this slot, measured only while it was listening">
                      {isNum(row.cadence.median_gap_ms)
                        ? ms(row.cadence.median_gap_ms)
                        : "not measured"}
                    </b>
                  </span>
                  <span className="noise-fact">
                    frames{" "}
                    <b title="every hearing this slot's PHY reported inside the window, CRC failures included — not only frames that decoded">
                      {formatNumber(row.cadence.frames)}
                    </b>
                  </span>
                  <span className="noise-sep" aria-hidden="true">
                    ·
                  </span>
                  <span className={`noise-fact${busyKnown ? "" : " na"}`}>
                    <b title={busyWhy}>
                      {busyLabel} {busyKnown ? `${row.usage.busy_pct!.toFixed(1)} %` : "not measured"}
                    </b>
                  </span>
                </span>
                {histTotal > 0 ? (
                  <span
                    className="noise-brief-spark"
                    role="img"
                    aria-label={`Floor sparkline for ${row.slot}, ${formatNumber(histTotal)} samples across ${row.noise.hist.length} buckets of ${HIST_DB} dB`}
                    title={`Compressed floor histogram — ${formatNumber(histTotal)} samples, ${row.noise.hist[0].dbm} to ${row.noise.hist[row.noise.hist.length - 1].dbm + HIST_DB} dBm`}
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
                  <span className="noise-brief-spark na">no floor samples</span>
                )}
              </li>
            );
          })}
        </ul>
      )}

      <details className="help-note">
        <summary aria-label="Noise brief help">?</summary>
        <p className="n">
          These are the daemon&rsquo;s window ({data ? period(data.window_s) : "unknown"}) and every slot in the
          plan, so they will not match the lamps above, which count only what this page has watched
          since it opened. A bound from heard frames and a lower bound from airtime are labelled as
          bounds: the floor is never 0 dBm because nothing was measured.
        </p>
      </details>
    </div>
  );
}
