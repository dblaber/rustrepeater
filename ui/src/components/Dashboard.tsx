import { Radio, ArrowDownUp, Antenna, Timer, Network, HeartPulse, GitBranch } from "lucide-react";
import { StatCard } from "./StatCard";
import { SlotCard } from "./SlotCard";
import { AirActivity } from "./AirActivity";
import { IdentityCard } from "./IdentityCard";
import { PositionCard } from "./PositionCard";
import { FirstRun } from "./FirstRun";
import { RunControls } from "./RunControls";
import { PageTitle } from "./PageTitle";
import { usePoll } from "../hooks/usePoll";
import { get, type BusView, type Effective, type RadioLink, type Status } from "../api";
import { useAuth } from "../context/AuthContext";
import { dutyPct, formatNumber, ms, period, uptime } from "../format";
import { useNow } from "../hooks/useNow";

function Row({ label, hint }: { label: string; hint?: string }) {
  return (
    <div className="section-title"><h2>{label}</h2>{hint ? <span className="hist-label">{hint}</span> : null}<span className="rule" /></div>
  );
}

export function Dashboard() {
  const credential = useAuth().version();
  const { data, error, refresh } = usePoll<Status>(() => get<Status>("/api/status"), 2000, [credential]);
  // Fabric-ness is a config fact, not a runtime one — ask the config once per
  // poll window rather than infer it from a slot count or a zero-valued counter.
  const { data: effective, refresh: refreshConfig } = usePoll<Effective>(
    () => get<Effective>("/api/config/effective"),
    5000,
    [credential],
  );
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
  // `identity.next_epoch` is a deadline on the *daemon's* clock, so a countdown
  // against the browser's can be wrong by whatever the two differ by — and a
  // countdown that reads "in 3 h" when the frame leaves in 40 s is worse than no
  // countdown, because it is checkable and wrong. `/api/status` answers `now`
  // from the same stamp it computed the deadline with, so that is the clock.
  const clock = data.now ?? now;

  return (
    <>
      <PageTitle
        title="Overview"
        summary={
          <>
            {data.radio && data.radio.trim().length > 2 ? `${data.radio} · ` : ""}
            {data.mode === "survey" ? "scanning" : data.monitor ? "monitoring" : "relaying"} · up{" "}
            {uptime(data.started, now)}
          </>
        }
      >
        {/* The run's end lives on the two pages that own it; the sidebar keeps
            only the mode switch and the live numbers. `destructive` is the flag
            that adds the Stop button to the shared run card. */}
        <RunControls destructive />
      </PageTitle>

      <FirstRun />

      <div className="stat-grid">
        {/* `events_this_run`, not `events`: the cursor carries every line the
            restored `[state]` tail brought back from earlier runs, which is how
            a card captioned "this run" came to print 54 182 beside a run that
            had heard 977 frames. A daemon older than the field answered only the
            cursor, so fall back to it — and say so rather than repeat the lie
            quietly. */}
        <StatCard
          k="Events"
          v={formatNumber(data.events_this_run ?? data.events)}
          n={
            data.events_this_run === undefined
              ? "log lines since the daemon started, or earlier — this daemon only answers the cursor"
              : "log lines this run has written"
          }
          tone="teal"
          icon={<Radio size={13} />}
        />
        <StatCard k="RX" v={formatNumber(stats.rx)} n={stats.mc_raw + Math.max(0, stats.rx - stats.mc_raw) > 0 ? `${stats.mc_raw} MeshCore · ${Math.max(0, stats.rx - stats.mc_raw)} Meshtastic` : "nothing heard yet"} icon={<Antenna size={13} />} />
        {/* The number is frames *on air*; the caption is the rest of the funnel,
            because hearing 977 frames and transmitting 244 is the question the
            card has to answer without a terminal. A relay withdrawn because
            another node put the packet on air first is a decision that produced
            no transmit, and until it was counted the decided total could not be
            reconciled at all. */}
        <StatCard
          k="TX"
          v={formatNumber(stats.relayed)}
          n={stats.tx_err + (stats.relay_cancelled ?? 0) + stats.dup + stats.skip > 0 ? `${stats.tx_err} failed · ${stats.relay_cancelled ?? 0} yielded to another node · ${stats.dup} duplicates · ${stats.skip} not ours to repeat` : "nothing on air yet"}
          tone="amber"
          icon={<ArrowDownUp size={13} />}
        />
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

      <Row label="Live activity" hint="heard and sent, live" />
      <AirActivity />

      <Row label="Slots" hint={`${data.slots.length} armed`} />
      <div className="slot-grid">
        {data.slots.map((slot) => <SlotCard key={slot.name} slot={slot} />)}
      </div>

      <Row label="Configured identity" hint="the two frames this radio identifies with" />
      <IdentityCard
        identity={data.identity}
        effective={effective}
        monitor={data.monitor}
        now={clock}
        reload={() => {
          refresh();
          refreshConfig();
        }}
      />

      {/* One broadcast table, armed or not. The gate used to be
          `data.identity?.position`, which is the **armed** schedule — so a file
          with no `[position]`, or one that is disabled, got no card, and the card
          is the only surface that can write that table. The control that enables a
          feature must not be gated on the feature already being on. What is left
          here is the honest case for hiding it: a daemon that answers neither half
          of the table at all, which is a daemon older than the view — and the row
          heading moves with the card so it never dangles over nothing. */}
      {data.identity?.position || effective?.position_file || effective?.position ? (
        <>
          <Row label="Fixed position" hint="where this radio says it is, and how often" />
          <PositionCard
            position={data.identity?.position}
            effective={effective}
            monitor={data.monitor}
            now={clock}
            reload={() => {
              refresh();
              refreshConfig();
            }}
          />
        </>
      ) : null}

      <Policy effective={effective} bus={data.mqtt} link={data.radio_link} now={clock} />
    </>
  );
}

