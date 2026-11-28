import { Radio, ArrowDownUp, Antenna, Timer, Network, HeartPulse, GitBranch } from "lucide-react";
import { StatCard } from "./StatCard";
import { SlotCard } from "./SlotCard";
import { usePoll } from "../hooks/usePoll";
import { get, type Effective, type Status } from "../api";
import { useToken } from "../context/TokenContext";
import { dutyPct, formatNumber, ms, uptime } from "../format";
import { useNow } from "../hooks/useNow";

function Row({ label, hint }: { label: string; hint?: string }) {
  return (
    <div className="section-title"><h2>{label}</h2>{hint ? <span className="hist-label">{hint}</span> : null}<span className="rule" /></div>
  );
}

export function Dashboard() {
  const { token } = useToken();
  const { data, error } = usePoll<Status>(() => get<Status>("/api/status", token), 2000, [token]);
  // Fabric-ness is a config fact, not a runtime one — ask the config once per
  // poll window rather than infer it from a slot count or a zero-valued counter.
  const { data: effective } = usePoll<Effective>(() => get<Effective>("/api/config/effective", token), 5000, [token]);
  const now = useNow();

  if (error && !data) {
    return (
      <div className="card pad">
        <div className="empty">
          <div className="big">⚠</div>
          <b>Could not read the daemon</b>
          <p className="n">{error.message}</p>
          <p className="n">Is the daemon running with <code>[web] listen</code>? Check the <b>Config</b> page.</p>
        </div>
      </div>
    );
  }

  if (!data) {
    return <div className="stat-grid">{[...Array(6)].map((_, i) => <div key={i} className="stat" />)}</div>;
  }

  const stats = data.stats;
  const dutyPctRadio = dutyPct(data.duty.used_ms, data.duty.budget_ms);
  const isFabric = effective?.fabric ?? false;

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Overview</h1>
          <div className="sub">
            {data.radio} · {data.monitor ? "monitor (RX only)" : "relay run"} · up {uptime(data.started, now)}
          </div>
        </div>
      </div>

      <div className="stat-grid">
        <StatCard k="Events" v={formatNumber(data.events)} n="captured this run" tone="teal" icon={<Radio size={13} />} />
        <StatCard k="RX" v={formatNumber(stats.rx)} n={`${stats.mc_raw} MeshCore · ${Math.max(0, stats.rx - stats.mc_raw)} Meshtastic`} icon={<Antenna size={13} />} />
        <StatCard k="TX" v={formatNumber(stats.relayed)} n={`${stats.tx_err} failed · ${stats.dup} duplicates`} tone="amber" icon={<ArrowDownUp size={13} />} />
        <StatCard k="Neighbours" v={stats.neighbours} n={`${isFabric ? "fabric" : "single radio"}`} icon={<Network size={13} />} />
        <StatCard k="Duty used" v={dutyPctRadio} n={ms(data.duty.used_ms)} tone={data.duty.budget_ms > 0 && data.duty.used_ms / data.duty.budget_ms > 0.8 ? "amber" : undefined} icon={<Timer size={13} />} />
        <StatCard k="CRC errors" v={formatNumber(stats.crc_err)} n={`${stats.budget_drops} budget-blocked`} tone={stats.crc_err > 0 ? "red" : "blue"} icon={<HeartPulse size={13} />} />
      </div>

      {isFabric ? (
        <div className="notice">
          <GitBranch size={16} />
          <span>
            Fabric: this config runs multiple radios. Bridge offered{" "}
            <b>{stats.bridge_offer ?? 0}</b> frames —{" "}
            <b>{stats.bridge_tx ?? 0}</b> shifted · <b>{stats.bridge_drop ?? 0}</b> dropped.
          </span>
        </div>
      ) : null}

      <Row label="Slots" hint={`${data.slots.length} armed`} />
      <div className="slot-grid">
        {data.slots.map((slot) => <SlotCard key={slot.name} slot={slot} />)}
      </div>
    </>
  );
}
