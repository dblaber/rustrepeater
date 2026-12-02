/**
 * Scan: what a survey run heard.
 *
 * A survey run (`rr-daemon survey <config>`) owns the radio and walks a list of
 * (frequency, SF, bandwidth) combinations instead of the slot plan — one visit
 * per cycle — and `GET /api/scan` answers the table those visits have built.
 * Nothing here samples on demand: the loop owns the radio, so the newest fact
 * about a combination is whatever its next cycle notices.
 *
 * Three rules the page is written against:
 *
 * 1. **The loop counted; the page reports.** Every number in a row is the
 *    daemon's. The only arithmetic done here is the hit rate (`hits / visits`)
 *    and the `crc_err` + `hdr_err` partial sum, and both print their operands
 *    so no reader has to take a derived figure on trust.
 * 2. **A zero is a measurement, not a verdict.** Detection is probabilistic
 *    (one visit per cycle), so `hits: 0` means "no detections were observed
 *    while this run sampled it". The daemon repeats that in every answer as
 *    `note`, and this page prints it verbatim instead of paraphrasing it.
 * 3. **`decoded > 0` is the headline.** It is the one state that says an air
 *    was found *and* read, so those rows lead the default order, sit under an
 *    inset bar, and carry the words `air decoded` — a tint never carries that
 *    on its own.
 *
 * The `baseline` rows are the false-alarm floor: the same probe at `quiet_hz`,
 * where nothing is expected. Their hit rate is what every other row's hit rate
 * has to be read against, so the status line quotes the best-sampled one and
 * the rows themselves are labelled `floor`.
 */
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { AlertTriangle, Info, Radar, RefreshCw, Square } from "lucide-react";
import {
  ApiError,
  fetchScan,
  startScan,
  stopScan,
  type ScanSwitch,
  type SurveyKind,
  type SurveyRow,
  type SurveyView,
} from "../api";
import { useToken } from "../context/TokenContext";
import { clock, formatNumber, freqMHz, rssiDba } from "../format";
import { PageTitle } from "./PageTitle";
import "../styles/scan.css";

/** The contract's cadence: the loop rewrites the table every cycle, and a cycle
 * is seconds, not milliseconds. Cleared on unmount (see the effect below). */
const POLL_MS = 10_000;

/** The window a scan gets, in the unit a human picks a scan by. The daemon
 * bounds it too (`dispatch` clamps); this bound only has to keep a mistyped
 * number from parking a repeater for a week. */
const MINUTES_KEY = "rustrepeater.scan.minutes";
const DEFAULT_MINUTES = 20;
const MAX_MINUTES = 1_440;

/** The last window this browser asked for. A blocked store is not a reason to
 * lose the default, so a throw is swallowed rather than propagated into render. */
const readMinutes = (): number => {
  try {
    const n = Number(window.localStorage.getItem(MINUTES_KEY));
    return Number.isFinite(n) && n >= 1 && n <= MAX_MINUTES ? Math.trunc(n) : DEFAULT_MINUTES;
  } catch {
    return DEFAULT_MINUTES;
  }
};

/** `≈ N min left`, from the Unix second the daemon said its window ends. Only
 * ever `≈`: it is the daemon's clock, the poll is every 10 s, and a scan that
 * was started by hand has no window at all (`until: null`). */
const aboutLeft = (until: number | null | undefined): string | null => {
  if (!until) return null;
  const secs = Math.round(until - Date.now() / 1000);
  if (secs <= 0) return "ending now";
  if (secs < 90) return `≈ ${Math.round(secs / 10) * 10} s left`;
  return `≈ ${Math.round(secs / 60)} min left`;
};

/** Rows mounted at a time. A long survey accumulates thousands of combinations
 * (coarse probes, the fine lattice around anything that keeps detecting, and a
 * baseline row per probe shape), and the top of the order is the part being
 * read. */
const RENDER_STEP = 200;

/** The airframe words. `baseline` keeps its daemon-side spelling: it is not an
 *  airframe, and a prettier word would hide that it is the floor. A label newer
 *  than these four is possible — the server writes a free string — so an
 *  unrecognised one is quoted rather than rounded into these. */
