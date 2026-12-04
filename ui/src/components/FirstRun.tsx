import { ArrowRight } from "lucide-react";
import { useRoute } from "../router";
import { useToken } from "../context/TokenContext";
import { get, type Effective } from "../api";
import { usePoll } from "../hooks/usePoll";
import "../styles/checklist.css";
import "../styles/checklist.css";

/**
 * First-run checklist.
 *
 * The overview of a daemon nobody has configured yet is six counters reading
 * zero and two halves reading "off" — every one of them true, none of them an
 * answer to "why is nothing happening". The three facts that make a radio start
 * working are a channel key, a slot the file agrees with, and a run mode that
 * transmits; this card names them in the order the file needs them, links to the
 * page that owns each, and disappears once all three are true.
 *
 * Everything shown here is read from `/api/config/effective` (what the file on
 * disk says) — never from a counter, because a run that has heard nothing and a
 * run that was never armed look identical in the counters.
 */

interface Step {
  key: string;
  n: string;
  title: string;
  body: string;
  done: boolean;
  to: "/channels" | "/slots" | "/config";
  cta: string;
}

function stepsOf(eff: Effective, monitor: boolean): Step[] {
  const armed = eff.channels.filter((c) => c.key.ok);
  return [
    {
      key: "channel",
      n: "1",
      title: "Arm a channel key",
      body:
        armed.length > 0
          ? `${armed.length} key${armed.length === 1 ? "" : "s"} decode${armed.length === 1 ? "s" : ""} (${armed
              .map((c) => c.name)
              .join(", ")}).`
          : "Without a key the receiver hears frames it cannot open — the snoop feed shows them as unreadable.",
      done: armed.length > 0,
      to: "/channels",
      cta: armed.length > 0 ? "Review channels" : "Add a channel",
    },
    {
      key: "plan",
      n: "2",
      title: "Set the scan plan",
      body:
        eff.slots.length > 0
          ? `${eff.slots.length} slot${eff.slots.length === 1 ? "" : "s"} armed: ${eff.slots
              .map((s) => `${s.name} ${(s.freq_hz / 1e6).toFixed(3)} MHz SF${s.sf}/${s.bw_khz}k`)
              .join(" · ")}.`
          : "The plan decides which frequency, spreading factor and bandwidth this radio listens to. A slot is a starting point, not a live setting.",
      done: eff.slots.length > 0,
      to: "/slots",
      cta: eff.slots.length > 0 ? "Review plan" : "Build a plan",
    },
    {
      key: "mode",
      n: "3",
      title: monitor ? "Switch out of RX only" : "Relaying is armed",
      body: monitor
        ? "This run is monitoring: it decodes but repeats nothing. Switch it to relay in the Run card (on a phone: More ▸ Run)."
        : "A heard frame can leave by another slot. Send one from the Transmit page to see the TX lamp answer.",
      done: !monitor,
      to: "/config",
      cta: monitor ? "Why RX only" : "Review config",
    },
  ];
}

export function FirstRun() {
  const { token } = useToken();
  const { navigate } = useRoute();
  const { data } = usePoll<Effective>(() => get<Effective>("/api/config/effective", token), 15000, [token]);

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
            {done} of {steps.length} steps done{next ? ` · next: ${next.title.toLowerCase()}` : ""}
          </p>
        </div>
        <div className="fr-dots" aria-hidden="true">
          {steps.map((s) => (
            <span key={s.key} className={`fr-dot${s.done ? " on" : ""}`} />
          ))}
        </div>
      </div>

      <ol className="fr-list">
        {steps.map((s) => (
          <li key={s.key} className={`fr-step${s.done ? " done" : ""}`}>
            <button
              type="button"
              className="fr-row"
              onClick={() => navigate(s.to)}
            >
              <span className="fr-n">{s.done ? "✓" : s.n}</span>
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
