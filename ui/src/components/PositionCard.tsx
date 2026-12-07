import { useCallback, useState } from "react";
import { AlertCircle, CheckCircle2, MapPin } from "lucide-react";
import {
  ApiError,
  postPosition,
  type Effective,
  type PositionSide,
  type PositionWrite,
} from "../api";
import { useToken } from "../context/TokenContext";
import { countdown, latLon, period, relative } from "../format";
import "../styles/position.css";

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
  const { token } = useToken();
  const file = effective?.position ?? null;
  const enabled = position?.enabled ?? file?.enabled ?? false;
  const armed = position?.armed ?? false;
  const busy = false;

  const [outcome, setOutcome] = useState<Outcome | null>(null);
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
      try {
        const res = await postPosition(token, body);
        reloadRef();
        setOutcome(describe(res));
        setEditing(false);
      } catch (e) {
        const msg = e instanceof ApiError ? e.message : (e as Error).message;
        setOutcome({ kind: "err", title: "Not written", lines: [msg] });
      }
    },
    [token, reloadRef],
  );

  const startEdit = () => {
    setLat(position?.lat != null ? String(position.lat) : file?.lat != null ? String(file.lat) : "");
    setLon(position?.lon != null ? String(position.lon) : file?.lon != null ? String(file.lon) : "");
    setAlt(position?.alt_m != null ? String(position.alt_m) : file?.alt_m != null ? String(file.alt_m) : "");
    setInterval(String(file?.interval_s ?? position?.interval_s ?? 3600));
    setPrecision(String(position?.precision_bits ?? file?.precision_bits ?? 32));
    setEditing(true);
    setOutcome(null);
  };

  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    const latN = Number(lat);
    const lonN = Number(lon);
    if (!Number.isFinite(latN) || !Number.isFinite(lonN)) {
      setOutcome({ kind: "err", title: "Not written", lines: ["lat and lon must both be numbers."] });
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
            : "This radio publishes no position — it is where the operator put it, not where a GPS says."}
        </span>
        <details className="inline-help">
          <summary>How this works</summary>
          <p className="n">
            A repeater has no GPS: the coordinates come from this file. Meshtastic gets a{" "}
            <code>POSITION_APP</code> packet on a timer whose floor is firmware&rsquo;s stationary one; MeshCore
            carries the same pair inside its signed advert app_data, which has no altitude field. Any edit takes
            effect at the next restart.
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
          <span className="chip">
            {enabled ? (
              <>
                every <b>{period(position?.interval_s ?? effective?.position?.effective_interval_s ?? 21960)}</b>
              </>
            ) : (
              <>
                <span className="ident-absent">off</span>
              </>
            )}
          </span>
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
          <span className="chip">
            {position?.sent != null ? (
              <>
                sent <b>{position.sent.toLocaleString()}</b>
              </>
            ) : null}
          </span>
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

      {outcome ? (
        <section className={`notice ${outcome.kind === "ok" ? "ok" : "err"}`} aria-live="polite">
          {outcome.kind === "ok" ? <CheckCircle2 size={16} /> : <AlertCircle size={16} />}
          <span>
            <b>{outcome.title}</b>
            {outcome.lines.map((l, i) => (
              <div key={i} style={{ marginTop: 6 }}>
                {l}
              </div>
            ))}
          </span>
        </section>
      ) : null}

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
            Degrees, −90..90 and −180..180. <code>0,0</code> is refused — it is firmware&rsquo;s all-zero
            &ldquo;no position&rdquo; and open water, not a fix. An interval under 21 960 s (6.1 h) is raised to it
            for a stationary node.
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

interface Outcome {
  kind: "ok" | "err";
  title: string;
  lines: string[];
}

function describe(res: {
  written: string | null;
  changed: boolean;
  restart_required: boolean;
}): Outcome {
  return {
    kind: "ok",
    title: res.changed ? "Config written" : "Nothing written",
    lines: [
      res.changed ? "Position written." : "Already said this — nothing written.",
      res.restart_required ? "Takes effect at the next restart." : "Already in effect.",
    ],
  };
}

/** Kept free of the component so the import of `PositionWrite` is the only place
 * a caller builds a body: `action` and the numeric fields are the whole shape. */
