import { useCallback, useRef, useState } from "react";
import { MapPin } from "lucide-react";
import {
  ApiError,
  postPosition,
  type Effective,
  type IdentityWriteResult,
  type PositionSide,
  type PositionWrite,
} from "../api";
import { countdown, latLon, period, relative } from "../format";
import "../styles/position.css";
import { IntervalPicker } from "./IntervalPicker";
import { restartLine, WriteOutcome, type WriteOutcomeProps } from "./WriteOutcome";

/**
 * `[position]`: the fixed coordinates this radio broadcasts.
 *
 * A host-side repeater has no GPS, so "where is this radio" is a config value,
 * not a measurement — and the card is built around that: it shows the pair the
 * daemon derived (in degrees, which is what a map plots), the interval firmware
 * actually applies, and lets the operator move either. The **two halves are
 * deliberately unequal**: a Meshtastic `POSITION_APP` frame is its own broadcast
 * on a timer, while a MeshCore advert carries the pair inside its signed
 * app_data and has no altitude field at all — so the MeshCore line says the
 * latter in words instead of showing a blank column.
 *
 * Everything on this card is a **file write** answering `restart_required`; the
 * schedule a run armed keeps running until then. That is the same rule the two
 * identity cards follow, for the same reason: the position also persists
 * `last_id`/`next_epoch` in `[state]`, and a mid-run restart of it would reset a
 * schedule peers dedup against.
 */
