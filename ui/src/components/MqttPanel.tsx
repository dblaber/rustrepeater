import { useEffect, useMemo, useState } from "react";
import { Info, Save } from "lucide-react";
import {
  ApiError,
  get,
  postMqtt,
  type BusAirName,
  type BusView,
  type CoreScopeWrite,
  type Effective,
  type MqttAirSlice,
  type MqttAirWrite,
  type MqttFile,
  type MqttWrite,
  type MqttWriteResult,
  type Status,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { usePoll } from "../hooks/usePoll";
import { WriteOutcome, type WriteOutcomeProps, writeOutcome } from "./WriteOutcome";
import "../styles/mqtt.css";

/**
 * The `[mqtt]` card: two self-contained protocol sections on `/config`, one per
 * broker, over the two switches that really are one decision for both sessions.
 *
 * **Each protocol is configured separately** (operator decision 2026-12-20: the
 * shared-broker presentation was confusing and not useful). A section owns its
 * broker URL, credential, tree, tunables, live row and its own Save; the fields
 * seed from what that protocol's session will actually run at — the slice's own
 * key when the file names one, the table's resolved value otherwise — so a
 * section reads as one complete configuration even over a file that still holds
 * a top-level `[mqtt]` url, and only what moved goes in the body, because an
 * absent field keeps the file's text.
 *
 * Two subjects stay visibly apart inside each section: the live strip reads
 * `GET /api/status`'s `mqtt` row for that airframe (the **run**, pushed by the
 * publisher thread), and the form reads `mqtt_file` / `mqtt_effective` from
 * `GET /api/config/effective` (the **file**, which is what a Save rewrites).
 * Neither is inferred from the other.
 *
 * **The password is a field, not a card** (operator decision 2026-12-20), and
 * it keeps the rules the card existed for: the value never comes back (no echo,
 * no length, cleared on submit and unmount), `autoComplete="new-password"`
 * keeps the browser from offering the credential this write replaces, and — the
 * failure the card was built to avoid — **a typed password alone enables the
 * section's Save**, so a filled field can never sit beside a dead button.
 * Removal is its own one-key write behind a two-step confirm, because a stored
 * password is removed by writing `""`, never by clearing the field.
 * `new_toml` and `diff` come back from the route and are deliberately **not**
 * rendered, as on `/channels`: a page must not paint server text on the
 * assumption the server masked the secret line.
 */

/** One airframe's row from `effective.mqtt_effective`: the file's table
 * resolved for this protocol through the publisher's own helpers. `Effective`
 * in api.ts predates the field, so the shape is typed here — it is what
 * `bus_effective` answers (a `BusView` row plus the four resolved tunables). */
interface AirEffective {
  /** The file asks for a bus at all. */
  configured: boolean;
  connected: boolean;
  /** `host:port` — the slice's own broker when it names one, the shared `[mqtt]
   * url` otherwise. Absent when neither resolves. */
  broker?: string;
  client_id?: string;
  topic_root?: string;
  qos: number;
  keepalive_s: number;
  status_interval_s: number;
  metrics_interval_s: number;
  plaintext: boolean;
  format?: string;
  encryption?: boolean;
  gateway?: string | null;
  example_topic?: string;
  note?: string;
  publishes?: number;
  publishes_note?: string;
  /** MeshCore only: the CoreScope session's resolved shape, from
   * `bus_effective` — fallbacks included, so the preview names the topic
   * the file will actually publish on. */
  corescope?: CoreScopeEffective;
}

/** The resolved `[mqtt.meshcore.corescope]` preview. */
interface CoreScopeEffective {
  enabled: boolean;
  region: string;
  observer_id: string;
  origin: string;
  status_interval_s: number;
  client_id: string;
  /** `meshcore/<REGION>/<OBSERVER>/packet`, when region and observer resolve. */
  topic_root?: string;
}

type EffectiveWithBus = Effective & { mqtt_effective?: { meshtastic: AirEffective; meshcore: AirEffective } | null };

/** One protocol's editable fields: its broker, credential-adjacent keys, tree,
 * and the four tunables the Advanced disclosure holds. The tunables are seeded
 * from `mqtt_effective` — what the session will actually run at — so the box is
 * never empty over a connection that has a value; blank means "did not move". */
interface AirDraft {
  url: string;
  username: string;
  topic_root: string;
  client_id: string;
  encryption: boolean;
  gateway_id: string;
  qos: string;
  keepalive_s: string;
  status_interval_s: string;
  metrics_interval_s: string;
}

const PLACEHOLDER = {
  url: "tcp://host:1883",
  rootMt: "msh",
  rootMc: "rustrepeater/meshcore",
  idMt: "rustrepeater-<radio>-mt",
  idMc: "rustrepeater-<radio>-mc",
} as const;

function whole(text: string): number | undefined {
  const t = text.trim();
  if (t === "") return undefined;
  const n = Number(t);
  return Number.isFinite(n) ? Math.trunc(n) : undefined;
}

/** A tunable's seed: what the session runs at, then the file's own text, then
 * blank. `mqtt_effective` resolves slice-over-table, so an untouched field
 * never posts and the file keeps whatever it said. */
function tun(eff: number | undefined, slice: number | undefined, file: number | undefined): string {
  const v = eff ?? slice ?? file;
  return v === undefined ? "" : String(v);
}

function seedAir(file: MqttFile | null | undefined, eff: AirEffective | undefined, air: BusAirName): AirDraft {
  const slice: MqttAirSlice | undefined = file?.[air];
  // A slice that names no broker of its own inherits `[mqtt] url`, and the
  // field shows the value the session will actually dial rather than sitting
  // blank over a configured connection — the note under it says where the
  // value comes from, and only a field the operator moves is ever posted. A
  // slice whose own url is present but unparseable stays blank on purpose:
  // showing the shared one there would describe a connection the session does
  // not make. Same chain for the username.
  const sliceUrl = slice?.url;
  const sliceUser = slice?.username;
  return {
    url:
      typeof sliceUrl === "string"
        ? sliceUrl
        : sliceUrl !== undefined
          ? ""
          : typeof file?.url === "string"
            ? file.url
            : eff?.broker ?? "",
    username:
      typeof sliceUser === "string"
        ? sliceUser
        : sliceUser !== undefined
          ? ""
          : typeof file?.username === "string"
            ? file.username
            : "",
    topic_root: slice?.topic_root ?? "",
    client_id: slice?.client_id ?? "",
    // `encryption` falls back to firmware's default because the switch has to
    // show one thing; Meshtastic-only, and the MeshCore slice never carries it.
    encryption: slice?.encryption !== false,
    gateway_id: slice?.gateway_id ?? "",
    qos: tun(eff?.qos, slice?.qos, file?.qos),
    keepalive_s: tun(eff?.keepalive_s, slice?.keepalive_s, file?.keepalive_s),
    status_interval_s: tun(eff?.status_interval_s, slice?.status_interval_s, file?.status_interval_s),
    metrics_interval_s: tun(eff?.metrics_interval_s, slice?.metrics_interval_s, file?.metrics_interval_s),
  };
}

/** The one notice every write ends in, in the dashboard's shared words: **Config
 * updated** plus the live line that waits for the daemon to come back on the file
 * it just got (the bus reads its config at startup, so this write has a second
 * half), the daemon's clause and paths, and its warnings exactly as it wrote them.
 * Nothing here restates a flag. */
function describe(res: MqttWriteResult, reload: () => void): WriteOutcomeProps {
  return writeOutcome(res, reload);
}

/**
 * The `[mqtt]` card, mounted on `/config`. It reads its subjects itself rather
 * than being handed them, because they live on two endpoints that say different
 * things: `GET /api/config/effective`'s `mqtt_file` / `mqtt_effective` (the
 * **file**, which is what this card edits) and `GET /api/status`'s `mqtt` (the
 * **run**, as each publisher thread reported it).
 */
export function MqttPanel({
  matchesRunning,
  onWritten,
}: {
  /** `GET /api/config`'s flag, from the page that already polls it: false means a
   * write is already pending a restart, which the card should say before a write,
   * not only after one. */
  matchesRunning?: boolean | null;
  /** Lets the page behind the card re-read what it is showing (the editor, the
   * derived plan) after this card has written the file. */
  onWritten?: () => void;
}) {
  const credential = useAuth().version();
  const { data: effective, refresh: reloadFile } = usePoll<Effective>(
    () => get<Effective>("/api/config/effective"),
    10000,
    [credential],
  );
  const { data: status } = usePoll<Status>(() => get<Status>("/api/status"), 5000, [credential]);
  const file = effective?.mqtt_file;
  const eff = (effective as EffectiveWithBus | undefined)?.mqtt_effective;
  const live = status?.mqtt;

  // The two switches that are one decision for both sessions, seeded from the
  // file. The baseline moves only when the file does (and the switches are clean)
  // or when a write has just carried them, so "moved" means what the next Save
  // would post.
  const swSeed = useMemo(
    () => ({ enabled: file?.enabled === true, plaintext: file?.plaintext === true }),
    [file],
  );
  const [sw, setSw] = useState(swSeed);
  const [swBase, setSwBase] = useState(swSeed);
  const dirtySw = sw.enabled !== swBase.enabled || sw.plaintext !== swBase.plaintext;
  useEffect(() => {
    if (!dirtySw) {
      setSw(swSeed);
      setSwBase(swSeed);
    }
    // Only the seed's arrival re-seeds: `dirtySw` is read, not a dependency, so
    // a clean write's own baseline move cannot wipe the drafts below.
  }, [swSeed]);

  const set = (patch: Partial<typeof sw>) => setSw((s) => ({ ...s, ...patch }));

  /** A write landed: re-read this card's half now, not on the next poll tick,
   * and let the page behind re-read whatever it shows. The sections' removal
   * path shares it — a removal writes the same file. */
  const afterWrite = () => {
    reloadFile();
    onWritten?.();
  };

  /** One section's Save: that protocol's slice, plus the two switches when they
   * moved. The route refuses any top-level broker key, so none is ever sent. */
  const submit = async (air: BusAirName, slice: MqttAirWrite): Promise<WriteOutcomeProps> => {
    const body: MqttWrite = {};
    if (air === "meshtastic") body.meshtastic = slice;
    else body.meshcore = slice;
    if (sw.enabled !== swBase.enabled) body.enabled = sw.enabled;
    if (sw.plaintext !== swBase.plaintext) body.plaintext = sw.plaintext;
    const res = await postMqtt(body);
    afterWrite();
    // The switches rode along when they moved, so the file now holds them.
    setSwBase(sw);
    return describe(res, afterWrite);
  };

  return (
    <div className="mqtt-card">
      {file === undefined ? (
        <div className="notice">
          <Info size={16} />
          <span>Reading the MQTT configuration…</span>
        </div>
      ) : file === null ? (
        <div className="notice">
          <Info size={16} />
          <span>No readable configuration file — there is no <b>[mqtt]</b> table to edit.</span>
        </div>
      ) : (
        <>
          {/* The two switches that are one decision for both sessions. */}
          <div className="mqtt-head">
            <label className="mqtt-toggle">
              <input
                type="checkbox"
                checked={sw.enabled}
                onChange={(e) => set({ enabled: e.target.checked })}
              />
              <span>
                <b>Publish to a broker</b>
                <i>{sw.enabled ? "MQTT publishing on" : "MQTT publishing off"}</i>
              </span>
            </label>
            <label className="mqtt-toggle">
              <input
                type="checkbox"
                checked={sw.plaintext}
                onChange={(e) => set({ plaintext: e.target.checked })}
              />
              <span>
                <b>Include MeshCore decoded text</b>
                <i>{sw.plaintext ? "decoded text in MQTT messages" : "decoded text omitted"}</i>
              </span>
            </label>
          </div>

          {matchesRunning === false ? (
            <span className="badge amber mqtt-pending">restart to apply</span>
          ) : null}

          <AirSection
            air="meshtastic"
            file={file}
            eff={eff?.meshtastic}
            live={live?.meshtastic}
            sharedDirty={dirtySw}
            submit={submit}
            afterWrite={afterWrite}
          />
          <AirSection
            air="meshcore"
            file={file}
            eff={eff?.meshcore}
            live={live?.meshcore}
            sharedDirty={dirtySw}
            submit={submit}
            afterWrite={afterWrite}
          />
        </>
      )}
    </div>
  );
}

/** The CoreScope (`meshcoretomqtt`) disclosure inside the MeshCore section.
 *
 * A second session on the MeshCore broker above — same URL, credential,
 * QoS and keepalive — so this card holds only its own topic levels,
 * cadence and client id, and its own Save posting only
 * `{meshcore: {corescope: …}}`. The fields seed from the file's
 * sub-table (`mqtt_file`), the preview from the resolved `corescope`
 * row in `mqtt_effective`; neither is inferred from the other. There is
 * no live row for it yet: the session reports only through the event
 * ring, so this card says what the *file* will arm and nothing about the
 * socket. */
interface CoreScopeDraft {
  enabled: boolean;
  region: string;
  observer_id: string;
  origin: string;
  status_interval_s: string;
  client_id: string;
}

function CoreScopeSection({
  file,
  eff,
  afterWrite,
}: {
  file: MqttFile;
  eff: CoreScopeEffective | undefined;
  afterWrite: () => void;
}) {
  const cs = file.meshcore?.corescope;
  const seed = useMemo<CoreScopeDraft>(
    () => ({
      enabled: cs?.enabled === true,
      region: cs?.region ?? "",
      observer_id: cs?.observer_id ?? "",
      origin: cs?.origin ?? "",
      status_interval_s: String(cs?.status_interval_s ?? eff?.status_interval_s ?? 60),
      client_id: cs?.client_id ?? "",
    }),
    [cs, eff],
  );
  const [d, setD] = useState(seed);
  const [base, setBase] = useState(seed);
  const dirty = useMemo(() => JSON.stringify(d) !== JSON.stringify(base), [d, base]);
  useEffect(() => {
    if (!dirty) {
      setD(seed);
      setBase(seed);
    }
    // Only the seed's arrival re-seeds, like the sections above.
  }, [seed]);
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);

  const set = <K extends keyof CoreScopeDraft>(key: K, value: CoreScopeDraft[K]) =>
    setD((prev) => ({ ...prev, [key]: value }));

  /** Only what moved, in the object form the route accepts. A blank
   * `observer_id` / `origin` / `client_id` is a real edit: `""` removes
   * the key and the daemon's fallback answers again. */
  function body(): { corescope: CoreScopeWrite } | null {
    const out: CoreScopeWrite = {};
    if (d.enabled !== base.enabled) out.enabled = d.enabled;
    if (d.region.trim() !== base.region.trim()) out.region = d.region.trim();
    if (d.observer_id.trim() !== base.observer_id.trim())
      out.observer_id = d.observer_id.trim();
    if (d.origin.trim() !== base.origin.trim()) out.origin = d.origin.trim();
    if (d.status_interval_s.trim() !== base.status_interval_s.trim()) {
      const v = whole(d.status_interval_s);
      if (v !== undefined) out.status_interval_s = v;
    }
    if (d.client_id.trim() !== base.client_id.trim()) out.client_id = d.client_id.trim();
    return Object.keys(out).length === 0 ? null : { corescope: out };
  }

  const save = async () => {
    const inner = body();
    if (!inner) return;
    setBusy(true);
    setOutcome(null);
    try {
      const written = d;
      setOutcome(await describe(await postMqtt({ meshcore: inner }), afterWrite));
      setBase(written);
    } catch (e) {
      const err = e as ApiError;
      setOutcome({
        kind: "err",
        title: err.code ? `Refused · ${err.code}` : "Refused",
        line: err.message ?? "the write failed",
        details: ["Nothing was written."],
      });
    } finally {
      setBusy(false);
    }
  };

  const preview = eff?.topic_root;
  return (
    <details className="inline-help mqtt-adv">
      <summary>
        CoreScope (meshcoretomqtt) — {d.enabled ? "on" : "off"}
      </summary>
      <div className="mqtt-cs-body">
        <div className="mqtt-grid">
          <label className="mqtt-toggle">
            <input
              type="checkbox"
              checked={d.enabled}
              onChange={(e) => set("enabled", e.target.checked)}
            />
            <span>
              <b>Publish CoreScope packets</b>
              <i>{d.enabled ? "raw MeshCore frames on the CoreScope tree" : "off"}</i>
            </span>
          </label>
          <label className="field">
            <span>Region</span>
            <input
              className="input mono"
              type="text"
              autoComplete="off"
              spellCheck={false}
              value={d.region}
              placeholder="EWR"
              onChange={(e) => set("region", e.target.value)}
            />
          </label>
          <label className="field">
            <span>Observer ID</span>
            <input
              className="input mono"
              type="text"
              autoComplete="off"
              spellCheck={false}
              value={d.observer_id}
              placeholder={eff?.observer_id ?? "radio name"}
              onChange={(e) => set("observer_id", e.target.value)}
            />
          </label>
          <label className="field">
            <span>Origin (display name)</span>
            <input
              className="input mono"
              type="text"
              autoComplete="off"
              spellCheck={false}
              value={d.origin}
              placeholder="observer ID"
              onChange={(e) => set("origin", e.target.value)}
            />
          </label>
          <label className="field">
            <span>Status interval (seconds)</span>
            <input
              className="input mono"
              type="text"
              inputMode="numeric"
              autoComplete="off"
              value={d.status_interval_s}
              onChange={(e) => set("status_interval_s", e.target.value)}
            />
          </label>
          <label className="field">
            <span>Client ID</span>
            <input
              className="input mono"
              type="text"
              autoComplete="off"
              spellCheck={false}
              value={d.client_id}
              placeholder={eff?.client_id ?? "rustrepeater-<radio>-corescope"}
              onChange={(e) => set("client_id", e.target.value)}
            />
          </label>
        </div>
        <p className="n">
          Uses the MeshCore broker, credential and QoS above.{" "}
          {preview ? `Publishes on ${preview}.` : "Set a region and observer ID to see the topic."}
        </p>
        <div className="mqtt-foot">
          {dirty ? (
            <button
              type="button"
              className="btn ghost"
              disabled={busy}
              onClick={() => {
                setD(seed);
                setBase(seed);
                setOutcome(null);
              }}
            >
              Discard
            </button>
          ) : null}
          <button
            type="button"
            className="btn primary"
            disabled={busy || !dirty}
            onClick={() => void save()}
          >
            <Save size={15} />
            {busy ? "Saving…" : "Save CoreScope settings"}
          </button>
        </div>
        {outcome ? <WriteOutcome {...outcome} /> : null}
      </div>
    </details>
  );
}