const KIND_WORDS: Partial<Record<SurveyKind, string>> = {
  meshtastic: "Meshtastic",
  meshcore: "MeshCore",
  lorawan: "LoRaWAN",
  baseline: "baseline",
};

const kindWord = (kind: string): string => KIND_WORDS[kind as SurveyKind] ?? kind;

/** The chips, in the order the operator reads them: the floor first, because
 * it is what the rest are measured against. */
const KIND_CHIPS: Array<{ key: SurveyKind | "all"; label: string; title: string }> = [
  { key: "all", label: "all", title: "every combination this run has visited" },
  {
    key: "baseline",
    label: "floor",
    title: "the false-alarm floor: the same probe at the quiet frequency, where nothing is expected",
  },
  { key: "meshtastic", label: "Meshtastic", title: "visits probed with Meshtastic's sync word" },
  { key: "meshcore", label: "MeshCore", title: "visits probed with MeshCore's sync word" },
  { key: "lorawan", label: "LoRaWAN", title: "visits probed with the LoRaWAN join-network sync word" },
];

/* ------------------------------------------------------------------ sorting --- */

type SortKey =
  | "freq_hz"
  | "sf"
  | "bw_khz"
  | "kind"
  | "visits"
  | "hits"
  | "rate"
  | "decoded"
  | "partials"
  | "timeouts"
  | "last_rssi_dbm";

type Dir = "asc" | "desc";

interface Sort {
  key: SortKey;
  dir: Dir;
}

/** The default reading order: decoded desc, then hits desc, then freq asc —
 * which is what `decoded` + `desc` plus the tie-break chain below computes. */
const DEFAULT_SORT: Sort = { key: "decoded", dir: "desc" };

interface Column {
  key: SortKey;
  label: string;
  /** The direction a first click on this header means: a count is read biggest
   * first, a frequency or a label from the top. */
  first: Dir;
  num: boolean;
  title: string;
}

const COLUMNS: Column[] = [
  {
    key: "freq_hz",
    label: "MHz",
    first: "asc",
    num: true,
    title: "Centre frequency the combination was probed at, in MHz",
  },
  { key: "sf", label: "SF", first: "asc", num: true, title: "Spreading factor the probe used" },
  {
    key: "bw_khz",
    label: "BW kHz",
    first: "asc",
    num: true,
    title: "Bandwidth in kHz — 62 means 62.5, exactly as the config file writes it",
  },
  {
    key: "kind",
    label: "Airframe",
    first: "asc",
    num: false,
    title: "Which sync word the visit used; `baseline` is the quiet-frequency floor, not an airframe",
  },
  {
    key: "visits",
    label: "Visits",
    first: "desc",
    num: true,
    title: "Cycles this combination was sampled, hit or not — the denominator of every rate here",
  },
  {
    key: "hits",
    label: "Hits",
    first: "desc",
    num: true,
    title: "Detections: something was on the air when we looked",
  },
  {
    key: "rate",
    label: "Hit rate",
    first: "desc",
    num: true,
    title: "hits / visits, printed with both operands — read it against the floor row",
  },
  {
    key: "decoded",
    label: "Decoded",
    first: "desc",
    num: true,
    title: "Hits whose frame a channel actually opened: an air found and read",
  },
  {
    key: "partials",
    label: "crc / hdr",
    first: "desc",
    num: true,
    title: "Hits that failed their CRC / failed their header — still a signal on the air",
  },
  {
    key: "timeouts",
    label: "Timeouts",
    first: "desc",
    num: true,
    title: "Hits whose listen demodulated nothing",
  },
  {
    key: "last_rssi_dbm",
    label: "Last RSSI",
    first: "desc",
    num: true,
    title: "The newest hit's level; `not measured` when that hit carried no measurement — never 0",
  },
];

/** What one column sorts on. A `null` is the daemon's "did not measure", and it
 * sorts last in either direction rather than being rounded to a number. */
function sortValue(r: SurveyRow, key: SortKey): number | string | null {
  switch (key) {
    case "rate":
      return r.visits > 0 ? r.hits / r.visits : null;
    case "partials":
      return r.crc_err + r.hdr_err;
    case "kind":
      return r.kind;
    case "last_rssi_dbm":
      return r.last_rssi_dbm;
    default:
      return r[key];
  }
}