export function PositionCard({
  position,
  effective,
  monitor,
  now,
  reload,
}: {
  position: PositionSide | null | undefined;
  effective: Effective | null;
  monitor: boolean;
  now: number;
  reload: () => void;
}) {
  // The **file's** table is the editable half: `POST /api/config/position` writes
  // the file and the run keeps its armed schedule, so a card reading the armed one
  // would show the interval it started with after a successful write. `?? position`
  // is an older daemon that serves only the running table.
  const file = effective?.position_file ?? effective?.position ?? null;
  // What this run actually armed, so a write can name the cadence still running.
  const armedFile = effective?.position ?? null;
  const onAir = file?.effective_interval_s ?? position?.interval_s ?? null;
  // Firmware's stationary raise is a real difference between what the file says
  // and what peers receive, so it gets its own chip rather than being hidden by
  // whichever of the two numbers the card happens to have loaded.
  const raised = onAir != null && file?.interval_s != null && onAir !== file.interval_s;
  const enabled = position?.enabled ?? file?.enabled ?? false;
  const armed = position?.armed ?? false;
  // The state word needs the table's state *before* a write: a `set` carrying
  // `enabled: true` into an off table is an enable — the form's own comment says
  // a pair typed into an off table is the operator's whole point — and the box
  // should say "on", not "updated". A ref, because the write callback must not
  // close over a stale `enabled`.
  const enabledRef = useRef(enabled);
  enabledRef.current = enabled;
  // A write is in flight. This used to be a constant `false`, which left every
  // control on the card clickable during a write, so a double-click wrote the file
  // twice and a picker could be re-fired mid-round-trip.
  const [busy, setBusy] = useState(false);

  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);
  const [editing, setEditing] = useState(false);
  const [lat, setLat] = useState("");
  const [lon, setLon] = useState("");
  const [alt, setAlt] = useState("");
  const [interval, setInterval] = useState("");
  const [precision, setPrecision] = useState("");

  const reloadRef = useCallback(() => reload(), [reload]);

  const write = useCallback(
    async (body: PositionWrite) => {
      setOutcome(null);
      setBusy(true);
      const wasEnabled = enabledRef.current;
      try {
        const res = await postPosition(body);
        reloadRef();
        setOutcome(describe(res, wasEnabled));
        setEditing(false);
      } catch (e) {
        const msg = e instanceof ApiError ? e.message : (e as Error).message;
        setOutcome({ kind: "err", title: "Not written", line: msg });
      } finally {
        setBusy(false);
      }
    },
    [reloadRef],
  );

  const startEdit = () => {
    setLat(position?.lat != null ? String(position.lat) : file?.lat != null ? String(file.lat) : "");
    setLon(position?.lon != null ? String(position.lon) : file?.lon != null ? String(file.lon) : "");
    setAlt(position?.alt_m != null ? String(position.alt_m) : file?.alt_m != null ? String(file.alt_m) : "");
    // The file's cadence, then the served default. 3600 was the old `[position]`
    // default and is a cadence no fresh config arms any more, so prefilling it
    // would write a number the operator never chose.
    setInterval(String(file?.interval_s ?? file?.interval_default_s ?? position?.interval_s ?? 43200));
    setPrecision(String(position?.precision_bits ?? file?.precision_bits ?? 32));
    setEditing(true);
    setOutcome(null);
  };

  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    const latN = Number(lat);
    const lonN = Number(lon);
    if (!Number.isFinite(latN) || !Number.isFinite(lonN)) {
      setOutcome({ kind: "err", title: "Not written", line: "lat and lon must both be numbers" });
      return;
    }
    const body: PositionWrite = { action: "set", lat: latN, lon: lonN };
    const altN = Number(alt);
    if (alt.trim() !== "" && Number.isFinite(altN)) body.alt_m = Math.round(altN);
    const intN = Number(interval);
    if (Number.isFinite(intN) && intN > 0) body.interval_s = Math.round(intN);
    const precN = Number(precision);
    if (Number.isFinite(precN)) body.precision_bits = Math.round(precN);
    // Enabling in the same request is deliberate: a pair typed into an off
    // table is the operator's whole point, and a second click would be a
    // "nothing is happening" dead end.
    void write({ ...body, enabled: true });
  };

  if (!position && !file) {
    return null;
  }

  const due = countdown(position?.next_epoch, now);
  const mcPair = position?.meshcore ?? null;

  return (
    <div className="card pad">
      <div className="ident-intro">
        <span>
          {enabled
            ? "The coordinates this radio broadcasts, and how often."
            : "This radio publishes no position — a place the operator put it, not where a GPS says."}
        </span>
        <details className="inline-help">
          <summary>How this works</summary>
          <p className="n">
            A repeater has no GPS — the coordinates come from this file. Meshtastic sends{" "}
            <code>POSITION_APP</code> on a timer; MeshCore carries the same pair inside its signed
            advert app_data, which has no altitude field.
          </p>
        </details>
      </div>

      <div className="pos-facts">
        <div className="pos-pair">
          <MapPin size={14} />
          <span className="mono">{latLon(position?.lat)}</span>
          <span className="sep">,</span>
          <span className="mono">{latLon(position?.lon)}</span>
          {position?.alt_m != null ? (
            <span className="pos-alt">· {position.alt_m} m MSL</span>
          ) : (
            <span className="pos-alt ident-absent">· no altitude</span>
          )}
        </div>

        <div className="chips">
          {file?.interval_min_s != null && file.interval_max_s != null ? (
            // The file's cadence, edited here; `floor_s` is firmware's stationary
            // raise, so a value under it is written as asked and shown as raised.
            <IntervalPicker
              fileInterval={file.interval_s}
              runningInterval={position?.interval_s ?? armedFile?.interval_s ?? null}
              min_s={file.interval_min_s}
              max_s={file.interval_max_s}
              default_s={file.interval_default_s ?? 12 * 3600}
              floor_s={file.interval_floor_s}
              table="[position]"
              busy={busy}
              onWrite={(s) => void write({ action: "set", interval_s: s })}
            />
          ) : enabled ? (
            <span className="chip">
              every <b>{period(onAir ?? 21960)}</b>
            </span>
          ) : (
            <span className="chip">
              <span className="ident-absent">off</span>
            </span>
          )}
          {enabled && raised ? (
            // The number peers actually receive, said separately: the file's value
            // is what was written, this is what firmware broadcasts.
            <span className="chip" title="a stationary node is raised to firmware's own dedup interval">
              on air <b>{period(onAir as number)}</b>
            </span>
          ) : null}
          {position?.precision_bits != null ? (
            <span className="chip" title="bits of each coordinate kept; 32 is exact, 15 the public-channel cap">
              <b>{position.precision_bits}</b> bit{position.precision_bits === 1 ? "" : "s"}
            </span>
          ) : null}
          {position?.slot ? (
            <span className="chip">
              slot <b>{position.slot}</b>
            </span>
          ) : null}
          {/* The chip is conditional, not its content: with the card now showing
              an unarmed table, an inner ternary would paint an empty padded box. */}
          {position?.sent != null ? (
            <span className="chip">
              sent <b>{position.sent.toLocaleString()}</b>
            </span>
          ) : null}
          {/* Two reads of one clock, like the identity halves: when the last
              frame really left, and when the next is due. `last_epoch` is null
              only before the first send or on a file from before the field was
              persisted, which is a different fact from "never armed". */}
          <span className="chip">
            {position?.last_epoch ? (
              <>
                last sent <b>{relative(position.last_epoch, now)}</b>
              </>
            ) : (
              <>
                last sent <span className="ident-absent">{armed ? "no stamp recorded" : "—"}</span>
              </>
            )}
          </span>
          {due ? (
            <span className="chip">
              next <b>{due}</b>
            </span>
          ) : null}
        </div>

        {/* The two facts this card must not blur: an unarmed table is not a
            broken one, and a MeshCore advert has no altitude — a blank column
            would read as zero. */}
        {enabled && !armed ? (
          <p className="muted-note">
            {monitor
              ? "On in the file. Not armed: a monitor run never transmits."
              : "On in the file. Not armed on this run."}
          </p>
        ) : null}
        {mcPair ? (
          <p className="muted-note">
            MeshCore advert carries <span className="mono">{mcPair.lat_e6}</span>/
            <span className="mono">{mcPair.lon_e6}</span> × 1e6 (deg × 1e6) — a different scale from the
            Meshtastic pair, signed inside the advert.
          </p>
        ) : null}
        {position?.signed === false ? (
          <p className="muted-note">
            Unsigned frame: this run has no <code>[nodeinfo]</code> key. A signed <code>POSITION_APP</code> is
            what firmware accepts under a strict signature policy.
          </p>
        ) : null}
      </div>

      {outcome ? <WriteOutcome {...outcome} className="pos-outcome" /> : null}

      {editing ? (
        <form className="pos-form" onSubmit={submit}>
          <div className="pos-fields">
            <label className="field">
              Latitude
              <input
                className="input mono"
                type="text"
                inputMode="decimal"
                autoComplete="off"
                placeholder="37.7749"
                value={lat}
                onChange={(e) => setLat(e.target.value)}
              />
            </label>
            <label className="field">
              Longitude
              <input
                className="input mono"
                type="text"
                inputMode="decimal"
                autoComplete="off"
                placeholder="-122.4194"
                value={lon}
                onChange={(e) => setLon(e.target.value)}
              />
            </label>
            <label className="field">
              Altitude (m, optional)
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                placeholder="100"
                value={alt}
                onChange={(e) => setAlt(e.target.value)}
              />
            </label>
            <label className="field">
              Interval (s)
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={interval}
                onChange={(e) => setInterval(e.target.value)}
              />
            </label>
            <label className="field">
              Precision (1–32)
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={precision}
                onChange={(e) => setPrecision(e.target.value)}
              />
            </label>
          </div>
          <p className="muted-note">
            Degrees: −90..90, −180..180. <code>0,0</code> is refused — firmware&rsquo;s all-zero
            &ldquo;no position&rdquo;.
          </p>
          <div className="ident-actions">
            <button type="submit" className="btn primary" disabled={busy}>
              Save position
            </button>
            <button type="button" className="btn ghost" onClick={() => setEditing(false)}>
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <div className="ident-actions">
          {enabled ? (
            <button type="button" className="btn sm" onClick={startEdit}>
              <MapPin size={13} /> Edit position…
            </button>
          ) : (
            <button type="button" className="btn sm" onClick={startEdit}>
              <MapPin size={13} /> Set a fixed position…
            </button>
          )}
          {enabled ? (
            <button
              type="button"
              className="btn sm"
              onClick={() => void write({ action: "disable" })}
              disabled={busy}
            >
              Disable
            </button>
          ) : null}
          <span className="hist-label">writes the file · restart to arm it</span>
        </div>
      )}
    </div>
  );
}

/** The same shape as the identity card's box: the title names what the operator
 * touched and the state it is now in — `Position off` — because `Written
 * [position]` named a TOML key and said nothing about what moved. `wasEnabled`
 * is the table's state before the write, so a `set` that enabled an off table
 * reads as "on" rather than "updated". */
function describe(res: IdentityWriteResult, wasEnabled: boolean): WriteOutcomeProps {
  const plannedOff = res.planned && res.planned.enabled === false;
  const state = !res.changed
    ? "unchanged"
    : plannedOff || res.action === "disable"
      ? "off"
      : res.action === "enable" || (!wasEnabled && res.action === "set")
        ? "on"
        : "updated";
  return {
    kind: "ok",
    title: `Position ${state}`,
    line:
      res.note ?? (res.changed ? restartLine(res.restart_required) : "the file already said this"),
    warnings: res.warnings ?? [],
    wrote: res.written ?? null,
    backup: res.backup ?? null,
  };
}

/** Kept free of the component so the import of `PositionWrite` is the only place
 * a caller builds a body: `action` and the numeric fields are the whole shape. */