/** One protocol's whole story: its live row, its fields, its Advanced tunables,
 * its password field, and the Save that posts only its slice. */
function AirSection({
  air,
  file,
  eff,
  live,
  sharedDirty,
  submit,
  afterWrite,
}: {
  air: BusAirName;
  file: MqttFile;
  eff: AirEffective | undefined;
  live: BusView | undefined;
  /** A header switch moved, so this Save would post it even over a clean slice. */
  sharedDirty: boolean;
  submit: (air: BusAirName, slice: MqttAirWrite) => Promise<WriteOutcomeProps>;
  /** Re-reads after a write — the removal below writes the same file. */
  afterWrite: () => void;
}) {
  const name = air === "meshtastic" ? "Meshtastic" : "MeshCore";
  const seed = useMemo(() => seedAir(file, eff, air), [file, eff, air]);
  const [d, setD] = useState(seed);
  const [base, setBase] = useState(seed);
  const dirty = useMemo(() => JSON.stringify(d) !== JSON.stringify(base), [d, base]);
  useEffect(() => {
    if (!dirty) {
      setD(seed);
      setBase(seed);
    }
    // Only the seed's arrival re-seeds — same rule as the parent's switches.
  }, [seed]);

  const set = <K extends keyof AirDraft>(key: K, value: AirDraft[K]) =>
    setD((prev) => ({ ...prev, [key]: value }));

  // The typed password lives inside this mounted section and nowhere else: not
  // in the draft (which is serialised for the dirty check), not in storage, and
  // cleared on submit and on unmount like the card's fields were.
  const [pw, setPw] = useState("");
  const [askRemove, setAskRemove] = useState(false);
  useEffect(
    () => () => {
      setPw("");
    },
    [],
  );

  // The file's own text for this slice, which is what the field edits.
  const slice = file[air];
  const ownUrl = typeof slice?.url === "string";
  const urlUnparseable = typeof slice?.url === "object" && slice.url !== null;
  const sharedUrl = typeof file.url === "string";
  const sharedUnparseable = file.url !== undefined && !sharedUrl;
  // No broker anywhere for this protocol: the field is blank and nothing resolves.
  const noBroker = !ownUrl && !urlUnparseable && !sharedUrl && !sharedUnparseable && !eff?.broker;
  // The credential's state is this protocol's slice's own. The placeholder
  // follows the file's own `password` line, never a guess about another chain.
  const pwStated = slice?.password?.set === true;
  const pwEnvRaw = slice?.password_env;
  const pwEnv = typeof pwEnvRaw === "string" && pwEnvRaw.length > 0 ? pwEnvRaw : null;

  /** Only what moved, in the object form the route accepts. A slice url that
   * moved to blank is a real edit: `""` removes the key and the protocol falls
   * back to the shared default. A typed password rides this Save — an empty
   * field means "did not move", never "remove"; removal is `removePassword`. */
  function sliceBody(): MqttAirWrite {
    const out: MqttAirWrite = {};
    if (d.url.trim() !== base.url.trim()) out.url = d.url.trim();
    if (d.username.trim() !== base.username.trim()) out.username = d.username.trim();
    if (pw !== "") out.password = pw;
    if (d.topic_root.trim() !== base.topic_root.trim()) out.topic_root = d.topic_root.trim();
    if (d.client_id.trim() !== base.client_id.trim()) out.client_id = d.client_id.trim();
    if (air === "meshtastic") {
      if (d.encryption !== base.encryption) out.encryption = d.encryption;
      // Blank gateway_id means "let the daemon resolve it again" — a file with
      // no `gateway_id` at all, not a node id of `""`.
      if (d.gateway_id.trim() !== base.gateway_id.trim()) out.gateway_id = d.gateway_id.trim();
    }
    for (const key of ["qos", "keepalive_s", "status_interval_s", "metrics_interval_s"] as const) {
      if (d[key].trim() === base[key].trim()) continue;
      const value = whole(d[key]);
      if (value !== undefined) out[key] = value;
    }
    return out;
  }

  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);

  const save = async () => {
    setBusy(true);
    setOutcome(null);
    try {
      const written = d;
      setOutcome(await submit(air, sliceBody()));
      // The file now holds these values; adopting them as the baseline keeps
      // the drafts from flashing the old seed while the re-read lands. The
      // password rode the write and is spent: the field clears, and the
      // placeholder's state comes from the re-read.
      setBase(written);
      setPw("");
      setAskRemove(false);
    } catch (e) {
      const err = e as ApiError;
      setOutcome({
        kind: "err",
        title: err.code ? `Refused · ${err.code}` : "Refused",
        // The daemon's words, verbatim: a refusal is the one prose this page
        // never rephrases.
        line: err.message ?? "the write failed",
        details: ["Nothing was written."],
      });
    } finally {
      setBusy(false);
    }
  };

  /** Removal is its own one-key write (`""` is the route's removal), behind the
   * two-step — a stored password is never removed by clearing the field, and a
   * half-edited field never rides a removal. */
  const removePassword = async () => {
    setBusy(true);
    setOutcome(null);
    try {
      const body: MqttWrite =
        air === "meshtastic" ? { meshtastic: { password: "" } } : { meshcore: { password: "" } };
      const res = await postMqtt(body);
      setAskRemove(false);
      setPw("");
      setOutcome(describe(res, afterWrite));
    } catch (e) {
      const err = e as ApiError;
      setOutcome({
        kind: "err",
        title: err.code ? `Refused · ${err.code}` : "Refused",
        line: err.message ?? "the write failed",
        details: ["Nothing was written."],
      });
    } finally {
      setBusy(false);
    }
  };

  const discard = () => {
    setD(seed);
    setBase(seed);
    setPw("");
    setAskRemove(false);
    setOutcome(null);
  };

  const nothingToSend = Object.keys(sliceBody()).length === 0 && !sharedDirty;

  return (
    <section className="mqtt-air">
      <div className="mqtt-air-head">
        <b>{name}</b>
        <span className="mqtt-air-sub">
          {air === "meshtastic" ? "Meshtastic ServiceEnvelope" : "MeshCore JSON messages"}
        </span>
      </div>

      <AirLive view={live} />

      <div className="mqtt-grid">
        <label className="field">
          <span>Broker URL</span>
          <input
            className="input mono"
            type="text"
            inputMode="url"
            autoComplete="off"
            spellCheck={false}
            value={d.url}
            placeholder={PLACEHOLDER.url}
            onChange={(e) => set("url", e.target.value)}
          />
          {urlUnparseable ? (
            <span className="mqtt-key-note warn">not shown — invalid URL</span>
          ) : noBroker ? (
            <span className="mqtt-key-note warn">no broker URL set</span>
          ) : !ownUrl && sharedUnparseable ? (
            <span className="mqtt-key-note warn">the file's broker URL could not be read</span>
          ) : null}
        </label>

        <label className="field">
          <span>Username</span>
          <input
            className="input mono"
            type="text"
            autoComplete="off"
            spellCheck={false}
            value={d.username}
            placeholder="not set"
            onChange={(e) => set("username", e.target.value)}
          />
        </label>

        <label className="field">
          <span>Broker password</span>
          <input
            className="input"
            type="password"
            autoComplete="new-password"
            value={pw}
            placeholder={pwStated ? "set — enter to replace" : "enter a broker password"}
            onChange={(e) => setPw(e.target.value)}
          />
          {pwEnv || pwStated ? (
            <span className="mqtt-key-note">
              {pwEnv ? (
                <>
                  from environment variable <code>{pwEnv}</code>
                  {pwStated ? "; " : ""}
                </>
              ) : null}
              {pwStated ? (
                askRemove ? (
                  <>
                    remove <code>[mqtt.{air}] password</code>?{" "}
                    <button
                      type="button"
                      className="btn ghost sm"
                      disabled={busy}
                      onClick={() => void removePassword()}
                    >
                      Remove it
                    </button>{" "}
                    <button
                      type="button"
                      className="btn ghost sm"
                      disabled={busy}
                      onClick={() => setAskRemove(false)}
                    >
                      Keep it
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busy}
                    onClick={() => setAskRemove(true)}
                  >
                    Remove password
                  </button>
                )
              ) : null}
            </span>
          ) : null}
        </label>

        <label className="field">
          <span>Topic root</span>
          <input
            className="input mono"
            type="text"
            autoComplete="off"
            spellCheck={false}
            value={d.topic_root}
            placeholder={air === "meshtastic" ? PLACEHOLDER.rootMt : PLACEHOLDER.rootMc}
            onChange={(e) => set("topic_root", e.target.value)}
          />
        </label>

        <label className="field">
          <span>Client ID</span>
          <input
            className="input mono"
            type="text"
            autoComplete="off"
            spellCheck={false}
            value={d.client_id}
            placeholder={air === "meshtastic" ? PLACEHOLDER.idMt : PLACEHOLDER.idMc}
            onChange={(e) => set("client_id", e.target.value)}
          />
        </label>

        {air === "meshtastic" ? (
          <>
            <label className="field">
              <span>Gateway ID</span>
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                value={d.gateway_id}
                placeholder="from [device] / [nodeinfo]"
                onChange={(e) => set("gateway_id", e.target.value)}
              />
            </label>

            <label className="mqtt-toggle">
              <input
                type="checkbox"
                checked={d.encryption}
                onChange={(e) => set("encryption", e.target.checked)}
              />
              <span>
                <b>Publish encrypted packet data</b>
                <i>{d.encryption ? "encrypted packet data" : "decrypted packet data only"}</i>
              </span>
            </label>
          </>
        ) : null}
      </div>

      <details className="inline-help mqtt-adv">
        <summary>Advanced</summary>
        <div className="mqtt-adv-body">
          <label className="field">
            <span>QoS</span>
            <input
              className="input mono"
              type="text"
              inputMode="numeric"
              autoComplete="off"
              value={d.qos}
              onChange={(e) => set("qos", e.target.value)}
            />
          </label>
          <label className="field">
            <span>Keepalive (seconds)</span>
            <input
              className="input mono"
              type="text"
              inputMode="numeric"
              autoComplete="off"
              value={d.keepalive_s}
              onChange={(e) => set("keepalive_s", e.target.value)}
            />
          </label>
          <label className="field">
            <span>Status interval (seconds)</span>
            <input
              className="input mono"
              type="text"
              inputMode="numeric"
              autoComplete="off"
              value={d.status_interval_s}
              onChange={(e) => set("status_interval_s", e.target.value)}
            />
          </label>
          <label className="field">
            <span>Metrics interval (seconds)</span>
            <input
              className="input mono"
              type="text"
              inputMode="numeric"
              autoComplete="off"
              value={d.metrics_interval_s}
              onChange={(e) => set("metrics_interval_s", e.target.value)}
            />
          </label>
        </div>
      </details>

      {air === "meshcore" ? (
        <CoreScopeSection file={file} eff={eff?.corescope} afterWrite={afterWrite} />
      ) : null}

      <div className="mqtt-foot">
        {dirty || pw !== "" ? (
          <button type="button" className="btn ghost" disabled={busy} onClick={discard}>
            Discard
          </button>
        ) : null}
        <button
          type="button"
          className="btn primary"
          disabled={busy || nothingToSend}
          onClick={() => void save()}
        >
          <Save size={15} />
          {busy ? "Saving…" : `Save ${name} broker settings`}
        </button>
      </div>

      {outcome ? <WriteOutcome {...outcome} /> : null}
    </section>
  );
}

/** One airframe's live row — what its publisher thread told the daemon, which
 * the form cannot know: the form is a file and this is a socket. Every value
 * was pushed at CONNACK, at a failed connect or at a clean DISCONNECT; nothing
 * here is derived on the page from a config value. */
function AirLive({ view }: { view: BusView | undefined }) {
  if (!view) {
    return (
      <div className="mqtt-air-live">
        <span className="badge dim">no MQTT status reported</span>
      </div>
    );
  }
  const state = !view.configured
    ? "publishing off"
    : view.connected
      ? "connected and publishing"
      : "broker configured, not connected";
  const tone = !view.configured ? "dim" : view.connected ? "teal" : "red";
  return (
    <div className="mqtt-air-live">
      <div className="mqtt-live-head">
        <span className={`badge ${tone}`}>{state}</span>
        <span className="chip" title="written to the broker socket; not a delivery acknowledgement">
          {view.publishes} messages written to broker
        </span>
      </div>
      {view.last_error ? <p className="n">last error: {view.last_error}</p> : null}
      {view.note ? <p className="n">{view.note}</p> : null}
    </div>
  );
}