function compareRows(a: SurveyRow, b: SurveyRow, sort: Sort): number {
  const x = sortValue(a, sort.key);
  const y = sortValue(b, sort.key);
  if (x === null || y === null) {
    if (x === null && y === null) return 0;
    return x === null ? 1 : -1;
  }
  const d = typeof x === "string" ? x.localeCompare(y as string) : x - (y as number);
  if (d !== 0) return sort.dir === "asc" ? d : -d;
  // The default order as the tie-break, so two rows that tie on the clicked
  // column cannot shuffle between polls.
  return (
    b.decoded - a.decoded ||
    b.hits - a.hits ||
    a.freq_hz - b.freq_hz ||
    a.sf - b.sf ||
    a.bw_khz - b.bw_khz ||
    a.kind.localeCompare(b.kind)
  );
}

/* ------------------------------------------------------------------ wording --- */

/** A percentage the operator can compare at a glance: whole numbers above 10 %,
 * one decimal below it, because the interesting rates are the small ones. */
const pct = (ratio: number): string => `${ratio * 100 >= 10 ? (ratio * 100).toFixed(0) : (ratio * 100).toFixed(1)}%`;

/** `N/M · P%` — the rate with both operands beside it, since a percentage whose
 * denominator is 3 is not the same claim as one whose denominator is 4000. */
const rateText = (r: SurveyRow): string =>
  r.visits > 0 ? `${formatNumber(r.hits)}/${formatNumber(r.visits)} · ${pct(r.hits / r.visits)}` : "no visits yet";

