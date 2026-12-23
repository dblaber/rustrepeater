import { useCallback, useState } from "react";
import { Radio, ArrowDownUp, Antenna, Timer, Network, HeartPulse, GitBranch, Gauge } from "lucide-react";
import { StatCard } from "./StatCard";
import { SlotCard, SlotIdentityRow, type SlotIdentity } from "./SlotCard";
import { AirActivity } from "./AirActivity";
import { PhyFailureDialog } from "./PhyFailureDialog";
import { FirstRun } from "./FirstRun";
import { RunControls } from "./RunControls";
import { PageTitle } from "./PageTitle";
import { usePoll } from "../hooks/usePoll";
import {
  get,
  getNoise,
  getPhyFailures,
  type BusView,
  type ConditionView,
  type Effective,
  type IdentityEntity,
  type IdentitySide,
  type IdentityView,
  type PhyFailuresData,
  type RadioLink,
  type Status,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { buildLine, dutyPct, formatNumber, ms, period, uptime, utilPct } from "../format";
import { useNow } from "../hooks/useNow";

function Row({ label, hint }: { label: string; hint?: string }) {
  return (
    <div className="section-title"><h2>{label}</h2>{hint ? <span className="hist-label">{hint}</span> : null}<span className="rule" /></div>
  );
}

function identityKindLabel(kind: string): string {
  switch (kind) {
    case "mc_advertise":
      return "MeshCore advert";
    case "nodeinfo":
      return "Meshtastic nodeinfo";
    case "position":
      return "Fixed position";
    default:
      return "Identity";
  }
}

/** The identity entity flattened into what a slot card shows. The run's armed
 * `IdentitySide` carries the truthful `armed` state; the file's entity carries
 * the resolved slot and a key-derived node id. */
function slotIdentityOf(
  entity: IdentityEntity,
  side: IdentitySide | undefined,
  view: IdentityView | null | undefined,
): SlotIdentity {
  const isPosition = entity.kind === "position";
  return {
    id: entity.id,
    kind: entity.kind,
    label: identityKindLabel(entity.kind),
    name: isPosition
      ? null
      : entity.name ?? entity.long_name ?? side?.name ?? null,
    nodeId: entity.node_id ?? side?.node_id ?? null,
    enabled: entity.enabled,
    armed: isPosition ? (view?.position?.armed ?? false) : (side?.armed ?? false),
  };
}

function identitySlot(
  entity: IdentityEntity,
  side: IdentitySide | undefined,
  view: IdentityView | null | undefined,
): string | null {
  if (entity.kind === "position") return view?.position?.slot ?? entity.slot ?? null;
  return side?.slot ?? entity.slot ?? null;
}

/** The identities a slot carries on this run. `effective.identities` is the
 * configured shape; `/api/status`'s identity items supply the armed truth.
 * The resolved slot is the engine's, not a second derivation this page makes
 * from a name. */
function identitiesForSlot(
  slotName: string,
  effective: Effective | null,
  view: IdentityView | null | undefined,
): SlotIdentity[] {
  const entities = effective?.identities;
  if (entities == null) {
    // Older daemon: fall back to the engine's own rows, which still carry id,
    // node id and resolved slot.
    return (view?.items ?? [])
      .filter((side) => side.slot === slotName && side.id)
      .map((side) => ({
        id: side.id as string,
        kind: side.kind ?? "nodeinfo",
        label: identityKindLabel(side.kind ?? "nodeinfo"),
        name: side.name ?? null,
        nodeId: side.node_id ?? null,
        enabled: side.enabled,
        armed: side.armed,
      }));
  }
  return entities
    .map((entity) => {
      const side = view?.items?.find((item) => item.id === entity.id);
      return { entity, side, slot: identitySlot(entity, side, view) };
    })
    .filter(({ slot }) => slot === slotName)
    .map(({ entity, side }) => slotIdentityOf(entity, side, view));
}

/** Identities that are configured but no slot carries. They stay visible on
 * the Overview rather than disappearing from a page that is now slot-shaped. */
function unassignedIdentities(
  effective: Effective | null,
  view: IdentityView | null | undefined,
  slots: Status["slots"],
): SlotIdentity[] {
  const entities = effective?.identities;
  if (entities == null) return [];
  const names = new Set(slots.map((slot) => slot.name));
  return entities
    .map((entity) => {
      const side = view?.items?.find((item) => item.id === entity.id);
      return { entity, side, slot: identitySlot(entity, side, view) };
    })
    .filter(({ slot }) => !slot || !names.has(slot))
    .map(({ entity, side }) => slotIdentityOf(entity, side, view));
}

function UnassignedIdentities({ identities }: { identities: SlotIdentity[] }) {
  if (identities.length === 0) return null;
  return (
    <section className="card slot slot-unassigned">
      <div className="slot-head">
        <div className="name">
          Not assigned to a slot
          <small>configured identities</small>
        </div>
      </div>
      <div className="slot-ident">
        <span className="slot-ident-label">identity</span>
        <div className="slot-ident-list">
          {identities.map((identity) => (
            <SlotIdentityRow key={identity.id} identity={identity} />
          ))}
        </div>
      </div>
      <p className="hist-label">Assign on Slots</p>
    </section>
  );
}

/** The busiest air in the plan, as a channel-utilization figure.
 *
 * Utilization is a per-slot number: each slot is a different air, and a plan
 * that visits three of them is not listening to three channels at once, so a
 * plan-wide sum would describe a channel that does not exist. The busiest slot
 * is what answers the question Meshtastic's own `channelUtilizationPercent`
 * answers — how loaded is this channel — and it names which air that is.
 *
 * A slot that answers nothing at all (a dwell plan that has not watched this air
 * since the window opened) is skipped rather than treated as quiet: an
 * unmeasured air is not a silent one.
 */
function busiestAir(
  slots: ConditionView["slots"],
): { slot: string; pct: number; lower: boolean } | null {
  let best: { slot: string; pct: number; lower: boolean } | null = null;
  for (const row of slots) {
    const pct = row.usage.channel_util_pct;
    if (typeof pct !== "number" || !Number.isFinite(pct)) continue;
    if (!best || pct > best.pct) best = { slot: row.slot, pct, lower: row.usage.lower_bound === true };
  }
  return best;
}

export function Dashboard({ onShowBuild }: { onShowBuild: () => void }) {
  const credential = useAuth().version();
  // Neither poll needs a manual refresh any more: the identity cards that
  // asked for one after a write are gone, and the run's truth arrives on the
  // next tick of the same poll.
  const { data, error } = usePoll<Status>(() => get<Status>("/api/status"), 2000, [credential]);
  // Fabric-ness is a config fact, not a runtime one — ask the config once per
  // poll window rather than infer it from a slot count or a zero-valued counter.
  const { data: effective } = usePoll<Effective>(
    () => get<Effective>("/api/config/effective"),
    5000,
    [credential],
  );
  // The CRC card's top-source line reads the same tally the viewer's panel
  // shows; `n=1` keeps the payload small and the tally is ring-wide anyway.
  const { data: phy } = usePoll<PhyFailuresData>(() => getPhyFailures(1), 5000, [credential]);
  // Channel conditions are read once for the whole page: the channel-use card and
  // the brief inside Live activity are both served from this poll, so the two
  // cannot disagree about the same window. It is slower than the counter poll on
  // purpose — the daemon's rings hold one row a second, so asking more often
  // cannot learn more — and `window_s` is left out so the answer is the daemon's
  // own default window, which is the period the brief prints in its own header.
  const noise = usePoll<ConditionView>(() => getNoise(), 10000, [credential]);
  const now = useNow();
  const [phyOpen, setPhyOpen] = useState(false);
  const closePhy = useCallback(() => setPhyOpen(false), []);

  if (error && !data) {
    return (
      <div className="card pad">
        <div className="empty">
          <div className="big">⚠</div>
          <b>Could not read the daemon</b>
          <p className="n">{error.message}</p>
          <p className="n">Check that the daemon runs with <code>[web] listen</code>.</p>
        </div>
      </div>
    );
  }

  if (!data) {
    return <div className="stat-grid">{[...Array(7)].map((_, i) => <div key={i} className="stat" />)}</div>;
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
  const phyTop = phy?.sources?.[0];
  const air = noise.data ? busiestAir(noise.data.slots) : null;
  // `lower_bound` is the daemon's own answer to "is this figure a floor": true
  // when a dwell plan did not watch or transmit for the whole window, and always
  // true under CAD, which samples the air instead of listening to it. Saying so
  // is the difference between "this channel is quiet" and "we have not looked
  // much" — and the second is what a repeater that visits three airs reports.
  // The note's marker must mirror the number: `utilPct` drops `≥` at zero, and a
  // `· floor` beside `0.0 %` would describe a marker the value does not carry.
  const airFloor = Boolean(air?.lower && air.pct > 0);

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
          k="Log lines"
          v={formatNumber(data.events_this_run ?? data.events)}
          n={
            data.events_this_run === undefined
              ? "may include earlier runs"
              : "written this run"
          }
          tone="teal"
          icon={<Radio size={13} />}
        />
        <StatCard
          k="RX"
          v={formatNumber(stats.rx)}
          n={
            stats.rx > 0
              ? `${Math.max(0, stats.rx - stats.mc_raw)} Meshtastic · ${stats.mc_raw} MeshCore`
              : "no packets heard yet"
          }
          icon={<Antenna size={13} />}
        />
        {/* The number is frames *on air*; the caption is the rest of the funnel,
            because hearing 977 frames and transmitting 244 is the question the
            card has to answer without a terminal. A relay withdrawn because
            another node put the packet on air first is a decision that produced
            no transmit, and until it was counted the decided total could not be
            reconciled at all. */}
        <StatCard
          k="TX"
          v={formatNumber(stats.relayed)}
          n={
            stats.tx_err + (stats.relay_cancelled ?? 0) + stats.dup + stats.skip > 0
              ? `${stats.tx_err} failed · ${stats.relay_cancelled ?? 0} cancelled (another node sent it first) · ${stats.dup} duplicates · ${stats.skip} not ours to relay`
              : "no transmissions yet"
          }
          tone="amber"
          icon={<ArrowDownUp size={13} />}
        />
        <StatCard k="Nodes" v={stats.neighbours} n={isFabric ? "multiple radios" : "one radio"} icon={<Network size={13} />} />
        {/* Channel utilization, the Meshtastic arithmetic (heard + TX airtime over
            the window), for the busiest air in the plan. It is a separate fact from
            the duty-cycle card above: that counts this radio's own transmit budget,
            this one how loaded the channel is — what we heard included. */}
        <StatCard
          k="Channel use"
          v={air ? utilPct(air.pct, airFloor) : "—"}
          n={
            air
              ? `${air.slot} · busiest air${airFloor ? " · floor" : ""}`
              : noise.error
                ? "channel read failed"
                : noise.data
                  ? "nothing watched in this window"
                  : "reading…"
          }
          icon={<Gauge size={13} />}
        />
        <StatCard
          k="Duty cycle"
          v={dutyPctRadio}
          n={`${ms(data.duty.used_ms)} · ${stats.budget_drops} blocked by duty budget`}
          tone={data.duty.budget_ms > 0 && data.duty.used_ms / data.duty.budget_ms > 0.8 ? "amber" : undefined}
          icon={<Timer size={13} />}
        />
        <StatCard
          k="CRC/header failures"
          v={formatNumber(stats.crc_err)}
          n={
            phyTop
              ? `top source: ${phyTop.name ?? phyTop.from} · ${phyTop.count} · view`
              : "bad LoRa CRC or header · view"
          }
          tone={stats.crc_err > 0 ? "red" : "blue"}
          icon={<HeartPulse size={13} />}
          onClick={() => setPhyOpen(true)}
          ariaLabel="View recent LoRa CRC and header failures"
        />
      </div>

      {isFabric ? (
        <div className="notice">
          <GitBranch size={16} />
          <span>
            Radio bridge: <b>{stats.bridge_offer ?? 0}</b> packets received ·{" "}
            <b>{stats.bridge_tx ?? 0}</b> sent · <b>{stats.bridge_drop ?? 0}</b> not sent.
          </span>
        </div>
      ) : null}

      <Row label="Live activity" hint="heard and sent, live" />
      <AirActivity noise={noise} />

      <Row
        label="Slots & identities"
        hint={`${data.slots.length} configured · each slot shows its identities`}
      />
      <div className="slot-grid">
        {data.slots.map((slot) => (
          <SlotCard
            key={slot.name}
            slot={slot}
            identities={identitiesForSlot(slot.name, effective, data.identity)}
          />
        ))}
        <UnassignedIdentities
          identities={unassignedIdentities(effective, data.identity, data.slots)}
        />
      </div>

      <Policy effective={effective} bus={data.mqtt} link={data.radio_link} now={clock} build={data} onShowBuild={onShowBuild} identity={data.identity} />
      <PhyFailureDialog open={phyOpen} onClose={closePhy} />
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
  build,
  onShowBuild,
  identity,
}: {
  effective: Effective | null;
  bus: { meshtastic: BusView; meshcore: BusView } | undefined;
  link?: RadioLink;
  now: number;
  /** What the binary itself is — version, build commit, release tag, and the
   * rustmesh family it links — read from the same `/api/status` poll
   * the rest of this page uses. */
  build: Pick<Status, "version" | "commit" | "tag" | "libs">;
  /** Opens the shared build dialog; the Build row is the Overview's copy of
   * the sidebar foot's version line. */
  onShowBuild: () => void;
  /** The run's armed identity view, for the adverts row: a row-based advert
   * lives in no legacy table, so `effective.mc_advertise` alone reported "off"
   * over a run that was advertising (operator report, 2026-12-20). */
  identity?: IdentityView | null;
}) {
  if (!effective) return null;
  const relay = effective.mc_relay;
  // The resolved answer first: the daemon serves `active` (any MeshCore slot
  // relaying — the engine's own resolver). `enabled !== false` is the fallback
  // for a daemon older than that field, and it reads the table key — which says
  // "off" over a slot that opted in (the operator's 2026-12-20 report).
  const relayOn = relay ? (relay.active ?? relay.enabled !== false) : false;
  const advert = effective.mc_advertise;
  const roles = roleSummary(effective);
  // The adverts fact, in the order the truths arrive: the run's own armed
  // advert first, then an enabled identity no slot carries (dormant — the
  // engine arms no scheduler for it, so it is in neither view above), then
  // the legacy table for a daemon older than the field.
  const mcSide = identity?.meshcore ?? null;
  const mcEntity = (effective.identities ?? []).find(
    (e) => e.kind === "mc_advertise" && e.enabled,
  );
  let advertV: string;
  let advertNote: string;
  if (mcSide?.armed) {
    advertV = `every ${period(mcSide.interval_s)} as “${mcSide.name ?? "?"}”`;
    advertNote = mcSide.slot ? `from slot ${mcSide.slot}` : "no slot resolved";
  } else if (mcSide?.enabled && !mcSide.slot) {
    advertV = "on · not assigned";
    advertNote = "enabled, but no slot carries it — assign it on Slots";
  } else if (mcSide?.enabled) {
    advertV = "on · not broadcasting";
    advertNote = "enabled, but this run does not transmit it";
  } else if (mcEntity) {
    advertV = "on · not assigned";
    advertNote = `“${mcEntity.name ?? "?"}” is enabled, but no slot carries it — assign it on Slots`;
  } else if (advert?.enabled) {
    advertV = `every ${period(advert.interval_s)} as “${advert.name ?? "?"}”`;
    advertNote = advert.slot ? `from slot ${advert.slot}` : "first MeshCore slot in the plan";
  } else {
    advertV = "off";
    advertNote = "no advert — peers cannot learn this node's name";
  }
  return (
    <>
      <Row label="Runtime info" hint="what this run is using" />
      <div className="card pad">
        <table className="data facts">
          <tbody>
            <Fact
              k="Scan mode"
              v={
                effective.scan === "cad"
                  ? `CAD probe${
                      effective.cad
                        ? ` · ${effective.cad.symbols.join("/")} sym · ${Math.round(
                            effective.cad.cycle_ms,
                          )} ms · ${effective.cad.fits ? "fits" : "too slow"}`
                        : ""
                    }`
                  : "time-sliced receive windows"
              }
              note={effective.scan === "cad" ? "a CAD hit starts receiving; a miss costs one probe" : undefined}
            />
            <Fact
              k="Plan cycle"
              v={`${effective.coverage?.cycle_ms ?? "—"} ms over ${effective.slots.length} slot${effective.slots.length === 1 ? "" : "s"}`}
              note={`based on a ${effective.coverage?.frame_bytes ?? 128}-byte frame`}
            />
            <Fact k="Role" v={roles.v} note={roles.note} />
            <Fact
              k="Listen before transmit"
              v={effective.lbt ? "on" : "off"}
              note={
                effective.lbt
                  ? `a busy channel defers the relay; forced after ${effective.lbt_force_ms} ms`
                  : "relays transmit without listening first"
              }
            />
            <Fact
              k="RX window"
              v={effective.rx_timeout_s === 0 ? "continuous" : `${effective.rx_timeout_s} s per receive window`}
              note="receiving resumes after each window expires"
            />
            <Fact
              k="MeshCore relay"
              v={
                relayOn
                  ? `on · up to ${relay?.max_hops} hops · ${
                      relay?.same_slot ? "same slot" : "other slots"
                    } · ${relay?.contention ? "contention" : "fixed delay"}`
                  : "off"
              }
              note={
                relayOn
                  ? relay && relay.egress === 0
                    ? "armed, but same_slot = false leaves it no egress — set [mc_relay] same_slot = true"
                    : relay?.path_hash && relay.path_hash !== "auto"
                      ? `flood-path hash ${relay.path_hash}`
                      : mcSide?.armed
                        ? "flood-path hash resolves from the MeshCore identity"
                        : "dormant — no MeshCore identity to resolve the flood-path hash"
                  : "packets are counted, never relayed"
              }
            />
            <Fact k="MeshCore adverts" v={advertV} note={advertNote} />
            <Fact
              k="Channels in use"
              v={
                effective.channels.length
                  ? effective.channels
                      .map(
                        (c) =>
                          `${c.name} · ${c.protocol === "meshcore" ? "MeshCore" : "Meshtastic"} ${
                            c.hash ? `0x${c.hash}` : "unreadable"
                          }`,
                      )
                      .join(", ")
                  : "none"
              }
              note="packets on other channel hashes are counted, not decrypted"
            />
            {effective.fabric && effective.bridge ? (
              <Fact
                k="Cross-radio bridge"
                v={
                  effective.bridge.enabled
                    ? `on · Meshtastic ${effective.bridge.mt_shift ? "forwards" : "does not forward"}${
                        effective.bridge.mt_require_channel ? ", same channel" : ", any channel"
                      } · MeshCore ${effective.bridge.mc_shift ? "forwards" : "does not forward"}`
                    : "off"
                }
                note={`radios ${effective.radios.join(", ")}`}
              />
            ) : null}
            {bus?.meshtastic ? (
              <BusFact air="MQTT — Meshtastic" bus={bus.meshtastic} now={now} />
            ) : null}
            {bus?.meshcore ? (
              <BusFact air="MQTT — MeshCore" bus={bus.meshcore} now={now} />
            ) : null}
            {link ? (
              <Fact
                k="Radio link"
                v={link.state === "lost" ? "lost — radio disconnected" : "connected"}
                note={
                  link.state === "lost"
                    ? [
                        link.last_error,
                        link.note,
                        link.reconnect_attempts > 0
                          ? `${link.reconnect_attempts} reconnection attempt${link.reconnect_attempts === 1 ? "" : "s"} so far`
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
                  : `${effective.web_listen ?? "no web listener"} · control socket 127.0.0.1:${effective.server_port}`
              }
              note={`state ${effective.state_path}${
                effective.monitor_only ? " · receive-only mode: transmissions refused" : ""
              }`}
            />
            {/* The binary's own identity, baked in at build time: the tag when
                the built commit is a release, the version otherwise, and the
                commit whenever the build recorded one. A build that recorded
                no commit says so — the row is never blank, because a blank
                reads as "not answered" rather than "unknown". */}
            <Fact
              k="Build"
              v={buildLine(build)}
              note={
                build.tag
                  ? "release build — the commit is tagged"
                  : build.commit
                    ? "the commit this binary was built from"
                    : "no commit recorded in this build"
              }
              action={{ label: "About this build", onClick: onShowBuild }}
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
  if (!bus.configured) return bus.note ?? "no MQTT status reported yet";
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
    bus.connected ? `${formatNumber(bus.publishes)} messages written to the broker (written, not acknowledged)` : null,
    bus.plaintext ? "decoded text published" : null,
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
      ? `fixed delay of ${eff.backoff_ms} ms`
      : "delay from role and SNR";
  const mt = eff.slots.filter((s) => s.role);
  if (mt.length === 0)
    return {
      v: `${plan} — no Meshtastic slot`,
      note: "MeshCore uses its own relay delay",
    };
  const differ = mt.filter((s) => s.role !== eff.role);
  if (differ.length === 0)
    return {
      v: `${plan} — all ${mt.length} Meshtastic slot${mt.length > 1 ? "s" : ""}`,
      note: pinned,
    };
  return {
    v: `${plan} except ${differ.map((s) => `${s.name} ${s.role!.replace(/_/g, " ")}`).join(", ")}`,
    note: pinned,
  };
}

function Fact({
  k,
  v,
  note,
  action,
}: {
  k: string;
  v: string;
  note?: string;
  action?: { label: string; onClick: () => void };
}) {
  return (
    <tr>
      <th scope="row">{k}</th>
      <td>
        {v}
        {note ? <div className="hist-label">{note}</div> : null}
        {action ? (
          <div>
            <button type="button" className="btn sm ghost" onClick={action.onClick}>
              {action.label}
            </button>
          </div>
        ) : null}
      </td>
    </tr>
  );
}
