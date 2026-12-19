import { type ReactNode } from "react";
import { AlertTriangle, ArrowRight, CircleSlash, Info, Send } from "lucide-react";
import {
  type Effective,
  type IdentitySide,
  type IdentityView,
  type McAdvertiseView,
  type NodeInfoView,
  type PositionFileView,
  type PositionSide,
} from "../api";
import { countdown, latLon, period, relative } from "../format";
import { useRoute } from "../router";
import { intervalLabel } from "./IntervalPicker";
import "../styles/identity.css";

function notArmedReason(monitor: boolean, fabric: boolean): string {
  if (monitor) return "receive-only mode never transmits";
  if (fabric) return "another radio owns this slot";
  return "enabled in the file, but not broadcasting in this run";
}

/** One labelled row of the identity block. A null value is always given a
 * sentence, never a dash: a dash in a table of numbers reads as a zero. */
function Line({ k, children }: { k: string; children: ReactNode }) {
  return (
    <div className="ident-line">
      <span className="k">{k}</span>
      <span className="v">{children}</span>
    </div>
  );
}

/* ── the read-only summary the Overview renders ────────────────────────────── */

/**
 * The identity area since the split: three read-only halves — the MeshCore
 * advert, the Meshtastic nodeinfo and the fixed position — and one button to
 * the page that edits them. Nothing here writes: no picker, no name field, no
 * toggle.
 *
 * The values are the **armed** ones — what this run broadcasts — and the badge
 * carries the run's truth (off / on · not armed / on). A half whose engine view
 * is absent says `no identity block` and shows the file's table marked as
 * file-only, because presenting the file's value as the run's is the exact
 * confusion the two halves must never fall into. Nulls are short tags, never
 * sentences: the explanations live on the Identities page.
 */
export function IdentitySummary({
  identity,
  effective,
  monitor,
  now,
}: {
  identity: IdentityView | null | undefined;
  effective: Effective | null;
  monitor: boolean;
  now: number;
}) {
  const { navigate } = useRoute();
  const mc = identity?.meshcore ?? null;
  const mt = identity?.meshtastic ?? null;
  const fabric = effective?.fabric ?? false;
  // The file's half is the fallback where an engine view is missing — a daemon
  // older than the table — and is never presented as the run's.
  const mcFile = effective?.mc_advertise_file ?? effective?.mc_advertise ?? null;
  const mtFile = effective?.nodeinfo_file ?? effective?.nodeinfo ?? null;
  // The position half is gated the way the Overview's old section was: a daemon
  // that answers neither half of the table gets no half, rather than a half
  // claiming "off" about a table it never described.
  const posFile = effective?.position_file ?? effective?.position ?? null;
  const showPosition = identity?.position != null || posFile != null;

  return (
    <div className="card pad">
      <div className="ident-intro">
        <span>The names, broadcast intervals and position this radio uses.</span>
      </div>

      <div className="ident-grid">
        <AirHalf
          title="MeshCore adverts"
          table="[mc_advertise]"
          side={mc}
          file={mcFile}
          monitor={monitor}
          fabric={fabric}
          now={now}
        />
        <AirHalf
          title="Meshtastic nodeinfo"
          table="[nodeinfo]"
          side={mt}
          file={mtFile}
          monitor={monitor}
          fabric={fabric}
          now={now}
        />
        {showPosition ? (
          <PositionHalf
            position={identity?.position}
            file={posFile}
            monitor={monitor}
            now={now}
          />
        ) : null}
      </div>

      <div className="ident-actions" style={{ marginTop: 16 }}>
        <button type="button" className="btn sm" onClick={() => navigate("/identities")}>
          <ArrowRight size={13} /> Manage identities
        </button>
      </div>
    </div>
  );
}

/** One identity frame's half: the run's badge, the name peers see, and the
 * chips that answer when it leaves, from where, and whether it has. */
