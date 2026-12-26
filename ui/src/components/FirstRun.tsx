import { ArrowRight } from "lucide-react";
import { useRoute } from "../router";
import { useAuth } from "../context/AuthContext";
import { get, type Effective, type EffectiveSlot } from "../api";
import { usePoll } from "../hooks/usePoll";
import "../styles/checklist.css";

/**
 * First-run checklist.
 *
 * The overview of a daemon nobody has configured yet is six counters reading
 * zero and two halves reading "off" — every one of them true, none of them an
 * answer to "why is nothing happening". The facts that make a radio start working
 * are a credential in front of the API when other machines can reach it, a
 * channel key, an identity that lets peers attribute its relays, and a slot the
 * file agrees with — the slot step is where the identity is *associated*: a slot
 * always carries the identity it transmits as, so the plan is only set when every
 * slot carries one. The run mode that transmits comes last; this card names them
 * in that order, links to the page that owns each, and disappears once all of
 * them are true.
 *
 * Everything shown here is read from `/api/config/effective` (what the file on
 * disk says) — never from a counter, because a run that has heard nothing and a
 * run that was never armed look identical in the counters.
 */

interface Step {
  key: string;
  title: string;
  body: string;
  done: boolean;
  to: "/channels" | "/slots" | "/identities" | "/config";
  cta: string;
}

/** Whether this listener can be reached from anywhere but the machine it runs
 * on. `web_listen` is the daemon's own `host:port`; a loopback bind is the bench
 * the dashboard is glad to serve with no credential at all, and anything else is
 * a network the admin password exists for. */
function offLoopback(listen: string | null): boolean {
  if (!listen) return false;
  const host = listen.replace(/:\d+$/, "");
  return !(host === "localhost" || host === "::1" || host === "[::1]" || host.startsWith("127."));
}

/** The steps, in the order the file needs them. The credential leads when it is
 * the one thing standing between this radio and an open API — armed already
 * (so the reader can see it is done), or missing on a listener other machines can
 * reach. A loopback bench with no password gets no step: there is nothing here it
 * has to do, and a checklist that can never be finished is noise, not help. */
