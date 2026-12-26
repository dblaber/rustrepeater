import { useState } from "react";
import { ShieldCheck, ShieldAlert, Lock, RefreshCw, Save, FileText, ChevronDown, ChevronUp } from "lucide-react";
import { get, post, postMcPathSize, postRadioLed, postRelayScan, isReceiveOnly, ApiError, type ChannelRow, type IdentityEntity, type McAdvertiseView, type NodeInfoView, type PositionFileView, type ReloadAnswer, type Status } from "../api";
import { useAuth } from "../context/AuthContext";
import { usePoll } from "../hooks/usePoll";
import { useRoute } from "../router";
import { MqttPanel } from "./MqttPanel";
import { RunControls } from "./RunControls";
import { PageTitle } from "./PageTitle";
import { WriteOutcome, writeOutcome, type WriteOutcomeProps } from "./WriteOutcome";
import { freqMHz, msTrim, period } from "../format";
import "../styles/config.css";
import { PasswordCard } from "./PasswordCard";

interface EffectivePlan {
  device: { name?: string; node_id?: string | null };
  radios: string[];
  fabric: boolean;
  /** The primary radio's LED pulse, as `POST /api/config/radio` writes it:
   * the width the file names, and whether the backend has an `RXEN` to
   * dip. Absent on a daemon older than the field: the row stays hidden. */
  radio?: { backend: string; rx_led_pulse_ms: number; rx_led_supported: boolean } | null;
  monitor_only: boolean;
  scan: string;
  /** The mechanisms `POST /api/config/relay` accepts, as the daemon serves
   * them — the toggle lists what the daemon takes, not a page's own copy.
   * Absent on a daemon older than the field: the row stays read-only. */
  scan_choices?: Array<{ name: string; note: string }> | null;
  role: string;
  backoff_ms: number | null;
  lbt: boolean;
  lbt_force_ms: number;
  rx_timeout_s: number;
  duty: { window_s: number; budget_pct: number };
  coverage: { cycle_ms: number; frame_bytes: number };
  cad: { symbols: number[]; cycle_ms: number; shortest_preamble_ms: number; fits: boolean; report: string };
  slots: Array<{
    name: string; protocol: string; freq_hz: number; sf: number; bw_khz: number; cr: number;
    ldro: string; sync_word: number; preamble: number; dwell_ms: number;
    airtime_128b_ms: number; window_ms: number; coverage_pct: number; duty_pct: number;
    /** Resolved MeshCore forwarding for this slot (the slot's own `relay` when
     * it names one, else `[mc_relay] enabled`); null on a Meshtastic slot. */
    relay: boolean | null;
    relay_source: "slot" | "mc_relay" | null;
  }>;
  /** The shared row type, not a local copy: `hash` is null exactly when the key
   * does not decode, and a page that re-declared the shape would print "null". */
  channels: ChannelRow[];
  mc_relay: {
    /** Three-state: `null` is the key absent — relaying is **on by default**
     * (dormant until a MeshCore identity resolves the stamp). */
    enabled: boolean | null;
    same_slot: boolean;
    contention: boolean;
    max_hops: number;
    path_hash: string | null;
    /** Bytes per flood-path entry this node declares when it originates a
     * flood (adverts, `/tx` texts). Absent on a daemon older than the
     * field: the row stays read-only. */
    path_hash_size?: number;
    /** The sizes `POST /api/config/mc_path_size` accepts, as the daemon
     * serves them — the picker lists what the daemon takes, not a page's
     * own copy. Absent on a daemon older than the field. */
    path_hash_size_choices?: Array<{ size: number; note: string }> | null;
    /** Gap 11: the scopes this node will forward, as hex pairs. Empty is a
     * real answer — no scoped flood is relayed — so it prints "none". */
    transport_codes: string[];
  };
  /** The shared view types, not local copies — same reason as `channels` above,
   * and the reason the three cadences below can name the values the picker on
   * Overview writes: `interval_min_s`/`max_s`/`default_s` and the stationary
   * `interval_floor_s` are on them, and a local shape would drop them. */
  mc_advertise: McAdvertiseView;
  nodeinfo?: NodeInfoView | null;
  position?: PositionFileView | null;
  /** The named identity entities the file declares (the legacy tables included
   * as their implicit ids, enabled ones only): what the Broadcasts row and the
   * Troubleshooting section read, so a `[[identities]]` row is never reported
   * as "disabled" by the singleton table it replaced. */
  identities?: IdentityEntity[] | null;
  bridge: { enabled: boolean; mt_shift: boolean; mt_require_channel: boolean; mc_shift: boolean };
  state_path: string;
  server_port: number | null;
  web_listen: string | null;
  authenticated: boolean;
}