function AirHalf({
  title,
  table,
  side,
  file,
  monitor,
  fabric,
  now,
}: {
  title: string;
  table: string;
  side: IdentitySide | null;
  file: McAdvertiseView | NodeInfoView | null;
  monitor: boolean;
  fabric: boolean;
  now: number;
}) {
  // One prop carries either table's view, so the two are separated by the key
  // only one of them has — the same narrowing the editable half above uses.
  const mtFile = file && "long_name" in file ? file : null;
  const mcFile = file && "type" in file ? file : null;
  const enabled = side ? side.enabled : (file?.enabled ?? false);
  const armed = side ? side.armed : false;
  const name = side?.name ?? mtFile?.long_name ?? mcFile?.name ?? null;
  // `[device] name` standing in for a name this table authored: the provenance
  // stays, because presenting the inherited one as authored is a claim the
  // config never made.
  const fromDevice = mtFile?.name_from_device === true;
  const next = countdown(side?.next_epoch, now);
  // The run's cadence is the fact this summary states; the file's number is
  // the Identities page's subject and its picker's.
  const interval = side?.interval_s ?? file?.interval_s ?? null;
  const slot = side?.slot ?? null;

  return (
    <section className="ident-half" aria-label={title}>
      <div className="ident-head">
        <div className="ident-title">
          {title}
          <small>{table}</small>
        </div>
        <SummaryBadge hasView={!!side} enabled={enabled} armed={armed} />
      </div>

      <div>
        <div className="ident-name">
          {name ? name : <span className="ident-absent">{nameTag(enabled)}</span>}
        </div>
        {name && fromDevice ? <div className="hist-label">from [device] name</div> : null}
      </div>

      {!side ? (
        <p className="muted-note">saved in the file — running status not reported.</p>
      ) : enabled && !armed ? (
        <p className="muted-note">{notArmedReason(monitor, fabric)}</p>
      ) : null}

      <div className="chips">
        <span className="chip">
          interval{" "}
          {interval !== null ? (
            <b>{intervalLabel(interval)}</b>
          ) : (
            <span className="ident-absent">not reported</span>
          )}
        </span>
        <span className="chip">
          slot{" "}
          {slot ? (
            <b>{slot}</b>
          ) : (
            <span className="ident-absent">{slotTag(!!side, enabled)}</span>
          )}
        </span>
        {side ? (
          <>
            <span className="chip">
              broadcasts <b>{side.sent.toLocaleString()}</b>{" "}
              <span className="ident-qual">{side.armed ? "this run" : "not broadcasting this run"}</span>
            </span>
            <span className="chip">
              last broadcast{" "}
              {side.last_epoch ? (
                <b>{relative(side.last_epoch, now)}</b>
              ) : (
                <span className="ident-absent">{side.armed ? "no send time recorded" : "—"}</span>
              )}
            </span>
            <span className="chip">
              next broadcast{" "}
              {next ? (
                <b>{next}</b>
              ) : (
                <span className="ident-absent">{nextTag(enabled, armed)}</span>
              )}
            </span>
          </>
        ) : null}
      </div>

      <div className="ident-lines">
        <Line k="node ID">
          {side?.node_id ? (
            <span className="mono">{side.node_id}</span>
          ) : (
            <span className="ident-absent">{nodeIdTag(enabled)}</span>
          )}
        </Line>
      </div>
    </section>
  );
}

/** The fixed position's half: the pair the run broadcasts, the interval peers
 * receive, and the same chip vocabulary as the identity halves. */
