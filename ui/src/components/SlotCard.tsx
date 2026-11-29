import { SignalHistogram } from "./SignalHistogram";
import { dutyPct, freqMHz, ms } from "../format";
import type { SlotRow } from "../api";

/** One slot's card: armed plan, counters, duty, and what the air has sounded like. */
export function SlotCard({ slot }: { slot: SlotRow }) {
  const duty = Math.min(100, (slot.duty_used_ms / Math.max(1, slot.duty_budget_ms)) * 100);
  const over = slot.duty_used_ms > slot.duty_budget_ms && slot.duty_budget_ms > 0;
  const { signal } = slot;
  const hasSignal = signal.samples > 0;

  return (
    <div className="card slot">
      <div className="slot-head">
        <div className="name">
          {slot.name}
          <small>{slot.protocol}</small>
        </div>
        <span className={`rx-dot${slot.active ? " on" : ""}`}>
          <span className="pulse" />
          {slot.active ? "RX" : "standby"}
        </span>
      </div>

      <div className="freq">{freqMHz(slot.freq_hz)} MHz</div>

      <div className="chips">
        <span className="chip">SF <b>{slot.sf}</b></span>
        <span className="chip"><b>{slot.bw_khz}</b> kHz</span>
        <span className="chip">CR <b>{slot.cr}</b></span>
        <span className="chip">LDRO <b>{slot.ldro}</b></span>
        <span className="chip">sync <b>0x{slot.sync_word.toString(16).toUpperCase().padStart(4, "0")}</b></span>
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
                ? "this slot's own `role` key — the rebroadcast window is drawn from it"
                : "no `role` on this slot, so it takes [relay] role"
            }
          >
            role <b>{slot.role.replace(/_/g, " ")}</b>
            {slot.role_source === "relay" ? " · plan" : ""}
          </span>
        ) : null}
      </div>

      <div className="slot-counters">
        <div className="cell"><div className="k">RX</div><div className="v">{slot.rx}</div></div>
        <div className="cell"><div className="k">TX</div><div className="v">{slot.tx}</div></div>
        <div className="cell"><div className="k">TX time</div><div className="v">{ms(slot.tx_ms)}</div></div>
      </div>

      <div>
        <div className={`duty-bar${over ? " over" : ""}`}><div style={{ width: `${duty}%` }} /></div>
        <div className="duty-label"><span>duty</span><span>{dutyPct(slot.duty_used_ms, slot.duty_budget_ms)}</span></div>
      </div>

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
          <div className="hist-label">no readings yet — passive: no sweep is run to get one</div>
        )}
      </div>
    </div>
  );
}