interface ConfigData {
  source: string | null;
  matches_running: boolean;
  redacted: string[];
  config: ConfigDoc;
  effective: EffectivePlan;
}

interface ValidateOk { valid: boolean; warnings: string[]; effective?: EffectivePlan }
/** `POST /api/config/apply`. `changed` is the file's own before-and-after: a
 * candidate pasted back exactly as it stands writes nothing (`written: null`) and
 * reloads nothing, which is the only way a no-op does not cost a radio gap. */
interface ApplyOk extends ReloadAnswer {
  changed: boolean;
  written: string | null;
  backup: string | null;
  restart_required: boolean;
  matches_running?: boolean | null;
  warnings: string[];
  note: string;
}

/** The `[web]` credential keys as `/api/config` serves them. The hash and the
 * cleartext are both redacted to `{redacted: true, len}` (`is_secret` matches
 * either), while `admin_password_env` arrives in the clear because it names an
 * environment variable rather than holding one — so which key the file names is
 * readable here, and that is the whole question `PasswordCard` asks: a write puts
 * a hash in the file, which outranks the variable at the next start. */
interface ConfigDoc {
  web?: {
    admin_password_hash?: unknown;
    admin_password_env?: unknown;
    admin_password?: unknown;
  };
  /** The file's own `[mc_relay]` block, as `/api/config` serves it redacted.
   * Read for the switch's target value; the derived half is `effective`. */
  mc_relay?: { enabled?: unknown };
}

function passwordSource(config: ConfigDoc | undefined): string | null {
  const web = config?.web;
  if (!web) return null;
  if (typeof web.admin_password_env === "string" && web.admin_password_env) return "env";
  if (web.admin_password_hash) return "hash";
  if (web.admin_password) return "plaintext";
  return null;
}

function pct(n: number): string { return `${n.toFixed(1)}%`; }

/**
 * One collapsible block on the page. The whole header row is the toggle — a
 * 48 px target — and `aria-expanded` is what carries the state, so a reader on
 * a screen reader knows what a sighted reader learns from the chevron.
 *
 * Two classes rather than inline styles: the sheet's single-word classes are
 * global and a page's own stylesheet owns its own layout (`styles/config.css`).
 */
function Section({ title, open, onToggle, children }: { title: string; open: boolean; onToggle: () => void; children: React.ReactNode }) {
  return (
    <div className="card config-section">
      <button type="button" className="section-toggle" onClick={onToggle} aria-expanded={open}>
        <span className="section-name">{title}</span>
        {open ? <ChevronUp size={15} color="var(--dim)" /> : <ChevronDown size={15} color="var(--dim)" />}
      </button>
      {open ? <div className="section-body">{children}</div> : null}
    </div>
  );
}

/** One config fact: a fixed label column so thirteen rows line up with each
 * other, and the value starting on the same x. `space-between` put every value
 * on the card's right edge, half a page from the label it belongs to. */
function Row({ k, v, mono }: { k: string; v: React.ReactNode; mono?: boolean }) {
  return (
    <div className="cfg-row">
      <span className="cfg-k">{k}</span>
      <span className={mono ? "cfg-v mono" : "cfg-v"}>{v}</span>
    </div>
  );
}