function stepsOf(eff: Effective, monitor: boolean): Step[] {
  const receiveOnly = monitor || eff.run_mode === "survey" || eff.run_mode === "spectrum";
  const armed = eff.channels.filter((c) => c.key.ok);
  // An identity is what lets a peer *attribute* this radio's relays: Meshtastic
  // stamps `relay_node` from the nodeinfo key, MeshCore from the advert key's
  // prefix. The step is done when both protocols carry an enabled entity.
  const identities = eff.identities ?? [];
  const hasMtIdentity = identities.some((e) => e.kind === "nodeinfo" && e.enabled);
  const hasMcIdentity = identities.some((e) => e.kind === "mc_advertise" && e.enabled);
  const missingIdentity = [!hasMtIdentity ? "Meshtastic" : null, !hasMcIdentity ? "MeshCore" : null]
    .filter((x): x is string => x !== null)
    .join(" and ");

  // A slot always carries an identity — the one it transmits as. The daemon
  // resolves the assignment onto each entity's `slot`, and the validator only
  // accepts an identity on a slot of its own protocol, so both directions read
  // off the same list: a slot is carried when an enabled attributing entity
  // resolves to it. `position` is a broadcast schedule, not an attribution
  // identity — a slot carrying only a position still has nothing for peers to
  // attribute its relays to.
  const protocolOf = (kind: string) => (kind === "mc_advertise" ? "meshcore" : "meshtastic");
  const attributing = identities.filter(
    (e) => e.enabled && e.kind !== "position" && typeof e.slot === "string" && e.slot !== "",
  );
  const uncarried = eff.slots.filter(
    (s: EffectiveSlot) =>
      !attributing.some((e) => e.slot === s.name && protocolOf(e.kind) === s.protocol),
  );

  const steps: Step[] = [];
  if (eff.authenticated || offLoopback(eff.web_listen)) {
    steps.push({
      key: "credential",
      title: eff.authenticated ? "Admin password is set" : "Set an admin password",
      body: eff.authenticated
        ? "One password protects the dashboard; this browser is signed in."
        : `Anyone who can reach ${eff.web_listen} can transmit through this radio unless a password is set.`,
      done: eff.authenticated,
      to: "/config",
      cta: eff.authenticated ? "Review password" : "Set a password",
    });
  }
  steps.push({
    key: "channel",
    title: "Add a channel key",
    body:
      armed.length > 0
        ? `${armed.length} channel key${armed.length === 1 ? "" : "s"} ready (${armed
            .map((c) => c.name)
            .join(", ")}).`
        : "Without a key, packets cannot be decrypted — Live → Packets marks them unreadable.",
    done: armed.length > 0,
    to: "/channels",
    cta: armed.length > 0 ? "Review channels" : "Add a channel",
  });
  // Identity before the plan: the operator creates the identity first, and the
  // plan step is then where the slot is created and that identity associated
  // with it (operator ask, 2026-12-20).
  steps.push({
    key: "identity",
    title: "Add an identity",
    body:
      hasMtIdentity && hasMcIdentity
        ? "Meshtastic and MeshCore identities are set, so peers can attribute this radio's relays."
        : `Missing identity: ${missingIdentity} — peers cannot attribute this radio's relays without it.`,
    done: hasMtIdentity && hasMcIdentity,
    to: "/identities",
    cta: hasMtIdentity && hasMcIdentity ? "Review identities" : "Add missing identities",
  });
  steps.push({
    key: "plan",
    title:
      eff.slots.length === 0
        ? "Set the receive plan"
        : uncarried.length > 0
          ? "Assign identities to slots"
          : "Set the receive plan",
    body:
      eff.slots.length === 0
        ? "The receive plan sets frequency, spreading factor and bandwidth — each slot carries the identity the radio transmits as."
        : uncarried.length > 0
          ? `${eff.slots.length} slot${eff.slots.length === 1 ? "" : "s"} configured; ${uncarried
              .map((s) => s.name)
              .join(", ")} ${uncarried.length === 1 ? "carries" : "carry"} no identity — assign each slot the identity it transmits as.`
          : `${eff.slots.length} slot${eff.slots.length === 1 ? "" : "s"} configured: ${eff.slots
              .map((s) => `${s.name} ${(s.freq_hz / 1e6).toFixed(3)} MHz SF${s.sf}/${s.bw_khz}k`)
              .join(" · ")}, each carrying its identity.`,
    done: eff.slots.length > 0 && uncarried.length === 0,
    to: "/slots",
    cta:
      eff.slots.length === 0
        ? "Build a plan"
        : uncarried.length > 0
          ? "Assign identities"
          : "Review plan",
  });
  steps.push({
    key: "mode",
    title: receiveOnly ? "Switch from RX-only to relay mode" : "Relay mode is active",
    body: receiveOnly
      ? "This run is receive-only — use Switch to relay mode in the Run card (on a phone, in More)."
      : "A heard packet can be relayed — send one from Transmit to see the TX indicator answer.",
    done: !receiveOnly,
    to: "/config",
    cta: receiveOnly ? "About receive-only mode" : "Review config",
  });
  return steps;
}

export function FirstRun() {
  const credential = useAuth().version();
  const { navigate } = useRoute();
  const { data } = usePoll<Effective>(() => get<Effective>("/api/config/effective"), 15000, [credential]);

  // No answer yet, or a daemon that is not up: say nothing rather than a
  // checklist invented from `undefined`.
  if (!data) return null;

  const steps = stepsOf(data, data.monitor_only);
  const done = steps.filter((s) => s.done).length;
  if (done === steps.length) return null;

  const next = steps.find((s) => !s.done) ?? null;

  return (
    <section className="first-run card" aria-label="Setup checklist">
      <div className="fr-head">
        <div>
          <h2>Set this radio up</h2>
          <p className="fr-sub">
            {done} of {steps.length} steps done{next ? ` · next: ${next.title}` : ""}
          </p>
        </div>
        <div className="fr-dots" aria-hidden="true">
          {steps.map((s) => (
            <span key={s.key} className={`fr-dot${s.done ? " on" : ""}`} />
          ))}
        </div>
      </div>

      <ol className="fr-list">
        {steps.map((s, i) => (
          <li key={s.key} className={`fr-step${s.done ? " done" : ""}`}>
            <button
              type="button"
              className="fr-row"
              onClick={() => navigate(s.to)}
            >
              <span className="fr-n">{s.done ? "✓" : i + 1}</span>
              <span className="fr-body">
                <b>{s.title}</b>
                <span className="fr-p">{s.body}</span>
              </span>
              <span className="fr-what">{s.done ? "Done" : s.cta}</span>
              {s.done ? null : <ArrowRight size={13} aria-hidden="true" />}
            </button>
          </li>
        ))}
      </ol>
    </section>
  );
}