/**
 * The armed plan. `/api/config/effective` reports every default the daemon
 * derived (dwell, preamble, sync word) plus the policy that decides whether a
 * frame gets repeated at all — the scan mode, the role, LBT, the MeshCore relay
 * and advert schedule. The dashboard used to read one key from it. Nothing here
 * is editable: the two write paths are the scan plan on /slots and the
 * candidate file on /config, and both end in `restart_required`. Shown as text
 * because an operator asking "why did it not repeat" needs to read the answer,
 * not infer it from a counter that stayed at zero.
 */
function Policy({
  effective,
  bus,
  link,
  now,
}: {
  effective: Effective | null;
  bus: { meshtastic: BusView; meshcore: BusView } | undefined;
  link?: RadioLink;
  now: number;
}) {
  if (!effective) return null;
  const relay = effective.mc_relay;
  const advert = effective.mc_advertise;
  const roles = roleSummary(effective);
  return (
    <>
      <Row label="Runtime policy" hint="what this run armed" />
      <div className="card pad">
        <table className="data facts">
          <tbody>
            <Fact
              k="Scan mode"
              v={
                effective.scan === "cad"
                  ? `CAD probe${
                      effective.cad
                        ? ` — ${effective.cad.symbols.join("/")} symbols, cycle ${Math.round(
                            effective.cad.cycle_ms,
                          )} ms (${effective.cad.fits ? "fits" : "too slow for"}) the shortest preamble`
                        : ""
                    }`
                  : "time-sliced RX dwell"
              }
              note={
                effective.scan === "cad"
                  ? "CAD hit arms the RX path; a miss costs one probe"
                  : "each slot listens for its dwell in turn"
              }
            />
            <Fact
              k="Plan cycle"
              v={`${effective.coverage?.cycle_ms ?? "—"} ms over ${effective.slots.length} slot(s)`}
              note={`modelled on a ${effective.coverage?.frame_bytes ?? 128} B frame — per-slot coverage is on /slots`}
            />
            <Fact k="Role" v={roles.v} note={roles.note} />
            <Fact
              k="LBT before TX"
              v={effective.lbt ? "on" : "off"}
              note={
                effective.lbt
                  ? `a busy channel defers the relay, forced after ${effective.lbt_force_ms} ms`
                  : "a queued relay transmits without probing the air first"
              }
            />
            <Fact
              k="RX window"
              v={effective.rx_timeout_s === 0 ? "continuous" : `${effective.rx_timeout_s} s per arm`}
              note="re-arms after each window expires"
            />
            <Fact
              k="MeshCore relay"
              v={
                relay?.enabled
                  ? `on — up to ${relay.max_hops} hops, ${
                      relay.same_slot ? "repeats on the air it heard" : "other slots only"
                    }, ${relay.contention ? "contention grid" : "fixed delay"}`
                  : "off"
              }
              note={
                relay?.enabled
                  ? relay.path_hash
                    ? `path stamp ${relay.path_hash} — peers resolve it to this node's id`
                    : "no path stamp — forwards are dropped"
                  : "decoded and counted, never re-transmitted"
              }
            />
            <Fact
              k="MeshCore adverts"
              v={
                advert?.enabled
                  ? `every ${period(advert.interval_s)} as “${advert.name ?? "?"}”`
                  : "off"
              }
              note={
                advert?.enabled
                  ? advert.slot
                    ? `from slot ${advert.slot}`
                    : "first MeshCore slot in the plan"
                  : "counted by peers but never named"
              }
            />
            <Fact
              k="Channels armed"
              v={
                effective.channels.length
                  ? effective.channels
                      .map(
                        (c) =>
                          `${c.name} — ${c.protocol === "meshcore" ? "MeshCore" : "Meshtastic"} ${
                            c.hash ? `hash ${c.hash}` : "key unreadable"
                          }`,
                      )
                      .join(", ")
                  : "none"
              }
              note="other channel hashes are counted, not decrypted"
            />
            {effective.fabric && effective.bridge ? (
              <Fact
                k="Cross-radio bridge"
                v={
                  effective.bridge.enabled
                    ? `on — Meshtastic ${effective.bridge.mt_shift ? "shifts" : "held"}${
                        effective.bridge.mt_require_channel ? ", same channel only" : ", any channel"
                      }; MeshCore ${effective.bridge.mc_shift ? "shifts" : "held"}`
                    : "off"
                }
                note={`radios ${effective.radios.join(", ")}`}
              />
            ) : null}
            {bus?.meshtastic ? (
              <BusFact air="Bus — Meshtastic" bus={bus.meshtastic} now={now} />
            ) : null}
            {bus?.meshcore ? (
              <BusFact air="Bus — MeshCore" bus={bus.meshcore} now={now} />
            ) : null}
            {link ? (
              <Fact
                k="Radio link"
                v={link.state === "lost" ? "LOST — adapter gone" : "up"}
                note={
                  link.state === "lost"
                    ? [
                        link.last_error,
                        link.note,
                        link.reconnect_attempts > 0
                          ? `${link.reconnect_attempts} reconnect attempt(s) so far`
                          : null,
                      ]
                        .filter(Boolean)
                        .join(" · ")
                    : link.last_error
                      ? `last loss: ${link.last_error}`
                      : undefined
                }
              />
            ) : null}
            <Fact
              k="Reachable at"
              v={
                effective.server_port === null
                  ? (effective.web_listen ?? "no web listener")
                  : `${effective.web_listen ?? "no web listener"} · companion 127.0.0.1:${effective.server_port}`
              }
              note={`state ${effective.state_path}${
                effective.monitor_only ? " · monitor run: every transmit is refused" : ""
              }`}
            />
          </tbody>
        </table>
      </div>
    </>
  );
}