export function ConfigPage() {
  const credential = useAuth().version();
  const { navigate } = useRoute();
  const { data, error, loading, refresh } = usePoll<ConfigData>(() => get<ConfigData>("/api/config"), 5000, [credential]);
  // The run's own report — radio link, armed identities, the bus, the pending
  // restart — which `/api/config` does not carry. The Troubleshooting section
  // reads it; a daemon that never answers it leaves the section saying so.
  const { data: status } = usePoll<Status>(() => get<Status>("/api/status"), 5000, [credential]);
  const receiveOnly = isReceiveOnly(status);
  const [editor, setEditor] = useState("");
  /** The editor's one answer, in the shape every write on this app answers:
   * title, one clause, the paths as chips — and the wait when the daemon parked
   * its own reload for this write. `null` is "nothing answered yet", the same
   * convention the other write pages use. */
  const [result, setResult] = useState<WriteOutcomeProps | null>(null);
  /** The receive-mechanism write has its own box, rendered next to the Scan row
   * it belongs to: the shared `result` box lives in the Advanced disclosure,
   * which is closed by default — and a closed `Section` renders nothing, so a
   * confirmation drawn there is a confirmation nobody sees. */
  const [scanResult, setScanResult] = useState<WriteOutcomeProps | null>(null);
  /** The path-size write's own box, rendered next to the row it belongs
   * to — same reason as `scanResult`: a confirmation drawn in the closed
   * Advanced disclosure is a confirmation nobody sees. */
  const [pathResult, setPathResult] = useState<WriteOutcomeProps | null>(null);
  /** The RX LED write's own box, next to the row it belongs to — same
   * reason as `scanResult`: a confirmation drawn in the closed Advanced
   * disclosure is a confirmation nobody sees. */
  const [ledResult, setLedResult] = useState<WriteOutcomeProps | null>(null);
  const [busy, setBusy] = useState<"validate" | "apply" | "scan" | "path" | "led" | null>(null);
  /** What the operator touches stays open; the set-once facts and the paste box
   * fold into one Advanced disclosure (operator ask, 2026-12-11). */
  const [open, setOpen] = useState<Record<string, boolean>>({ plan: true, web: true, slots: true, bus: true, trouble: true, advanced: false });
  const toggle = (k: string) => setOpen((o) => ({ ...o, [k]: !o[k] }));

  const runValidate = async () => {
    if (!editor.trim()) return;
    setBusy("validate");
    setResult(null);
    try {
      const res = await post<ValidateOk>("/api/config/validate", editor);
      setResult({ kind: "ok", title: "Valid", line: "the configuration is valid", warnings: res.warnings });
      void refresh();
    } catch (e) {
      setResult({ kind: "err", title: "Invalid", line: e instanceof ApiError ? e.message : (e as Error).message });
    } finally {
      setBusy(null);
    }
  };

  const runApply = async () => {
    if (!editor.trim()) return;
    setBusy("apply");
    setResult(null);
    try {
      // `apply` posts raw TOML, so a changed write reloads the run unless the
      // caller adds `?restart=false`; the answer's `restarting` is what the box
      // waits on, and `writeOutcome` keeps the Restart button for the cases the
      // daemon did not park one for.
      const res = await post<ApplyOk>("/api/config/apply", editor);
      setResult(writeOutcome(res, () => void refresh()));
      void refresh();
    } catch (e) {
      setResult({ kind: "err", title: "Refused", line: e instanceof ApiError ? e.message : (e as Error).message });
    } finally {
      setBusy(null);
    }
  };

  /** The receive mechanism is one key with an outsized effect, and it lives in
   * `[relay]` — outside the slot region `/slots` rewrites — so it is its own
   * write, in the same shape as this page's other two: one POST, the shared
   * outcome box, and a refetch on the proof. The cast is safe because the
   * buttons are drawn from the daemon's own `scan_choices`: the strings the
   * page offers are the strings the route accepts, and anything else is a 400
   * the catch below shows whole. */
  const runScanWrite = async (scan: string) => {
    setBusy("scan");
    setScanResult(null);
    try {
      const res = await postRelayScan({ scan: scan as "cad" | "dwell" });
      setScanResult(writeOutcome(res, () => void refresh()));
      void refresh();
    } catch (e) {
      setScanResult({ kind: "err", title: "Refused", line: e instanceof ApiError ? e.message : (e as Error).message });
    } finally {
      setBusy(null);
    }
  };

  /** The flood-path hash size this node declares on its own originations
   * (adverts, `/tx` texts) — one key, `[mc_relay] path_hash_size`. The
   * buttons are drawn from the daemon's own `path_hash_size_choices`, so
   * the page offers only what the route accepts. Relaying other nodes'
   * floods is unaffected: those keep the size their originator declared. */
  const runPathWrite = async (size: number) => {
    setBusy("path");
    setPathResult(null);
    try {
      const res = await postMcPathSize({ path_hash_size: size as 1 | 2 | 3 });
      setPathResult(writeOutcome(res, () => void refresh()));
      void refresh();
    } catch (e) {
      setPathResult({ kind: "err", title: "Refused", line: e instanceof ApiError ? e.message : (e as Error).message });
    } finally {
      setBusy(null);
    }
  };

  /** The RX LED pulse is one key, `[radio] rx_led_pulse_ms`: a dip of
   * `RXEN` after each received packet, so the MeshToad's green LED
   * blinks instead of staying lit for the whole RX dwell. Enable writes
   * 40 ms — long enough to see, short against a frame's airtime — and
   * disable writes 0. The daemon refuses a non-zero width on any
   * backend but CH341, which is why the row is gated on the served
   * `rx_led_supported` instead of offering a switch that would 400. */
  const runLedWrite = async (ms: number) => {
    setBusy("led");
    setLedResult(null);
    try {
      const res = await postRadioLed({ rx_led_pulse_ms: ms });
      setLedResult(writeOutcome(res, () => void refresh()));
      void refresh();
    } catch (e) {
      setLedResult({ kind: "err", title: "Refused", line: e instanceof ApiError ? e.message : (e as Error).message });
    } finally {
      setBusy(null);
    }
  };

  if (error && !data) {
    return (
      <div className="card pad">
        <div className="empty"><div className="big">⚠</div><p>Could not read the running config.</p><p className="n">{error.message}</p></div>
      </div>
    );
  }
  if (loading && !data) {
    return <div className="card pad"><div className="empty">Reading the config…</div></div>;
  }

  const eff = data?.effective;
  if (!eff) return null;
  // The relay switch belongs to the slot now (operator ask, 2026-12-20), so
  // this row states the resolved state and points at /slots instead of
  // writing anything. A slot overrides `[mc_relay] enabled` in both
  // directions; "relaying" is what the run actually does, per slot.
  const mcSlots = eff.slots.filter((s) => s.protocol === "meshcore");
  const relaying = mcSlots.some((s) => s.relay === true);
  const relayDetail = `${eff.mc_relay.same_slot ? "same-slot relay" : "other-slot relay"} · contention delay ${
    eff.mc_relay.contention ? "on" : "off"
  } · flood-path hash ${eff.mc_relay.path_hash ?? "unset"} · transport scopes: ${
    eff.mc_relay.transport_codes.length ? eff.mc_relay.transport_codes.join(", ") : "wildcard (unscoped floods)"
  }`;
  const relayState = !mcSlots.length
    ? "no MeshCore slot in this plan"
    : relaying
      ? mcSlots
          .map((s) => `${s.name} ${s.relay === true ? "on" : "off"}${s.relay_source === "slot" ? " (slot)" : ""}`)
          .join(" · ")
      : `off — ${
          eff.mc_relay.enabled === false
            ? "[mc_relay] enabled = false, no slot opts in"
            : "every slot sets relay = false"
        }`;

  // Identity-aware broadcast facts: a `[[identities]]` row is the advert or
  // nodeinfo this file actually declares, and the legacy singletons above are
  // the fallback for a daemon older than the field. An enabled row no slot
  // carries is **dormant** — the row says so, because "disabled" would be
  // wrong and a cadence would be a schedule nothing runs.
  const ents = eff.identities;
  const mcE = ents?.find((e) => e.kind === "mc_advertise" && e.enabled);
  const niE = ents?.find((e) => e.kind === "nodeinfo" && e.enabled);
  const posE = ents?.find((e) => e.kind === "position" && e.enabled);
  const dormantTag = " — no slot carries it";
  const mcBroadcast = mcE
    ? `MeshCore advert ${mcE.name ?? "?"} every ${period(mcE.interval_s)}${mcE.slot ? "" : dormantTag}`
    : eff.mc_advertise.enabled
      ? `MeshCore advert ${eff.mc_advertise.name ?? "?"} every ${period(eff.mc_advertise.interval_s)}`
      : "MeshCore advert disabled";
  const niBroadcast = niE
    ? `Meshtastic nodeinfo ${niE.long_name ?? "?"} every ${period(niE.interval_s)}${niE.slot ? "" : dormantTag}`
    : eff.nodeinfo?.enabled
      ? `Meshtastic nodeinfo every ${period(eff.nodeinfo.interval_s)}`
      : "Meshtastic nodeinfo disabled";
  const posBroadcast = posE
    ? `Fixed position every ${period(posE.interval_s)}${posE.slot ? "" : dormantTag}`
    : eff.position?.enabled
      ? `Fixed position every ${period(eff.position.interval_s)}`
      : "Fixed position disabled";

  // The Troubleshooting list: what is wrong or worth knowing about **this
  // run**, each line pointing at the page that fixes it. The rows above state
  // the plan; this states its problems, so "why is nothing repeating" has one
  // answer on one page. A fact the daemon does not report (an old daemon
  // without `identity`) is skipped, never guessed.
  const problems: Array<{ k: string; v: string }> = [];
  const link = status?.radio_link;
  if (link?.state === "lost") {
    problems.push({
      k: "Radio link",
      v: `lost — ${link.last_error ?? "no error recorded"} · ${link.reconnect_attempts} reconnect attempt${link.reconnect_attempts === 1 ? "" : "s"}`,
    });
  }
  if (receiveOnly) {
    const mode = status?.mode ?? (status?.survey === true ? "survey" : "monitor");
    problems.push({
      k: "Mode",
      v: mode === "spectrum"
        ? "spectrum — RX-only analyzer; relaying and transmits are off"
        : mode === "survey"
          ? "survey — the scan window is open"
          : "monitor — this run receives and decodes, never transmits",
    });
  }
  if (mcSlots.length && !relaying) {
    problems.push({
      k: "MeshCore relay",
      v: "off — packets are counted, never relayed; the per-slot switches are on Slots",
    });
  } else if (
    relaying &&
    (!eff.mc_relay.path_hash || eff.mc_relay.path_hash === "auto") &&
    !mcE
  ) {
    // Relaying is on by default, and a missing or "auto" stamp resolves from a
    // MeshCore identity — with none armed, the run hears and decodes but
    // repeats nothing (the startup banner says so), and generating the
    // identity is what arms it.
    problems.push({
      k: "MeshCore relay",
      v: "dormant — no MeshCore identity exists to resolve the flood-path hash; generate one on Identities",
    });
  }
  if (!receiveOnly && status?.identity) {
    // Armed is the run's truth; an enabled entity no slot carries is dormant,
    // which is a state to fix rather than a value to print.
    if (status.identity.meshcore?.armed !== true) {
      if (mcE) {
        problems.push({
          k: "MeshCore adverts",
          v: `“${mcE.name ?? mcE.id}” is enabled, but no slot carries it — assign it on Slots`,
        });
      } else if (!eff.mc_advertise.enabled) {
        problems.push({ k: "MeshCore adverts", v: "off — peers cannot learn this node's name" });
      }
    }
    if (status.identity.meshtastic?.armed !== true && niE) {
      problems.push({
        k: "Meshtastic nodeinfo",
        v: `“${niE.long_name ?? niE.id}” is enabled, but no slot carries it — assign it on Slots`,
      });
    }
  }
  const badKeys = eff.channels.filter((c) => !c.key.ok);
  if (badKeys.length > 0) {
    problems.push({
      k: "Channel keys",
      v: `${badKeys.map((c) => c.name).join(", ")} ${badKeys.length === 1 ? "does" : "do"} not decode${badKeys[0].key.error ? ` — ${badKeys[0].key.error}` : ""}`,
    });
  }
  const blind = eff.slots.filter((s) => s.window_ms <= 0);
  if (blind.length > 0) {
    problems.push({
      k: "Scan plan",
      v: `${blind.map((s) => s.name).join(", ")} — the dwell holds no 128-byte frame, so the slot hears nothing`,
    });
  }
  if (eff.scan === "cad" && !eff.cad.fits) {
    problems.push({ k: "Scan plan", v: `CAD cycle does not fit the shortest preamble — ${eff.cad.report}` });
  }
  if (status?.mqtt) {
    for (const air of ["meshtastic", "meshcore"] as const) {
      const bus = status.mqtt[air];
      if (bus.configured && !bus.connected) {
        problems.push({ k: `MQTT (${air})`, v: bus.last_error ?? "not connected" });
      }
    }
  }
  if (status?.config?.pending === true) {
    problems.push({ k: "Config file", v: "the file differs from this run — restart to apply" });
  }

  /** The dump: everything a remote diagnosis needs, assembled from the two
   * polls this page already makes — no new endpoint, no secret (the config
   * half is the API's own redacted view, and the identity half carries public
   * keys and paths only). */
  const downloadDump = () => {
    const payload = {
      generated: new Date().toISOString(),
      daemon: status
        ? {
            version: status.version,
            commit: status.commit ?? null,
            tag: status.tag ?? null,
            libs: status.libs ?? null,
            mode: status.mode ?? null,
            monitor: status.monitor,
            started: status.started,
            now: status.now ?? null,
          }
        : null,
      radio_link: status?.radio_link ?? null,
      mqtt: status?.mqtt ?? null,
      identity: status?.identity ?? null,
      config_file: data?.source ?? null,
      config: data?.config ?? null,
      redacted_settings: data?.redacted ?? [],
      effective: data?.effective ?? null,
    };
    const blob = new Blob([JSON.stringify(payload, null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `rustrepeater-dump-${new Date().toISOString().slice(0, 10)}.json`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
  };

  return (
    <>
      <PageTitle
        title="Config"
        summary="The running radio plan and its saved configuration."
        help={
          <>
            <p>
              The running plan is what the radio is using; the saved file is what it was derived from.
            </p>
            <p>
              Secrets are never served. A pasted configuration must include its keys; one that drops a
              held secret is refused.
            </p>
          </>
        }
      >
        <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <span
            className="badge dim"
            title={
              eff.authenticated
                ? "The API requires the admin password, and this page presented one it accepted."
                : "No credential — anyone who can reach the API can use it; fine on a loopback bench."
            }
          >
            {eff.authenticated ? <Lock size={12} /> : <ShieldAlert size={12} />}
            {/* The listener, not this browser: an armed daemon answering this
                page means the credential it wanted was accepted. The tooltip
                names which, so a reader cannot mistake the chip for a refusal. */}
            {eff.authenticated ? "password accepted" : "API open"}
          </span>
          {eff.fabric ? <span className="badge violet">multi-radio</span> : null}
        </div>
        {/* Ending the run lives on this page, not in the sidebar: the page that
            owns the config owns the process behind it. The mode switch stays in
            the sidebar for every page; only the destructive half moved. The
            card is the component's own chrome (border, surface, full-width
            buttons), so it is not nested in the head's flex row. */}
        <RunControls destructive />
      </PageTitle>


      <Section title="Running plan" open={open.plan} onToggle={() => toggle("plan")}>
        <Row k="Device" v={`${eff.device.name ?? "—"}${eff.device.node_id ? ` · ${eff.device.node_id}` : ""}`} />
        <Row
          k="Scan"
          v={
            <>
              {eff.scan === "cad" ? "CAD scan" : "time-sliced RX"} · role {eff.role.replace(/_/g, " ")}{
                eff.backoff_ms ? ` · relay delay ${eff.backoff_ms} ms` : ""
              }{" "}
              {/* The mechanism, as the daemon serves it: the choices come from
                  `scan_choices`, the chosen one carries `aria-pressed` and full
                  weight, and the note is the tooltip — a picker with a
                  hard-coded list is a picker that offers what the server would
                  refuse. A daemon older than the field keeps this row
                  read-only rather than guessing. */}
              {eff.scan_choices?.length ? (
                <span role="group" aria-label="receive mechanism">
                  {eff.scan_choices.map((c) => (
                    <button
                      key={c.name}
                      type="button"
                      className={`btn sm${eff.scan === c.name ? " on" : ""}`}
                      aria-pressed={eff.scan === c.name}
                      disabled={busy === "scan"}
                      title={c.note}
                      onClick={() => void runScanWrite(c.name)}
                    >
                      {c.name}
                    </button>
                  ))}
                </span>
              ) : null}
            </>
          }
          mono
        />
        {scanResult ? <WriteOutcome {...scanResult} /> : null}
        {eff.radio ? (
          <Row
            k="RX LED"
            v={
              <>
                {eff.radio.rx_led_supported
                  ? eff.radio.rx_led_pulse_ms > 0
                    ? `blinks ${eff.radio.rx_led_pulse_ms} ms per packet`
                    : "off — steady while in RX"
                  : `not available on ${eff.radio.backend}`}
                {" "}
                {eff.radio.rx_led_supported ? (
                  <span role="group" aria-label="RX LED pulse">
                    <button
                      type="button"
                      className={`btn sm${eff.radio.rx_led_pulse_ms > 0 ? " on" : ""}`}
                      aria-pressed={eff.radio.rx_led_pulse_ms > 0}
                      disabled={busy === "led"}
                      title="Dip RXEN after each received packet, so the green LED blinks once per packet"
                      onClick={() => void runLedWrite(40)}
                    >
                      on
                    </button>
                    <button
                      type="button"
                      className={`btn sm${eff.radio.rx_led_pulse_ms === 0 ? " on" : ""}`}
                      aria-pressed={eff.radio.rx_led_pulse_ms === 0}
                      disabled={busy === "led"}
                      title="Leave the green LED as a plain in-RX lamp"
                      onClick={() => void runLedWrite(0)}
                    >
                      off
                    </button>
                  </span>
                ) : null}
              </>
            }
            mono
          />
        ) : null}
        {ledResult ? <WriteOutcome {...ledResult} /> : null}
        <Row
          k="Channels"
          v={
            <>
              {eff.channels.length ? eff.channels.map((c) => `${c.name} ${c.hash ?? "cannot decode"}`).join(" · ") : "none"}{" "}
              <button
                type="button"
                className="btn sm ghost"
                onClick={() => navigate("/channels")}
                title="The Channels page writes these channel keys"
              >
                Edit channels
              </button>
            </>
          }
          mono
        />
        <Row
          k="MeshCore relay"
          v={
            <>
              {relayState} · {relayDetail}{" "}
              <button
                type="button"
                className="btn sm ghost"
                onClick={() => navigate("/slots")}
                title="Each MeshCore slot's own relay switch is on the Slots page"
              >
                Edit on Slots
              </button>
            </>
          }
          mono
        />
        <Row
          k="Path size"
          v={
            <>
              {eff.mc_relay.path_hash_size === undefined
                ? "unknown"
                : `${eff.mc_relay.path_hash_size} byte${eff.mc_relay.path_hash_size === 1 ? "" : "s"} per hop on floods this node originates`}
              {" "}· relays keep the sender's size{" "}
              {eff.mc_relay.path_hash_size_choices?.length ? (
                <span role="group" aria-label="flood-path hash size">
                  {eff.mc_relay.path_hash_size_choices.map((c) => (
                    <button
                      key={c.size}
                      type="button"
                      className={`btn sm${eff.mc_relay.path_hash_size === c.size ? " on" : ""}`}
                      aria-pressed={eff.mc_relay.path_hash_size === c.size}
                      disabled={busy === "path"}
                      title={c.note}
                      onClick={() => void runPathWrite(c.size)}
                    >
                      {c.size} byte{c.size === 1 ? "" : "s"}
                    </button>
                  ))}
                </span>
              ) : null}
            </>
          }
          mono
        />
        {pathResult ? <WriteOutcome {...pathResult} /> : null}
        {/* All three scheduled broadcasts in one row, plus where they are
            actually written. These are the values this section always reports —
            the plan the run started with — and the cadences are now editable, so
            a number with no pointer is why the edit was hard to find: the pickers
            that carry each route's own min/max/default live on the Overview
            identity and position cards, and a pending write shows up here only
            after the restart the write answers. */}
        <Row
          k="Broadcasts"
          v={
            <>
              {mcBroadcast} · {niBroadcast} · {posBroadcast}{" "}
              <button
                type="button"
                className="btn sm ghost"
                onClick={() => navigate("/")}
                title="The identity and fixed-position cards on Overview write these broadcasts"
              >
                Edit broadcasts
              </button>
            </>
          }
          mono
        />
      </Section>

      {/* The one place that answers "why is nothing happening": the run's own
          problems, each with the page that fixes it, plus a dump of the
          redacted config and the run's status for a remote diagnosis. */}
      <Section title="Troubleshooting" open={open.trouble} onToggle={() => toggle("trouble")}>
        {status === undefined ? (
          <p className="n" style={{ marginTop: 0 }}>Reading the run's status…</p>
        ) : problems.length === 0 ? (
          <p className="n" style={{ marginTop: 0 }}>No problems found in this run.</p>
        ) : (
          <div>
            {problems.map((p) => (
              <Row key={p.k} k={p.k} v={p.v} />
            ))}
          </div>
        )}
        <div style={{ display: "flex", gap: 10, alignItems: "center", marginTop: 12 }}>
          <button type="button" className="btn sm" onClick={downloadDump}>
            <FileText size={13} /> Download dump
          </button>
          <span className="hist-label">JSON with the redacted config and this run's status — no secrets, safe to share.</span>
        </div>
      </Section>

      <Section title="Slots" open={open.slots} onToggle={() => toggle("slots")}>
        {/* The table is the plan as armed; the page that writes it is one click
            away, the same shape as the Broadcasts row's Overview link. */}
        <div className="cfg-jump">
          <button
            type="button"
            className="btn sm ghost"
            onClick={() => navigate("/slots")}
            title="The Slots page writes this receive plan"
          >
            Edit slots
          </button>
        </div>
        <div className="table-wrap">
          <table className="data">
            <thead>
              <tr><th>Slot</th><th>Running as</th><th>RX dwell</th><th>RX window</th><th>Coverage</th><th>Duty cycle</th></tr>
            </thead>
            <tbody>
              {eff.slots.map((s) => (
                <tr key={s.name}>
                  <td className="mono">{s.name}</td>
                  <td className="mono">
                    {freqMHz(s.freq_hz)} MHz · SF{s.sf} / {s.bw_khz}kHz · CR{s.cr} · sync word{" "}
                    {typeof s.sync_word === "string"
                      ? s.sync_word
                      : `0x${s.sync_word.toString(16).toUpperCase().padStart(4, "0")}`}
                  </td>
                  <td className="mono">{s.dwell_ms} ms</td>
                  <td className="mono">{s.window_ms} ms</td>
                  <td className="mono">{pct(s.coverage_pct)}</td>
                  <td className="mono">{pct(s.duty_pct)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </Section>

      <Section title="MQTT" open={open.bus} onToggle={() => toggle("bus")}>
        <MqttPanel matchesRunning={data.matches_running} onWritten={refresh} />
      </Section>

      {/* The credential belongs to this page because this page owns `[web]`, and it
          is the one write on the dashboard that needs no restart: the route swaps
          the running listener's verifier from its own response. The card writes its
          own disclosure, so it sits in the section body rather than in a nested
          `<details>`. */}
      <Section title="Admin password" open={open.web} onToggle={() => toggle("web")}>
        <PasswordCard
          configured={eff.authenticated}
          source={passwordSource(data?.config)}
          onWritten={refresh}
        />
      </Section>

      {/* Everything set-once lives here: the paste box, the tuning and model
          readouts, the state path and the socket row. None of these is the only
          writer of a control — the relay switch, the credential and the bus all
          stay above, open — so folding them gates nothing. */}
      <Section title="Advanced — editor, plan detail, connections" open={open.advanced} onToggle={() => toggle("advanced")}>
        <div className="cfg-sub">Configuration editor</div>
        <p className="n" style={{ marginTop: 0 }}>
          Paste a configuration to validate or apply it. Apply saves the file and reloads the daemon when
          possible.
        </p>
        <div className="notice" style={{ marginBottom: 12 }}>
          <FileText size={16} />
          <span>
            <b>{data?.source ?? "(no config file)"}</b>
            {data?.source ? (
              data.matches_running ? (
                <> — saved file matches the running configuration.</>
              ) : (
                <> — <b>saved file differs from the running configuration</b> (apply or another process changed it).</>
              )
            ) : null}
            {data && data.redacted.length > 0 ? ` · ${data.redacted.length} redacted setting${data.redacted.length === 1 ? "" : "s"}: ${data.redacted.join(", ")}` : null}
          </span>
        </div>

        <textarea
          className="textarea"
          placeholder={"# paste a configuration here\n[device]\nname = \"bench\"\n\n[radio]\nbackend = \"ch341\"\n\n[slot]\nname = \"longfast\"\nprotocol = \"meshtastic\"\nfreq_hz = 906875000\nbw_khz = 250\nsf = 11\ncr = 5\n"}
          value={editor}
          onChange={(e) => setEditor(e.target.value)}
          spellCheck={false}
        />
        <div style={{ display: "flex", gap: 10, marginTop: 12 }}>
          <button type="button" className="btn" disabled={!editor.trim() || busy !== null} onClick={() => void runValidate()}>
            {busy === "validate" ? <RefreshCw size={14} className="spin" /> : <ShieldCheck size={14} />}
            Validate
          </button>
          <button type="button" className="btn primary" disabled={!editor.trim() || busy !== null} onClick={() => void runApply()}>
            {busy === "apply" ? <RefreshCw size={14} className="spin" /> : <Save size={14} />}
            Apply
          </button>
        </div>

        {result ? (
          <WriteOutcome
            kind={result.kind}
            title={result.title}
            line={result.line}
            restarting={result.restarting}
            onApplied={result.onApplied}
            details={result.details}
            warnings={result.warnings}
            wrote={result.wrote}
            backup={result.backup}
            className="cfg-outcome"
          >
            {result.children}
          </WriteOutcome>
        ) : null}

        <details style={{ marginTop: 14 }}>
          <summary style={{ color: "var(--dim)", cursor: "pointer", fontSize: 12 }}>Show the redacted configuration</summary>
          <pre className="cfg-pre">
            {JSON.stringify(data?.config, null, 2)}
          </pre>
        </details>

        <div className="cfg-sub">Plan detail</div>
        <Row k="Listen before talk (LBT)" v={eff.lbt ? `on (force after ${eff.lbt_force_ms} ms)` : "off"} />
        <Row k="RX window" v={eff.rx_timeout_s > 0 ? `${eff.rx_timeout_s} s` : "no time limit"} mono />
        <Row k="Duty cycle budget" v={`${eff.duty.budget_pct}% over ${eff.duty.window_s} s`} mono />
        <Row k="Coverage model (128-byte frames)" v={`cycle ${eff.coverage.cycle_ms} ms · ${eff.coverage.frame_bytes}-byte frame`} mono />
        <Row
          k="CAD scan plan"
          v={
            eff.cad.fits
              ? `scan symbols ${eff.cad.symbols.join("+")} · scan cycle ${Math.round(eff.cad.cycle_ms)} ms · fits within preamble (${msTrim(eff.cad.shortest_preamble_ms)} ms)`
              : `does not fit: ${eff.cad.report}`
          }
          mono
        />
        {eff.fabric ? (
          <Row
            k="Cross-radio forwarding"
            v={`${eff.bridge.mt_shift ? "Meshtastic forwarding on" : "no Meshtastic forwarding"} · MeshCore forwarding ${eff.bridge.mc_shift ? "on" : "off"}${
              eff.bridge.mt_require_channel ? " · same channel required" : ""
            }`}
            mono
          />
        ) : null}

        <div className="cfg-sub">Paths and connections</div>
        <Row k="State file" v={eff.state_path} mono />
        <Row k="Web API" v={eff.web_listen ?? "disabled"} mono />
        <Row k="Control socket" v={eff.server_port === null ? "not configured" : `127.0.0.1:${eff.server_port}`} mono />
      </Section>
    </>
  );
}
