/**
 * Scan — what is on the air here, and what could I try?
 *
 * A survey run owns the radio and walks a list of (frequency, SF, bandwidth)
 * combinations, one visit per cycle; `GET /api/scan` answers the table those
 * visits built plus `presets`, the same list joined to the firmware and MeshCore
 * presets this project can place. The page has one job: turn that table into
 * "what is on the air near here, and which of those presets would I arm to hear
 * it". Four rules, kept from the last shape of the page:
 *
 * 1. **The loop counted; the page reports.** Every number is the daemon's. The
 *    only arithmetic here is a sum of the joined rows' counters, and only when
 *    the daemon did not already send the sum.
 * 2. **A zero is a measurement, not a verdict.** `quiet` never means empty, and
 *    `unsampled` never means unused — the daemon's note says so in every answer
 *    and this page prints it rather than paraphrasing.
 * 3. **A hit is a measurement too.** CAD false-arms on this radio's own noise, so
 *    `detected` is not traffic: the daemon measures that rate on its own baseline
 *    frequency and answers `above_floor`, and a row that does not clear it is
 *    badged `within noise floor` (fact 46). Only `heard` — a frame that decoded —
 *    is presented as an air.
 * 4. **A preset is physical only.** "Use in a slot" writes the four keys a slot
 *    needs (`protocol`, `freq_hz`, `bw_khz`, `sf`, `cr`) into the slot editor's
 *    own draft store; the daemon derives preamble, sync word and LDRO, and no
 *    button here freezes them.
 *
 * The old page opened with a table and a duration field, and its stop control
 * was a glyph. This one opens with what the presets showed, offers one plain
 * duration choice, and stops with the words "Stop and resume relaying".
 */
import { useEffect, useMemo, useState } from "react";
import { ArrowRight, CircleAlert, Radar, Square } from "lucide-react";
import {
  ApiError,
  fetchScan,
  startScan,
  stopScan,
  type ScanSwitch,
  type SurveyPreset,
  type SurveyRow,
  type SurveyView,
} from "../api";
import { useToken } from "../context/TokenContext";
import { useRoute } from "../router";
import { clock, countdown, formatNumber, rssiDba } from "../format";
import { PageTitle } from "./PageTitle";
import { usePoll } from "../hooks/usePoll";
import "../styles/scan.css";

/** The durations a first scan is offered as, in the unit a human picks one by. */
const DURATIONS: Array<[number, string]> = [
  [5, "5 min"],
  [10, "10 min"],
  [20, "20 min"],
  [30, "30 min"],
];

/** The last duration this browser asked for. A blocked store keeps the default. */
const MINUTES_KEY = "rustrepeater.scan.minutes";
const DEFAULT_MINUTES = 10;

/** One draft pushed to the slot editor. The key is a *request*: `/slots` reads
 * it once, clears it, and folds it into the drafts — never a silent overwrite of
 * a plan someone typed. */
const PREFILL_KEY = "rustrepeater.slots.prefill";

const AIRFLOW: Record<string, string> = {
  meshtastic: "Meshtastic",
  meshcore: "MeshCore",
};

const VERDICT_WORDS: Record<SurveyPreset["verdict"], string> = {
  heard: "decoded",
  detected: "detected, nothing decoded",
  quiet: "sampled, nothing detected",
  unsampled: "not sampled yet",
};

/** Whether a `detected` row is evidence. CAD false-arms on the receiver's own
 * noise, and this run measures that rate on its baseline frequency at the same
 * SF and bandwidth (`floor_pct`, fact 46). The daemon decides with a count, not
 * a rate — a row clears only when its hits exceed what the floor predicts by
 * more than 3σ, because 3 hits in 13 visits is a 23 % rate that 13 visits cannot
 * distinguish from noise. The words carry the verdict, never the tint alone, and
 * a row whose floor was never measured gets no badge: "unknown" is not "no". */
