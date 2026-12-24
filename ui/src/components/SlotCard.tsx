import { SignalHistogram } from "./SignalHistogram";
import { dutyPct, freqMHz, ms, period, protocolLabel, utilPct, utilWhy } from "../format";
import type { SlotRow, UsageRow } from "../api";

/** One identity entity assigned to a slot, flattened for the card. */
export interface SlotIdentity {
  id: string;
  kind: string;
  label: string;
  name: string | null;
  nodeId: string | null;
  enabled: boolean;
  armed: boolean;
}

/** One identity row in a slot card. Kept in one place so an unassigned
 * identity card can render the same fact without copying the markup. */
export function SlotIdentityRow({ identity }: { identity: SlotIdentity }) {
  return (
    <div className="slot-ident-row">
      <span
        className={`badge ${
          !identity.enabled ? "dim" : identity.armed ? "teal" : "amber"
        }`}
      >
        {!identity.enabled ? "disabled" : identity.armed ? "broadcasting" : "enabled · not broadcasting"}
      </span>
      <span className="slot-ident-text">
        <b>{identity.label}</b>
        {identity.name ? ` · ${identity.name}` : ""}
        {identity.nodeId ? (
          <>
            {" · "}
            <span className="mono">{identity.nodeId}</span>
          </>
        ) : null}
      </span>
    </div>
  );
}

/** One slot's card: armed plan, identity, counters, duty, and what the air has
 * sounded like. The identity block is what the `/slots` file assignment
 * carries; an unassigned identity is listed beside the slots, not here.
 *
 * Channel use is a **per-slot** figure — each slot is a different air, and a
 * plan-wide number would describe a channel that does not exist. It is shown
 * only when the caller supplies `usage` (the Overview does, from its
 * `/api/noise` poll; the `/slots` editor does not, because a draft plan has no
 * measurements). `null` means the daemon answered but this slot has no figure
 * yet: an em dash, never 0 %. */
export function SlotCard({
  slot,
  identities = [],
  usage,
  scan,
  windowS,
}: {
  slot: SlotRow;
  identities?: SlotIdentity[];
  /** `undefined` = not this surface; `null` = asked, nothing measured yet. */
  usage?: UsageRow | null;
  scan?: string;
  windowS?: number;
}) {
  const duty = Math.min(100, (slot.duty_used_ms / Math.max(1, slot.duty_budget_ms)) * 100);
  const over = slot.duty_used_ms > slot.duty_budget_ms && slot.duty_budget_ms > 0;
  const { signal } = slot;
  const hasSignal = signal.samples > 0;

  return (
    <div className="card slot">
      <div className="slot-head">
        <div className="name">
          {slot.name}
          <small>{protocolLabel(slot.protocol)}</small>
        </div>
        <span className={`rx-dot${slot.active ? " on" : ""}`}>
          <span className="pulse" />
          {slot.active ? "RX" : "standby"}
        </span>
      </div>

      <div className="freq">{freqMHz(slot.freq_hz)} MHz</div>

      <div className="slot-ident">
        <span className="slot-ident-label">Identity</span>
        {identities.length ? (
          <div className="slot-ident-list">
            {identities.map((identity) => (
              <SlotIdentityRow key={identity.id} identity={identity} />
            ))}
          </div>
        ) : (
          <span className="ident-absent">no identity assigned</span>
        )}
      </div>

      <div className="chips">
        <span className="chip">SF <b>{slot.sf}</b></span>
        <span className="chip"><b>{slot.bw_khz}</b> kHz</span>
        <span className="chip">CR <b>{slot.cr}</b></span>
        <span className="chip">LDRO <b>{slot.ldro}</b></span>
        <span className="chip">sync word <b>0x{slot.sync_word.toString(16).toUpperCase().padStart(4, "0")}</b></span>
        <span className="chip">preamble <b>{slot.preamble}</b></span>
        {slot.role ? (
          // Which role this air plays, and whether it was told to. MeshCore slots
          // answer no role at all, so no chip appears there: MeshCore has no
          // device roles, and printing the Meshtastic default it would ignore is
          // a claim the daemon never made.
          <span
            className="chip"
            title={
              slot.role_source === "slot"
                ? "this slot's role setting chooses the rebroadcast window"
                : "no slot role set, so it uses the default [relay] role"
            }
          >
            role <b>{slot.role.replace(/_/g, " ")}</b>
            {slot.role_source === "relay" ? " · default" : ""}
          </span>
        ) : null}
      </div>

      <div className="slot-counters">
        <div className="cell"><div className="k">RX</div><div className="v">{slot.rx}</div></div>
        <div className="cell"><div className="k">TX</div><div className="v">{slot.tx}</div></div>
        <div className="cell"><div className="k">TX airtime</div><div className="v">{ms(slot.tx_ms)}</div></div>
      </div>

      <div>
        <div className={`duty-bar${over ? " over" : ""}`}><div style={{ width: `${duty}%` }} /></div>
        <div className="duty-label"><span>duty cycle</span><span>{dutyPct(slot.duty_used_ms, slot.duty_budget_ms)}</span></div>
      </div>

      {usage === undefined ? null : (
        <div className="duty-label">
          <span>channel use</span>
          <span
            title={
              usage === null
                ? "no channel-use reading for this slot in the window yet"
                : `${windowS ? `${period(windowS)} window · ` : ""}${utilWhy(scan === "cad", usage.lower_bound)}`
            }
          >
            {utilPct(usage?.channel_util_pct, usage?.lower_bound)}
          </span>
        </div>
      )}

      <div className="signal-block">
        <div className="signal-row">
          <div className="rssi">{signal.rssi_last !== null ? <>{signal.rssi_last}<small> dBm</small></> : <small>—</small>}</div>
          <div className="snr">
            {signal.snr_last !== null ? `SNR ${signal.snr_last.toFixed(1)} dB` : "SNR —"}
            <br />
            <span className="hist-label">{signal.samples} samples</span>
          </div>
        </div>
        {hasSignal ? (
          <SignalHistogram hist={signal.rssi_hist} />
        ) : (
          <div className="hist-label">no signal readings yet — passive monitoring only</div>
        )}
      </div>
    </div>
  );
}