/**
 * The bus row's second line: one short line assembled only from what the run
 * answered, so a refused start names no client id and an open socket names no
 * error it did not have.
 *
 * Which broker, how long the socket has been up (or the failure that ended it),
 * how many frames this session wrote — and `text on the bus` only where that
 * switch is on. Nothing else earns a clause.
 */
function busNote(bus: BusView, now: number): string {
  if (!bus.configured) return bus.note ?? "no bus state reported yet";
  const err = bus.last_error ? `last error: ${bus.last_error}` : null;
  // An open socket reports its age; a closed one reports why it closed. Those
  // are different questions and only one is ever askable at a time.
  const state = bus.connected
    ? bus.since_epoch
      ? `up ${uptime(bus.since_epoch, now)}`
      : null
    : err;
  return [
    bus.broker ?? "no broker",
    state,
    bus.connected && err ? err : null,
    bus.connected ? `${formatNumber(bus.publishes)} frames` : null,
    bus.plaintext ? "text on the bus" : null,
  ]
    .filter(Boolean)
    .join(" · ");
}

/** One bus row in the runtime-policy table. The bus is per airframe — one
 * `[mqtt]` table, two publisher sessions — so the overview answers twice
 * instead of showing one row that cannot say which airframe it described. */
function BusFact({ air, bus, now }: { air: string; bus: BusView; now: number }) {
  return (
    <Fact
      k={air}
      v={!bus.configured ? "off" : bus.connected ? "publishing" : "not connected"}
      note={busNote(bus, now)}
    />
  );
}

/**
 * One line about who rebroadcasts what. `[relay] role` used to be the whole
 * answer; a slot can now name its own, so the plan-wide value is only true when
 * every Meshtastic air agrees with it. A MeshCore slot is left out of the list
 * rather than shown with a Meshtastic role it would ignore — the daemon prints
 * none there either, which is why its row answers `null`.
 */
function roleSummary(eff: Effective): { v: string; note: string } {
  const plan = eff.role.replace(/_/g, " ");
  const pinned =
    eff.backoff_ms != null
      ? `relay delay pinned to ${eff.backoff_ms} ms`
      : "rebroadcast delay from the role's window and the arrival SNR";
  const mt = eff.slots.filter((s) => s.role);
  if (mt.length === 0)
    return {
      v: `${plan} — no Meshtastic air in this plan`,
      note: "MeshCore has no device roles; its forward delay is [mc_relay]",
    };
  const differ = mt.filter((s) => s.role !== eff.role);
  if (differ.length === 0)
    return {
      v: `${plan} — all ${mt.length} Meshtastic air${mt.length > 1 ? "s" : ""}`,
      note: pinned,
    };
  return {
    v: `${plan} except ${differ.map((s) => `${s.name} ${s.role!.replace(/_/g, " ")}`).join(", ")}`,
    note: `per-slot role set on /slots · ${pinned}`,
  };
}

function Fact({ k, v, note }: { k: string; v: string; note?: string }) {
  return (
    <tr>
      <th scope="row">{k}</th>
      <td>
        {v}
        {note ? <div className="hist-label">{note}</div> : null}
      </td>
    </tr>
  );
}