function floorBadge(p: SurveyPreset) {
  if (p.decoded > 0 || p.above_floor === null || p.above_floor === undefined) return null;
  return p.above_floor ? (
    <span
      className="badge blue"
      title={`Its ${p.hits} hit(s) in ${p.visits} visits are more than this radio's ${p.floor_pct}% false-arm rate can account for`}
    >
      above noise floor
    </span>
  ) : (
    <span
      className="badge amber"
      title={`CAD false-arms at ${p.floor_pct}% on this radio with nothing transmitting; ${p.hits} hit(s) in ${p.visits} visits is not more than that predicts`}
    >
      within noise floor
    </span>
  );
}

/** The count beside the heading, phrased by what the rows actually are. "Showed
 * something" is true of a false arm and of a decoded frame, and those are not the
 * same fact — so when every row is measured at or under this run's own false-arm
 * floor, the heading says none of it is evidence instead of counting it as a
 * discovery. A row whose floor was never measured keeps the neutral wording:
 * unknown is not noise. */
function foundLabel(found: SurveyPreset[], allNoise: boolean): string {
  const n = formatNumber(found.length);
  const one = found.length === 1;
  if (allNoise) return `all ${n} within this radio’s noise floor`;
  const heard = found.filter((p) => p.decoded > 0).length;
  if (heard > 0) {
    return `${formatNumber(heard)} preset${heard === 1 ? "" : "s"} decoded of ${n} showing activity`;
  }
  return `${n} preset${one ? "" : "s"} showed something`;
}

/** The four slot keys a preset contributes, plus a name a human can read. */
function draftFor(p: SurveyPreset): Record<string, unknown> {
  return {
    name: p.id,
    protocol: p.protocol,
    freq_hz: p.freq_hz,
    bw_khz: p.bw_khz,
    sf: p.sf,
    cr: p.cr,
  };
}

const mhz = (hz: number) => (hz / 1e6).toFixed(3).replace(/0+$/, "").replace(/\.$/, "");

const bwWord = (khz: number) => (khz === 62 ? "62.5" : String(khz));