export function ScanPage() {
  const { token } = useToken();
  const [view, setView] = useState<SurveyView | null>(null);
  const [error, setError] = useState<Error | null>(null);
  const [loading, setLoading] = useState(true);
  const [kind, setKind] = useState<SurveyKind | "all">("all");
  const [decodedOnly, setDecodedOnly] = useState(false);
  const [freq, setFreq] = useState("");
  const [sort, setSort] = useState<Sort>(DEFAULT_SORT);
  const [limit, setLimit] = useState(RENDER_STEP);
  const [minutes, setMinutes] = useState(readMinutes);
  /** A switch that is parked but has not landed yet, remembered as the mode the
   * request was made in. `null` when nothing is in flight. */
  const [switching, setSwitching] = useState<{ from: string } | null>(null);
  const [result, setResult] = useState<ScanSwitch | null>(null);
  const [busy, setBusy] = useState(false);
  const [refused, setRefused] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      setView(await fetchScan(token));
      setError(null);
    } catch (e) {
      // A 401 is the gate's business (`noteUnauthorized` has already fired);
      // anything else is a sentence the page can show.
      setError(e as Error);
    } finally {
      setLoading(false);
    }
  }, [token]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const scanning = view?.phase === "scanning";

  // A parked switch is not the switch. `/api/scan` goes on answering the OLD
  // mode until the loop has left (one dwell), flushed state and re-exec'd, so the
  // pending state ends when the view moves **away from the mode the request was
  // made in** — never merely because it still matches the awaited mode, which it
  // does for the whole dwell after the request. Clearing on the awaited mode was
  // the first version of this line, and it dropped the pending message on the
  // very next poll, one dwell before anything had changed.
  useEffect(() => {
    if (switching && view && view.mode !== switching.from) setSwitching(null);
  }, [switching, view]);

  // Poll only while the loop is actually moving the table. An idle run answers
  // the same bytes forever, so the interval exists for as long as `phase` says
  // `scanning` and is cleared when that changes or the page unmounts.
  useEffect(() => {
    if (!scanning && !switching) return;
    const id = window.setInterval(() => void refresh(), POLL_MS);
    return () => window.clearInterval(id);
  }, [scanning, switching, refresh]);

  // Any filter or order change puts the cap back to one page: a `show more`
  // count carried over from a wider result reads as a bug.
  useEffect(() => {
    setLimit(RENDER_STEP);
  }, [kind, decodedOnly, freq, sort]);

  const rows = view?.rows ?? [];

  const kindCounts = useMemo(() => {
    const counts: Record<string, number> = {};
    for (const r of rows) counts[r.kind] = (counts[r.kind] ?? 0) + 1;
    return counts;
  }, [rows]);

  const filtered = useMemo(() => {
    const q = freq.trim().toLowerCase();
    return rows.filter((r) => {
      if (kind !== "all" && r.kind !== kind) return false;
      if (decodedOnly && r.decoded === 0) return false;
      if (q && !`${r.freq_hz} ${freqMHz(r.freq_hz)}`.toLowerCase().includes(q)) return false;
      return true;
    });
  }, [rows, kind, decodedOnly, freq]);

  const sorted = useMemo(() => [...filtered].sort((a, b) => compareRows(a, b, sort)), [filtered, sort]);
  const shown = sorted.slice(0, limit);

  const decodedRows = useMemo(() => filtered.reduce((n, r) => n + (r.decoded > 0 ? 1 : 0), 0), [filtered]);

  /** The floor: the baseline row this run has sampled most, because that is the
   * one whose rate has the fewest sampling artefacts of the set. */
  const floor = useMemo(
    () => rows.filter((r) => r.kind === "baseline" && r.visits > 0).sort((a, b) => b.visits - a.visits)[0] ?? null,
    [rows],
  );

  const sortBy = (col: Column) =>
    setSort((s) => (s.key === col.key ? { key: col.key, dir: s.dir === "asc" ? "desc" : "asc" } : { key: col.key, dir: col.first }));

  const clearFilters = () => {
    setKind("all");
    setDecodedOnly(false);
    setFreq("");
  };

  const filtersOn = kind !== "all" || decodedOnly || freq.trim() !== "";

  /** Park a mode switch and keep the daemon's own sentence about what happens
   * next. Refusals (`scanning`, `not_scanning`, no config file) are the
   * daemon's words too — the page never invents a reason it did not start. */
  const switchNow = async (action: "start" | "stop") => {
    setBusy(true);
    setRefused(null);
    try {
      const r = action === "start" ? await startScan(token, minutes) : await stopScan(token);
      try {
        window.localStorage.setItem(MINUTES_KEY, String(minutes));
      } catch {
        /* a blocked store keeps the default; not worth a notice */
      }
      setResult(r);
      // Remember what the daemon said *before* the switch: that is what the
      // pending state waits to see change (see the effect above).
      setSwitching({ from: view?.mode ?? (action === "stop" ? "survey" : "run") });
      void refresh();
    } catch (e) {
      const err = e as ApiError;
      setRefused(err.code ? `${err.message} (${err.code})` : err.message);
      void refresh();
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <PageTitle
        title="Scan"
        summary="What a survey run heard: every frequency, SF and bandwidth combination this run sampled, and what came back from each."
        help={
          <>
            <p>
              A survey run walks the <code>[survey]</code> target list one visit per cycle and only
              ever receives. Starting one from here <strong>stops the repeater</strong>: the scan
              loop exits cooperatively (state flushed, MQTT good-bye), the process re-execs as a
              survey run, and the mode you were running comes back when the window closes. This page
              reads the table it is building — there is no endpoint that goes and samples a
              frequency on demand.
            </p>
            <p>
              Every rate is <em>hits over visits</em>, and a visit is one look. The{" "}
              <code>baseline</code> rows are the same probe at the quiet frequency: that is the rate
              the radio produces when nothing is there, and it is the number every other row is
              worth against. The table is capped at {formatNumber(RENDER_STEP)} rows at a time; the
              counts beside the filters are the whole answer, not the page.
            </p>
          </>
        }
      >
        <div className="sc-head">
          <span className="sc-live">
            <span className={`sc-live-dot${scanning ? " on" : ""}`} aria-hidden="true" />
            {scanning ? "every 10 s" : loading ? "first answer" : "not polling"}
          </span>
          <button
            type="button"
            className="btn sm ghost"
            onClick={() => void refresh()}
            title="re-read GET /api/scan now"
          >
            <RefreshCw size={14} className={loading ? "spin" : undefined} />
            Refresh
          </button>
        </div>
      </PageTitle>

      <div className="sc-status" role="status">
        <span className={`badge ${scanning ? "teal" : "dim"}`}>{view ? view.phase : "no answer"}</span>
        <span className="sc-status-line">{statusLine(view, error)}</span>
      </div>

      {/* Starting a scan is a mode switch, so the page says what it costs before
          the button is pressed: the repeater stops, the process re-execs, and the
          window has an end. Every word here comes from the daemon's answer when
          the daemon has one (`note`, `resumes`, `until`); the sentences for the
          states it has not confirmed are about what this run *is*, not what the
          request will do. */}
      <div className="card pad sc-run">
        <p className="sc-say">
          {!view ? (
            "The daemon has not answered GET /api/scan yet, so nothing here can say what the run is doing."
          ) : switching ? (
            <>
              Switch parked — {result?.note ?? "the loop leaves at the top of its next iteration"}.
              The repeater is off from the moment it leaves; this page keeps reading the table
              once the survey run is up.
            </>
          ) : view.mode === "survey" ? (
            <>
              This run <strong>is</strong> the scan: it transmits nothing, the window{" "}
              {aboutLeft(view.until) ?? "has no end (started by hand, without --seconds)"}, and it
              returns to <code>{view.resumes ?? "the mode it replaced"}</code> on its own.
            </>
          ) : view.mode === "monitor" ? (
            <>
              This run is monitoring, so there is no repeater to pause — starting a scan takes the
              radio either way and returns to <code>monitor</code> when the window closes.
            </>
          ) : (
            <>
              Starting a scan <strong>stops the repeater</strong>: the loop exits cooperatively
              (state flushed, MQTT good-bye), the process re-execs as a survey run, and comes back
              to <code>run</code> when the window closes. Nothing transmits while it scans.
            </>
          )}
        </p>
        <div className="sc-run-row">
          {view?.mode === "survey" ? (
            <button
              type="button"
              className="btn sm"
              onClick={() => void switchNow("stop")}
              disabled={busy}
              title="close the scan window now and resume relaying (POST /api/scan/stop)"
            >
              <Square size={14} />
              Stop the scan
            </button>
          ) : (
            <>
              <label
                className="field sc-run-min"
                title="How long the scan runs before the repeater comes back on its own"
              >
                <span>Minutes</span>
                <input
                  className="input"
                  type="number"
                  min={1}
                  max={MAX_MINUTES}
                  value={minutes}
                  aria-label="Minutes to scan before the repeater resumes"
                  onChange={(ev) =>
                    setMinutes(
                      Math.max(1, Math.min(MAX_MINUTES, Math.trunc(Number(ev.target.value) || 1))),
                    )
                  }
                />
              </label>
              <button
                type="button"
                className="btn sm"
                onClick={() => void switchNow("start")}
                disabled={busy || !view}
                title={
                  view && !view.can_start
                    ? "This file has no [survey] grid: starting the scan writes the default one (the band and the preset SFs/bandwidths) and says so"
                    : "Park the switch: the loop stops the repeater, scans for this long, then resumes (POST /api/scan/start)"
                }
              >
                <Radar size={14} />
                {busy
                  ? "Parking…"
                  : view && !view.can_start
                    ? "Start a scan (writes the grid)"
                    : "Start a scan"}
              </button>
            </>
          )}
        </div>
        {refused ? (
          <div className="notice warn" role="alert">
            <AlertTriangle size={15} />
            <span>The daemon refused: {refused}. Nothing changed.</span>
          </div>
        ) : null}
        {result && !refused ? (
          <div className="notice">
            <Info size={15} />
            <span>
              {result.written ? (
                <>
                  Wrote the <code>[survey]</code> grid into <code>{result.written}</code> (backup{" "}
                  <code>{result.backup}</code>) — keys moved: {result.moved?.join(", ") || "none"}.{" "}
                </>
              ) : null}
              {result.minutes ? (
                <>
                  Scanning for {result.minutes} min, then back to <code>{result.resumes}</code>.
                </>
              ) : (
                <>
                  Closing the window now; back to <code>{result.resumes}</code>.
                </>
              )}
              {result.warnings?.length ? (
                <>
                  {" "}
                  Warnings: {result.warnings.join(" · ")}
                </>
              ) : null}
            </span>
          </div>
        ) : null}
      </div>

      {error && view ? (
        <div className="notice warn">
          <AlertTriangle size={15} />
          <span>
            The last read failed ({error.message}) — the table below is the previous answer, not the
            current one.
          </span>
        </div>
      ) : null}

      <div className="card pad">
        <div className="sc-bar">
          <div className="sc-chips">
            {KIND_CHIPS.map((c) => (
              <button
                key={c.key}
                type="button"
                className={`sc-chip${kind === c.key ? " on" : ""}`}
                aria-pressed={kind === c.key}
                onClick={() => setKind(c.key)}
                title={c.title}
              >
                {c.label}
                <span className="n">
                  {c.key === "all" ? rows.length : (kindCounts[c.key] ?? 0)}
                </span>
              </button>
            ))}
          </div>
          <label className="sc-check" title="Only rows where a channel opened a frame — an air found and read">
            <input
              type="checkbox"
              checked={decodedOnly}
              onChange={(ev) => setDecodedOnly(ev.target.checked)}
            />
            <span>Decoded only</span>
          </label>
          <label className="field sc-field">
            <span>Frequency contains</span>
            <input
              className="input"
              type="search"
              value={freq}
              onChange={(ev) => setFreq(ev.target.value)}
              placeholder="906.8 or 906875000"
              aria-label="Filter rows by frequency, in MHz or Hz"
            />
          </label>
          <div className="sc-tally">
            <span className="badge dim mono">
              {formatNumber(filtered.length)} of {formatNumber(rows.length)} rows
            </span>
            <span className="badge dim mono">
              {formatNumber(decodedRows)} row{decodedRows === 1 ? "" : "s"} decoded
            </span>
            {filtersOn ? (
              <button type="button" className="btn sm ghost" onClick={clearFilters} title="clear the filters">
                Clear filters
              </button>
            ) : null}
          </div>
        </div>

        <p className="n sc-note">
          A row is this run&rsquo;s listening, not the band&rsquo;s history: <b>visits</b> counts how
          many cycles it looked, <b>hits</b> how many of those looks found something, and the{" "}
          <b>floor</b> row is the same probe at{" "}
          {view ? `${freqMHz(view.quiet_hz)} MHz` : "the run's quiet frequency"} — the rate a
          frequency with nothing on it produces on its own.
          {floor
            ? ` This run's floor reads ${rateText(floor)} (${kindWord(floor.kind)}, SF${floor.sf}/${floor.bw_khz}k).`
            : " No floor row has been visited yet, so no hit rate here has a baseline to be read against."}
        </p>
      </div>

      {error && !view ? (
        <div className="card pad">
          <div className="empty">
            <div className="big">⚠</div>
            <p>The daemon did not answer <code>GET /api/scan</code>: {error.message}</p>
          </div>
        </div>
      ) : !view ? (
        <div className="card pad">
          <div className="empty">
            <div className="big">◎</div>
            Waiting for the daemon&rsquo;s first answer…
          </div>
        </div>
      ) : rows.length === 0 ? (
        <div className="card">
          <div className="empty">
            <div className="big">◎</div>
            no rows yet — the survey has not visited anything
            <p className="n">
              {scanning
                ? "The loop is running and has not finished a visit yet, so this is an empty table rather than a quiet band. Wait for the next poll."
                : "This run is not a survey run, so nothing is being walked. Start one with `survey` and a config that carries a `[survey]` table."}
            </p>
          </div>
        </div>
      ) : sorted.length === 0 ? (
        <div className="card">
          <div className="empty">
            <div className="big">⌕</div>
            no row matches these filters
            <p className="n">
              The daemon answered {formatNumber(rows.length)} row{rows.length === 1 ? "" : "s"}; the
              filter set on this page kept none of them. That is a statement about the filter, not
              about the air.
            </p>
            <button type="button" className="btn sm ghost" onClick={clearFilters}>
              Clear filters
            </button>
          </div>
        </div>
      ) : (
        <div className="card">
          <div className="table-wrap sc-scroll">
            <table className="data">
              <thead>
                <tr>
                  {COLUMNS.map((col) => (
                    <th
                      key={col.key}
                      scope="col"
                      className={col.num ? "num" : undefined}
                      aria-sort={
                        sort.key === col.key ? (sort.dir === "asc" ? "ascending" : "descending") : "none"
                      }
                    >
                      <button
                        type="button"
                        className="sc-sort"
                        onClick={() => sortBy(col)}
                        title={`${col.title} — click to sort ${col.first === "asc" ? "ascending" : "descending"}`}
                      >
                        {col.label}
                        {sort.key === col.key ? (
                          <span className="sc-arrow" aria-hidden="true">
                            {sort.dir === "asc" ? "▲" : "▼"}
                          </span>
                        ) : null}
                      </button>
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {shown.map((r) => (
                  <tr key={`${r.freq_hz}:${r.sf}:${r.bw_khz}:${r.kind}`} className={r.decoded > 0 ? "sc-air" : undefined}>
                    <td className="mono num">{freqMHz(r.freq_hz)}</td>
                    <td className="mono num">{r.sf}</td>
                    <td className="mono num">{r.bw_khz}</td>
                    <td>
                      <span className="sc-kind">{kindWord(r.kind)}</span>
                      {r.kind === "baseline" ? <span className="badge dim">floor</span> : null}
                      {r.decoded > 0 ? <span className="badge teal">air decoded</span> : null}
                    </td>
                    <td className="mono num">{formatNumber(r.visits)}</td>
                    <td className="mono num">{formatNumber(r.hits)}</td>
                    <td className="mono num">{rateText(r)}</td>
                    <td className="mono num">{formatNumber(r.decoded)}</td>
                    <td className="mono num">
                      {formatNumber(r.crc_err)} / {formatNumber(r.hdr_err)}
                    </td>
                    <td className="mono num">{formatNumber(r.timeouts)}</td>
                    <td className="mono num">
                      {r.last_rssi_dbm === null ? "not measured" : rssiDba(r.last_rssi_dbm)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <div className="sc-more">
            <span className="n">
              Showing {formatNumber(shown.length)} of {formatNumber(sorted.length)} row
              {sorted.length === 1 ? "" : "s"} that match the filters
              {sorted.length > shown.length ? ` — ${formatNumber(sorted.length - shown.length)} below this page` : ""}.
            </span>
            {sorted.length > shown.length ? (
              <button type="button" className="btn sm ghost" onClick={() => setLimit((n) => n + RENDER_STEP)}>
                Show {formatNumber(Math.min(RENDER_STEP, sorted.length - shown.length))} more
              </button>
            ) : null}
          </div>
        </div>
      )}

      <footer className="page-foot">
        <Info size={13} />
        <span>
          {view
            ? view.note
            : "zero hits is not an empty frequency — the daemon's own caveat arrives with the first answer from GET /api/scan"}
        </span>
      </footer>
    </>
  );
}

/**
 * The run's state in one line, in the two shapes it can have: a survey run that
 * is walking its targets, or a run that is not a survey run at all. The second
 * sentence names the table that would make it the first, because "idle" alone
 * reads like a broken page rather than a different mode.
 */
function statusLine(view: SurveyView | null, error: Error | null): ReactNode {
  if (!view) {
    return error
      ? `the daemon refused GET /api/scan: ${error.message}`
      : "the daemon has not answered GET /api/scan yet";
  }
  if (view.phase === "scanning") {
    return (
      <>
        scanning — {formatNumber(view.targets)} combination{view.targets === 1 ? "" : "s"} per cycle,{" "}
        {view.started === null
          ? "the loop has not reported a start time"
          : `started ${clock(view.started)}`}
        {` · ${formatNumber(view.rows.length)} row${view.rows.length === 1 ? "" : "s"} visited · quiet floor at ${freqMHz(view.quiet_hz)} MHz`}
      </>
    );
  }
  return (
    <>
      idle — this run is not a survey run (the <code>[survey]</code> table drives{" "}
      <code>/api/scan</code>)
    </>
  );
}