function PositionHalf({
  position,
  file,
  monitor,
  now,
}: {
  position: PositionSide | null | undefined;
  file: PositionFileView | null;
  monitor: boolean;
  now: number;
}) {
  const enabled = position?.enabled ?? file?.enabled ?? false;
  const armed = position?.armed ?? false;
  const lat = position?.lat ?? null;
  const lon = position?.lon ?? null;
  const hasPair = lat != null && lon != null;
  // What peers actually receive: the run's on-air interval, or — with no engine
  // view — the file's derived one. The two differ from the file's own number
  // whenever firmware's stationary raise applies, which the chip's title says.
  const onAir = position?.interval_s ?? file?.effective_interval_s ?? null;
  const raised = file?.interval_s != null && onAir != null && file.interval_s !== onAir;
  const next = countdown(position?.next_epoch, now);

  return (
    <section className="ident-half" aria-label="Fixed position">
      <div className="ident-head">
        <div className="ident-title">
          Fixed position
          <small>[position]</small>
        </div>
        <SummaryBadge hasView enabled={enabled} armed={armed} />
      </div>

      <div className="ident-name">
        {hasPair ? (
          <span className="mono">
            {latLon(lat)}, {latLon(lon)}
          </span>
        ) : (
          <span className="ident-absent">{enabled ? "no position" : "disabled"}</span>
        )}
      </div>

      {enabled && !armed ? (
        <p className="muted-note">{notArmedReason(monitor, false)}</p>
      ) : null}

      <div className="chips">
        <span
          className="chip"
          title={raised ? "raised to firmware's stationary dedup interval" : undefined}
        >
          broadcast interval{" "}
          {!enabled ? (
            <span className="ident-absent">disabled</span>
          ) : !armed ? (
            <span className="ident-absent">not broadcasting</span>
          ) : onAir != null ? (
            <b>{period(onAir)}</b>
          ) : (
            <span className="ident-absent">not reported</span>
          )}
        </span>
        <span className="chip">
          slot{" "}
          {position?.slot ? (
            <b>{position.slot}</b>
          ) : (
            <span className="ident-absent">{slotTag(!!position, enabled)}</span>
          )}
        </span>
        {position ? (
          <>
            {position.sent != null ? (
              <span className="chip">
                sent <b>{position.sent.toLocaleString()}</b>
              </span>
            ) : null}
            <span className="chip">
              last broadcast{" "}
              {position.last_epoch ? (
                <b>{relative(position.last_epoch, now)}</b>
              ) : (
                <span className="ident-absent">{armed ? "no send time recorded" : "—"}</span>
              )}
            </span>
            <span className="chip">
              next broadcast{" "}
              {next ? <b>{next}</b> : <span className="ident-absent">{nextTag(enabled, armed)}</span>}
            </span>
          </>
        ) : null}
      </div>
    </section>
  );
}

/** The run's truth about one schedule, in the badge vocabulary the editable
 * card uses: no view to ask, off, on but unable to transmit, or on. */
function SummaryBadge({
  hasView,
  enabled,
  armed,
}: {
  hasView: boolean;
  enabled: boolean;
  armed: boolean;
}) {
  if (!hasView)
    return (
      <span className="badge dim">
        <Info size={11} /> running status not reported
      </span>
    );
  if (!enabled)
    return (
      <span className="badge dim">
        <CircleSlash size={11} /> disabled
      </span>
    );
  if (!armed)
    return (
      <span className="badge amber">
        <AlertTriangle size={11} /> enabled · not broadcasting
      </span>
    );
  return (
    <span className="badge teal">
      <Send size={11} /> broadcasting
    </span>
  );
}

/* ── the short tags a summary null wears ───────────────────────────────────── */

/** One short tag per absence. The editable card's absence sentences ("no slot
 * until this run arms it") explained a blocked operator; a summary chip only
 * names the fact, and the Identities page carries the why. */
function nameTag(enabled: boolean): string {
  return enabled ? "no name" : "disabled";
}

function slotTag(hasView: boolean, enabled: boolean): string {
  if (!enabled) return "disabled";
  if (!hasView) return "unknown";
  return "not assigned";
}

function nextTag(enabled: boolean, armed: boolean): string {
  if (!enabled) return "disabled";
  if (!armed) return "not broadcasting";
  return "not scheduled";
}

function nodeIdTag(enabled: boolean): string {
  return enabled ? "unknown" : "disabled";
}