export function ScanPage() {
  const { token } = useToken();
  const { navigate } = useRoute();
  const [minutes, setMinutes] = useState<number>(() => {
    try {
      const n = Number(window.localStorage.getItem(MINUTES_KEY));
      return DURATIONS.some(([m]) => m === n) ? n : DEFAULT_MINUTES;
    } catch {
      return DEFAULT_MINUTES;
    }
  });
  const [busy, setBusy] = useState<"start" | "stop" | null>(null);
  const [result, setResult] = useState<ScanSwitch | null>(null);
  const [refused, setRefused] = useState<string | null>(null);
  /** A switch that is parked but has not landed: the mode it was asked for and
   *  the mode the daemon was in when the request was made. Ends when the live
   *  mode moves away from `from` — a parked request answers the old mode for one
   *  dwell, and clearing on the awaited mode dropped the message a dwell early. */
  const [pending, setPending] = useState<{ to: string; from: string } | null>(null);
  const [showQuiet, setShowQuiet] = useState(false);
  const [showTable, setShowTable] = useState(false);

  // Two cadences: the table only moves while a survey walks it, but `/api/scan`
  // also answers the *mode*, which is what the empty state needs.
  const poll = usePoll<SurveyView>(() => fetchScan(token), 5000, [token]);
  const view = poll.data;
  const scanning = view?.mode === "survey";

  useEffect(() => {
    if (pending && view && view.mode !== pending.from) setPending(null);
  }, [pending, view]);

  const presets = view?.presets ?? [];
  const found = useMemo(
    () => presets.filter((p) => p.decoded > 0 || p.hits > 0),
    [presets],
  );
  const quiet = useMemo(
    () => presets.filter((p) => p.decoded === 0 && p.hits === 0),
    [presets],
  );
  // A row is evidence if a frame decoded there, or its hit rate clears this
  // run's own false-arm floor. `above_floor === null` (floor never measured at
  // that shape) is *not* evidence and *not* noise either, so the "all of this is
  // noise" sentence is only allowed when every row was actually graded — a null
  // must not be read as a false.
  const allNoise = useMemo(
    () =>
      found.length > 0 &&
      found.every((p) => p.decoded === 0 && p.above_floor === false),
    [found],
  );

  const switchNow = async (action: "start" | "stop") => {
    setBusy(action);
    setRefused(null);
    setResult(null);
    try {
      const r = action === "start" ? await startScan(token, minutes) : await stopScan(token);
      try {
        window.localStorage.setItem(MINUTES_KEY, String(minutes));
      } catch {
        /* a blocked store keeps the default */
      }
      setResult(r);
      setPending({ to: action === "start" ? "survey" : (r.resumes ?? "run"), from: view?.mode ?? "run" });
      poll.refresh();
    } catch (e) {
      setRefused(e instanceof ApiError ? `${e.message}` : (e as Error).message);
    } finally {
      setBusy(null);
    }
  };

  const useInSlot = (p: SurveyPreset) => {
    try {
      window.localStorage.setItem(PREFILL_KEY, JSON.stringify([draftFor(p)]));
    } catch {
      /* nothing to keep it for; the Slots page reads the file's rows instead */
    }
    navigate("/slots");
  };

  return (
    <>
      <PageTitle
        title="Scan"
        summary="Which presets show activity near this radio, and what could you try? A scan is receiver-only: nothing transmits."
      >
        <span className={`badge ${scanning ? "teal" : "dim"}`}>
          <Radar size={13} />
          {scanning ? "scanning" : view ? "not scanning" : "no answer"}
        </span>
      </PageTitle>

      {/* The control line: one primary button and one plain sentence. */}
      {scanning ? (
        <div className="scan-run card pad">
          <div className="scan-run-line">
            <div>
              <b>Scanning.</b>{" "}
              {view?.until ? (
                <>
                  Window closes <b>{countdown(view.until, Date.now() / 1000) ?? "soon"}</b>.
                </>
              ) : (
                <>No end set — started by hand.</>
              )}{" "}
              {view?.resumes ? <>Relaying returns to <code>{view.resumes}</code> on its own.</> : null}
            </div>
            <button
              type="button"
              className="btn"
              disabled={busy !== null || pending !== null}
              onClick={() => void switchNow("stop")}
            >
              <Square size={14} />
              {busy === "stop" ? "Resuming…" : pending ? "Switching…" : "Stop and resume relaying"}
            </button>
          </div>
          <div className="scan-meters">
            <span>
              <b>{view ? formatNumber(view.targets) : "—"}</b> combinations per cycle
            </span>
            {view?.started ? <span>started {clock(view.started)}</span> : null}
            {view ? (
              <span>
                {formatNumber(presets.filter((p) => p.verdict !== "unsampled").length)} presets sampled
              </span>
            ) : null}
          </div>
        </div>
      ) : (
        <div className="scan-run card pad">
          <div className="scan-run-line">
            <div>
              <b>Look for presets</b> — a receiver-only pass over this radio's band, one
              (frequency, SF, bandwidth) combination at a time. Relaying pauses and resumes
              itself when the window closes.
            </div>
            <div className="scan-pick" role="group" aria-label="how long">
              {DURATIONS.map(([m, label]) => (
                <button
                  key={m}
                  type="button"
                  className={`btn sm ghost${minutes === m ? " on" : ""}`}
                  aria-pressed={minutes === m}
                  onClick={() => setMinutes(m)}
                >
                  {label}
                </button>
              ))}
              <button
                type="button"
                className="btn primary"
                disabled={busy !== null || pending !== null || !view}
                onClick={() => void switchNow("start")}
              >
                <Radar size={14} />
                {busy === "start" ? "Starting…" : pending ? "Switching…" : "Look for presets"}
              </button>
            </div>
          </div>
          {view && !view.can_start ? (
            <p className="n scan-aside">
              This config has no <code>[survey]</code> range yet; starting a scan adds one to the
              file first.
            </p>
          ) : null}
        </div>
      )}

      {refused ? (
        <div className="notice warn" role="alert">
          <CircleAlert size={15} />
          <span>The daemon refused: {refused} Nothing changed.</span>
        </div>
      ) : null}
      {result && !refused ? (
        <div className="notice">
          <span>
            {result.minutes ? <>Scanning for {result.minutes} min, then back to <code>{result.resumes}</code>.</> : null}
            {result.written ? <> Added <code>[survey]</code> to <code>{result.written}</code>.</> : null}
            {result.warnings?.length ? <> {result.warnings.join(" · ")}</> : null}
          </span>
        </div>
      ) : null}
      {poll.error && !view ? (
        <div className="card pad">
          <div className="empty">
            <div className="big">⚠</div>
            <p>
              The daemon did not answer <code>GET /api/scan</code>: {poll.error.message}
            </p>
          </div>
        </div>
      ) : view === null && poll.loading ? (
        <div className="card pad">
          <div className="empty">Reading the scan table…</div>
        </div>
      ) : null}

      {view ? (
        <>
          <section className="card pad scan-found">
            <div className="section-title">
              <h2>Preset activity</h2>
              <span className="hist-label">{foundLabel(found, allNoise)}</span>
              <span className="rule" />
            </div>

            {allNoise ? (
              <p className="n">
                CAD false-arms on this radio&rsquo;s own noise, and no row here has more hits than
                the rate it measures on its baseline frequency can account for. None of this is
                evidence of traffic — a preset is only heard when a frame decodes.
              </p>
            ) : null}

            {found.length === 0 ? (
              <p className="n">{emptyFound(scanning, presets)}</p>
            ) : (
              <ul className="scan-hits">
                {found.map((p) => (
                  <li key={p.id}>
                    <div className="scan-hit-head">
                      <span className="scan-hit-name">{p.label}</span>
                      <span className="badge dim">{AIRFLOW[p.protocol] ?? p.protocol}</span>
                      {p.decoded > 0 ? <span className="badge teal">decoded</span> : null}
                      {floorBadge(p)}
                      {p.verified ? <span className="badge dim" title="Received by this bench at least once">seen here</span> : null}
                    </div>
                    <div className="scan-hit-facts">
                      <span className="chip mono">{mhz(p.freq_hz)} MHz</span>
                      <span className="chip mono">SF{p.sf}/{bwWord(p.bw_khz)}k</span>
                      <span className="chip">region <b>{p.region}</b></span>
                      <span className="chip">
                        <b>{formatNumber(p.decoded)}</b>
                        {" "}decoded of {formatNumber(p.hits)} hits · {formatNumber(p.visits)} visits
                      </span>
                      {p.last_rssi_dbm !== null ? (
                        <span
                          className="chip"
                          title="The GetRssiInst level the arm landed on — the noise floor at that moment, not the level of whatever caused the detection (fact 46)"
                        >
                          armed at {rssiDba(p.last_rssi_dbm)}
                        </span>
                      ) : null}
                      {p.floor_pct !== null && p.floor_pct !== undefined ? (
                        <span className="chip mono">
                          noise floor {p.floor_pct}%
                          {p.floor_visits ? ` over ${formatNumber(p.floor_visits)} visits` : ""}
                        </span>
                      ) : null}
                    </div>
                    <div className="scan-hit-foot">
                      <button type="button" className="btn sm ghost" onClick={() => useInSlot(p)}>
                        Use in a slot
                        <ArrowRight size={13} />
                      </button>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </section>

          {quiet.length > 0 ? (
            <section className="card pad">
              <details
                className="scan-quiet"
                open={showQuiet}
                onToggle={(e) => setShowQuiet((e.target as HTMLDetailsElement).open)}
              >
                <summary>
                  <span>
                    <b>{formatNumber(quiet.length)} more preset{quiet.length === 1 ? "" : "s"}</b>{" "}
                    showed nothing, or were not sampled
                  </span>
                  <span className="scan-open">{showQuiet ? "hide" : "show"}</span>
                </summary>
                <p className="n">
                  Sampled-nothing is this run's sample, not proof a preset is unused. A preset in a
                  region this radio cannot tune is listed but never walked.
                </p>
                <ul>
                  {quiet.map((p) => (
                    <li key={p.id}>
                      <span className="scan-q-name">{p.label}</span>
                      <span className="scan-q-what mono">
                        {mhz(p.freq_hz)} MHz · SF{p.sf}/{bwWord(p.bw_khz)}k · {p.region}
                      </span>
                      <span className="scan-q-verdict">{VERDICT_WORDS[p.verdict]}</span>
                    </li>
                  ))}
                </ul>
              </details>
            </section>
          ) : null}

          {view.rows.length > 0 ? (
            <section className="card pad">
              <details
                className="scan-table-wrap"
                open={showTable}
                onToggle={(e) => setShowTable((e.target as HTMLDetailsElement).open)}
              >
                <summary>
                  <span>
                    <b>{formatNumber(view.rows.length)} raw combination{view.rows.length === 1 ? "" : "s"}</b>{" "}
                    — the survey's own rows
                  </span>
                  <span className="scan-open">{showTable ? "hide" : "show"}</span>
                </summary>
                <p className="n">
                  {view.note} {view.presets_note ?? ""}
                </p>
                <div className="table-wrap scan-scroll">
                  <table className="data">
                    <thead>
                      <tr>
                        <th>MHz</th>
                        <th>SF</th>
                        <th>BW</th>
                        <th>Airframe</th>
                        <th className="num">Visits</th>
                        <th className="num">Hits</th>
                        <th className="num">Decoded</th>
                        <th className="num">CRC / hdr</th>
                        <th className="num">Timeouts</th>
                        <th className="num" title="The GetRssiInst level the arm landed on — the noise floor at that moment, not a frame level (fact 46)">
                          Armed at
                        </th>
                      </tr>
                    </thead>
                    <tbody>
                      {view.rows.slice(0, 400).map((r) => (
                        <Row key={`${r.freq_hz}:${r.sf}:${r.bw_khz}:${r.kind}`} r={r} />
                      ))}
                    </tbody>
                  </table>
                </div>
              </details>
            </section>
          ) : null}
        </>
      ) : null}

      <footer className="page-foot">
        <CircleAlert size={13} />
        <span>
          A quiet result is this run&rsquo;s sampling — never proof a preset is unused.
        </span>
      </footer>
    </>
  );
}

/** Why "preset activity" is empty — and the three reasons are not the same fact, so
 * the page does not round them into one. Nothing sampled is not the same
 * sentence as sampled-and-quiet. */
function emptyFound(scanning: boolean, presets: SurveyPreset[]): string {
  if (presets.length === 0) {
    return "This daemon answered no preset table, so this page has nothing to join — the raw combinations are still below.";
  }
  if (scanning) {
    return "Nothing detected yet. The loop is still walking the band; rows fill as it goes.";
  }
  if (presets.every((p) => p.visits === 0)) {
    return "No preset has been sampled yet — start a scan to walk the band. Until then nothing here is a verdict on what is out there.";
  }
  return "Every preset this run visited was quiet. That is this run's sample, not a verdict on what is out there — start a scan over a wider band before concluding anything.";
}

function Row({ r }: { r: SurveyRow }) {
  return (
    <tr className={r.decoded > 0 ? "scan-air" : undefined}>
      <td className="mono num">{mhz(r.freq_hz)}</td>
      <td className="mono num">{r.sf}</td>
      <td className="mono num">{bwWord(r.bw_khz)}</td>
      <td>{AIRFLOW[r.kind] ?? r.kind}</td>
      <td className="mono num">{formatNumber(r.visits)}</td>
      <td className="mono num">{formatNumber(r.hits)}</td>
      <td className="mono num">{formatNumber(r.decoded)}</td>
      <td className="mono num">
        {formatNumber(r.crc_err)} / {formatNumber(r.hdr_err)}
      </td>
      <td className="mono num">{formatNumber(r.timeouts)}</td>
      <td className="mono num">{r.last_rssi_dbm === null ? "not measured" : rssiDba(r.last_rssi_dbm)}</td>
    </tr>
  );
}
