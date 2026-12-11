import { useEffect, useMemo, useState } from "react";
import { Info, Radio, Save } from "lucide-react";
import {
  ApiError,
  get,
  postMqtt,
  type BusAirName,
  type BusView,
  type Effective,
  type MqttAirSlice,
  type MqttFile,
  type MqttWrite,
  type MqttWriteResult,
  type Status,
} from "../api";
import { MqttPasswordCard } from "./MqttPasswordCard";
import { useAuth } from "../context/AuthContext";
import { usePoll } from "../hooks/usePoll";
import { restartLine, WriteOutcome, type WriteOutcomeProps } from "./WriteOutcome";
import "../styles/mqtt.css";

/**
 * The `[mqtt]` card: the bus as the **file** has it, editable, beside the bus as
 * the **run** reports it.
 *
 * Two subjects, kept visibly apart. The route writes a file and does not retune a
 * live publisher, so the form reads `effective.mqtt_file` and the strip above it
 * reads `GET /api/status`'s `mqtt`. Neither is inferred from the other: a card
 * that showed only the file would imply that saving moved a socket, and a card
 * that showed only the run cannot be edited.
 *
 * **The bus is per airframe.** One `[mqtt]` table, two publisher sessions, two
 * topic trees: Meshtastic's is firmware's contract (binary `ServiceEnvelope` on
 * `msh/<region>/2/e/<channel>/!<gateway>` — what a stock Meshtastic client or
 * `meshmonitor` subscribes to), MeshCore's is this project's own JSON rows under
 * `rustrepeater/meshcore`, because the MeshCore reference tree ships no MQTT to
 * follow. So the live strip renders one row per airframe and the form groups its
 * per-airframe keys into two sections; the shared keys (broker, credentials,
 * QoS, intervals, plaintext) stay one section because they really are one value.
 *
 * The form seeds from what the file **states**. A key the file omits is left blank
 * and tagged `not in the file`, not filled with a default copied into this
 * component: an input that displayed `msh` in a file that says nothing would make
 * an untouched Save claim a key the operator never wrote. Only fields whose text
 * actually moved go in the body, because an absent field keeps the file's value —
 * which is the only way a password the file already holds stays alone.
 *
 * **This form holds no password field.** The broker password is a card of its own
 * (`MqttPasswordCard`), because a secret written on its own needs a button of its
 * own: as a field in this grid it was saved by a Save button that only appeared
 * once some other field had moved. What stays here is the credential *state* —
 * file, variable, or neither — which is not a secret and is what the operator
 * reads to know whether the bus can dial at all.
 *
 * `new_toml` and `diff` come back from the route and are deliberately **not**
 * rendered, as on `/channels`: a page must not paint server text on the assumption
 * the server masked the secret line.
 */

/** The shared keys' form fields: text for everything numeric or free-form (an
 * empty string is "the file does not state this"), plus the plaintext switch. */
interface Draft {
  enabled: boolean;
  url: string;
  plaintext: boolean;
  qos: string;
  keepalive_s: string;
  status_interval_s: string;
  metrics_interval_s: string;
}

/** One airframe's slice: the broker URL and the two keys its table may move,
 * plus Meshtastic's own two. Same rule as the shared draft — blank means the
 * file does not state it. */
interface AirDraft {
  url: string;
  topic_root: string;
  client_id: string;
  encryption: boolean;
  gateway_id: string;
}

/** Placeholders only, and only because the daemon's own refusals name these same
 * numbers. Never a `value`: that would turn an unstated key into one the operator
 * appears to have written. */
const PLACEHOLDER = {
  url: "mqtt://host:1883",
  rootMt: "msh",
  rootMc: "rustrepeater/meshcore",
  idMt: "rustrepeater-<radio>-mt",
  idMc: "rustrepeater-<radio>-mc",
  qos: "0",
  keepalive_s: "30",
  status_interval_s: "30",
  metrics_interval_s: "60",
} as const;

const BLANK: Draft = {
  enabled: false,
  url: "",
  plaintext: false,
  qos: "",
  keepalive_s: "",
  status_interval_s: "",
  metrics_interval_s: "",
};

/** The file's keys into form fields. An absent key stays absent; `encryption`
 * falls back to firmware's default because the switch has to show one thing, and
 * the tag beside it says the file does not state it. */
function seed(file: MqttFile): Draft {
  return {
    enabled: file.enabled === true,
    // `url` is answered as the parsed `mqtt://host:port`, or as `{unparseable:
    // true}` when the file's URL cannot be read at all — a refusal waiting at
    // startup, not a value to edit over. Blank in that case, and the field says why.
    url: typeof file.url === "string" ? file.url : "",
    plaintext: file.plaintext === true,
    qos: file.qos === undefined ? "" : String(file.qos),
    keepalive_s: file.keepalive_s === undefined ? "" : String(file.keepalive_s),
    status_interval_s: file.status_interval_s === undefined ? "" : String(file.status_interval_s),
    metrics_interval_s: file.metrics_interval_s === undefined ? "" : String(file.metrics_interval_s),
  };
}

function seedAir(slice: MqttAirSlice | undefined): AirDraft {
  return {
    // Same convention as the shared `url`: `{unparseable: true}` seeds blank,
    // and the field's own note says why.
    url: typeof slice?.url === "string" ? slice.url : "",
    topic_root: slice?.topic_root ?? "",
    client_id: slice?.client_id ?? "",
    encryption: slice?.encryption !== false,
    gateway_id: slice?.gateway_id ?? "",
  };
}

/** Which keys the file itself wrote, so an inherited default can be labelled as
 * one instead of looking like a choice the operator made. */
function stated(file: MqttFile): Record<keyof Draft, boolean> {
  return {
    enabled: file.enabled !== undefined,
    url: file.url !== undefined,
    plaintext: file.plaintext !== undefined,
    qos: file.qos !== undefined,
    keepalive_s: file.keepalive_s !== undefined,
    status_interval_s: file.status_interval_s !== undefined,
    metrics_interval_s: file.metrics_interval_s !== undefined,
  };
}

function statedAir(slice: MqttAirSlice | undefined): Record<keyof AirDraft, boolean> {
  return {
    url: slice?.url !== undefined,
    topic_root: slice?.topic_root !== undefined,
    client_id: slice?.client_id !== undefined,
    // `encryption` and `gateway_id` live in `[mqtt.meshtastic]`; a MeshCore slice
    // carrying either is refused by the route, so their tags are never shown.
    encryption: slice?.encryption !== undefined,
    gateway_id: slice?.gateway_id !== undefined,
  };
}

function whole(text: string): number | undefined {
  const t = text.trim();
  if (t === "") return undefined;
  const n = Number(t);
  return Number.isFinite(n) ? Math.trunc(n) : undefined;
}

/** A skip reason in words an operator can act on. The daemon's keys are exact; an
 * unknown one prints as itself rather than being renamed by guesswork. */
const SKIP_NOTES: Record<string, string> = {
  meshcore: "no Meshtastic envelope to carry it",
  no_gateway_id: "no gateway id, so no topic",
  no_channel_name: "no channel name to resolve",
  no_ciphertext: "ciphertext not kept",
  not_decrypted: "frame could not be opened",
  ring_wrap: "ring wrapped before the read",
};

/** The one notice every write ends in: the daemon's own clause, the paths in
 *  chips, and its warnings as it wrote them. Nothing here restates a flag. */
function describe(res: MqttWriteResult): WriteOutcomeProps {
  return {
    kind: "ok",
    title: res.changed ? "Written" : "Nothing written",
    line: res.note ?? (res.changed ? restartLine(res.restart_required) : null),
    warnings: res.warnings ?? [],
    wrote: res.written,
    backup: res.backup ?? null,
  };
}

/**
 * The `[mqtt]` card, mounted on `/config`. It reads its two subjects itself rather
 * than being handed them, because they live on two endpoints that say different
 * things: `GET /api/config/effective`'s `mqtt_file` (the **file**, which is what
 * this card edits — the same half `/channels` reads for the same reason) and
 * `GET /api/status`'s `mqtt` (the **run**, as the publisher thread reported it).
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
  const live = status?.mqtt;
  const now = status?.now;
  const initial = useMemo(() => (file ? seed(file) : BLANK), [file]);
  const initialMt = useMemo(() => seedAir(file?.meshtastic), [file]);
  const initialMc = useMemo(() => seedAir(file?.meshcore), [file]);
  const known = useMemo(() => (file ? stated(file) : stated({})), [file]);
  const knownMt = useMemo(() => statedAir(file?.meshtastic), [file]);
  const knownMc = useMemo(() => statedAir(file?.meshcore), [file]);
  const [draft, setDraft] = useState<Draft>(initial);
  const [draftMt, setDraftMt] = useState<AirDraft>(initialMt);
  const [draftMc, setDraftMc] = useState<AirDraft>(initialMc);
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);

  // Re-seed when the file's table changes underneath the page — after a write, or
  // after an operator who edited the file by hand. Never while the draft holds
  // unsent edits: those belong to the operator, and a poll does not own them.
  useEffect(() => {
    if (!dirty) {
      setDraft(initial);
      setDraftMt(initialMt);
      setDraftMc(initialMc);
    }
  }, [initial, initialMt, initialMc, dirty]);

  const unparseable = typeof file?.url === "object" && file.url !== null;
  const unparseableMt =
    typeof file?.meshtastic?.url === "object" && file?.meshtastic?.url !== null;
  const unparseableMc =
    typeof file?.meshcore?.url === "object" && file?.meshcore?.url !== null;
  const pwStated = file?.password?.set === true;
  const pwEnv = file?.password_env;

  const set = <K extends keyof Draft>(key: K, value: Draft[K]) => {
    setDraft((d) => ({ ...d, [key]: value }));
    setDirty(true);
  };
  const setMt = <K extends keyof AirDraft>(key: K, value: AirDraft[K]) => {
    setDraftMt((d) => ({ ...d, [key]: value }));
    setDirty(true);
  };
  const setMc = <K extends keyof AirDraft>(key: K, value: AirDraft[K]) => {
    setDraftMc((d) => ({ ...d, [key]: value }));
    setDirty(true);
  };

  /** Only what moved. A field the operator did not touch is absent from the body,
   * which is how the file's own text for it survives the rewrite. */
  function body(): MqttWrite {
    const b: MqttWrite = {};
    if (draft.enabled !== initial.enabled) b.enabled = draft.enabled;
    const url = draft.url.trim();
    if (url !== initial.url.trim() && url !== "") b.url = url;
    if (draft.plaintext !== initial.plaintext) b.plaintext = draft.plaintext;
    for (const key of ["qos", "keepalive_s", "status_interval_s", "metrics_interval_s"] as const) {
      if (draft[key].trim() === initial[key].trim()) continue;
      const value = whole(draft[key]);
      if (value !== undefined) b[key] = value;
    }
    const mt = airBody(draftMt, initialMt);
    if (mt) b.meshtastic = mt;
    const mc = airBody(draftMc, initialMc, "meshcore");
    if (mc) b.meshcore = mc;
    return b;
  }

  /** One airframe's slice of the body: only the keys that moved, and only the
   * object form the route accepts (a top-level `topic_root` is a 400). */
  function airBody(
    d: AirDraft,
    s: AirDraft,
    air: BusAirName = "meshtastic",
  ): MqttWrite["meshtastic"] | undefined {
    const out: NonNullable<MqttWrite["meshtastic"]> = {};
    let any = false;
    if (d.url.trim() !== s.url.trim()) {
      // A slice url that moved to blank is a real edit, not a keep: blank tells
      // the route to remove the key and the airframe inherits the shared broker.
      // The top-level `url` keeps its own blank guard — there, blank means
      // "leave the file alone".
      out.url = d.url.trim();
      any = true;
    }
    if (d.topic_root.trim() !== s.topic_root.trim()) {
      out.topic_root = d.topic_root.trim();
      any = true;
    }
    if (d.client_id.trim() !== s.client_id.trim()) {
      out.client_id = d.client_id.trim();
      any = true;
    }
    if (air === "meshtastic") {
      if (d.encryption !== s.encryption) {
        out.encryption = d.encryption;
        any = true;
      }
      if (d.gateway_id.trim() !== s.gateway_id.trim()) {
        // Blank means "let the daemon resolve it again", which is a file with no
        // `gateway_id` at all — not a node id of `""`.
        out.gateway_id = d.gateway_id.trim();
        any = true;
      }
    }
    return any ? out : undefined;
  }

  const edits = body();
  const nothingToSend = Object.keys(edits).length === 0;

  const write = async () => {
    setBusy(true);
    setOutcome(null);
    try {
      setOutcome(describe(await postMqtt(edits)));
      setDirty(false);
      // The file moved, so the card's own half must move with it now, not on the
      // next poll tick; the page behind may also be showing the file's text.
      reloadFile();
      onWritten?.();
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

  const discard = () => {
    setDraft(initial);
    setDraftMt(initialMt);
    setDraftMc(initialMc);
    setDirty(false);
    setOutcome(null);
  };

  /** A field label. The `not in the file` tag lives in the hint line instead:
   *  it is one more fact about the value, and a row of them beside the labels
   *  is what made the form hard to scan. */
  const label = (text: string) => <span>{text}</span>;

  return (
    <div className="mqtt-card">
      <BusLive live={live} now={now} />

      {file === undefined ? (
        <div className="notice">
          <Info size={16} />
          <span>
            {effective
              ? "No mqtt_file from this daemon — the strip above is all it can say."
              : "Reading the config file's [mqtt] table from GET /api/config/effective…"}
          </span>
        </div>
      ) : file === null ? (
        <div className="notice">
          <Info size={16} />
          <span>
            No readable config file, so no <b>[mqtt]</b> table to edit. Above is the run.
          </span>
        </div>
      ) : (
        <>
          {/* The secret's own card, and the first thing under the live rows: the
              row that says `the publisher did not start` and the control that
              answers it should not be a page apart. */}
          <MqttPasswordCard file={file} onWritten={reloadFile} />

          <label className="mqtt-toggle">
            <input
              type="checkbox"
              checked={draft.enabled}
              onChange={(e) => set("enabled", e.target.checked)}
            />
            <span>
              <b>Publish to a broker</b>
              {!dirty && !known.enabled ? <em className="mqtt-unstated">not in file</em> : null}
              <i>{draft.enabled ? "publishes on restart" : "nothing leaves this host"}</i>
            </span>
          </label>

          <div className="mqtt-grid">
            <label className="field">
              {label("Broker URL")}
              <input
                className="input mono"
                type="text"
                inputMode="url"
                autoComplete="off"
                spellCheck={false}
                value={draft.url}
                placeholder={PLACEHOLDER.url}
                onChange={(e) => set("url", e.target.value)}
              />
              {unparseable ? (
                <span className="mqtt-key-note warn">
                  not shown — unparseable; no password in the URL, no TLS
                </span>
              ) : (
                <span className="mqtt-key-note">
                  {!dirty && !known.url ? "not in file · " : null}
                  no password in the URL
                </span>
              )}
            </label>

            <label className="field">
              {label("QoS")}
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={draft.qos}
                placeholder={PLACEHOLDER.qos}
                onChange={(e) => set("qos", e.target.value)}
              />
              <span className="mqtt-key-note">
                {!dirty && !known.qos ? "not in file · " : null}
                0 or 1
              </span>
            </label>

            <label className="field">
              {label("Keepalive")}
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={draft.keepalive_s}
                placeholder={PLACEHOLDER.keepalive_s}
                onChange={(e) => set("keepalive_s", e.target.value)}
              />
              <span className="mqtt-key-note">
                {!dirty && !known.keepalive_s ? "not in file · " : null}
                seconds
              </span>
            </label>

            <label className="field">
              {label("Status every")}
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={draft.status_interval_s}
                placeholder={PLACEHOLDER.status_interval_s}
                onChange={(e) => set("status_interval_s", e.target.value)}
              />
              <span className="mqtt-key-note">
                {!dirty && !known.status_interval_s ? "not in file · " : null}
                seconds · retained + last will
              </span>
            </label>

            <label className="field">
              {label("Metrics every")}
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={draft.metrics_interval_s}
                placeholder={PLACEHOLDER.metrics_interval_s}
                onChange={(e) => set("metrics_interval_s", e.target.value)}
              />
              <span className="mqtt-key-note">
                {!dirty && !known.metrics_interval_s ? "not in file · " : null}
                seconds · 0 = off
              </span>
            </label>

            <label className="mqtt-toggle">
              <input
                type="checkbox"
                checked={draft.plaintext}
                onChange={(e) => set("plaintext", e.target.checked)}
              />
              <span>
                <b>Publish decoded text</b>
                {!dirty && !known.plaintext ? <em className="mqtt-unstated">not in file</em> : null}
                <i>MeshCore rows only</i>
              </span>
            </label>
          </div>

          {/* ── Meshtastic: firmware's contract ─────────────────────────────── */}
          <section className="mqtt-air">
            <div className="mqtt-air-head">
              <b>Meshtastic</b>
              <span className="mqtt-air-sub">
                firmware envelope · <code>root/2/e/…</code>
              </span>
            </div>
            <div className="mqtt-grid">
              <label className="field">
                {label("Broker URL")}
                <input
                  className="input mono"
                  type="text"
                  inputMode="url"
                  autoComplete="off"
                  spellCheck={false}
                  value={draftMt.url}
                  placeholder={PLACEHOLDER.url}
                  onChange={(e) => setMt("url", e.target.value)}
                />
                {unparseableMt ? (
                  <span className="mqtt-key-note warn">
                    not shown — unparseable; no password in the URL, no TLS
                  </span>
                ) : (
                  <span className="mqtt-key-note">
                    {!dirty && !knownMt.url ? "not in file · " : null}
                    blank = the shared broker above
                  </span>
                )}
              </label>

              <label className="field">
                {label("Topic root")}
                <input
                  className="input mono"
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={draftMt.topic_root}
                  placeholder={PLACEHOLDER.rootMt}
                  onChange={(e) => setMt("topic_root", e.target.value)}
                />
                <span className="mqtt-key-note">
                  {!dirty && !knownMt.topic_root ? "not in file · " : null}
                  plain <code>msh</code> takes the region from the scan plan
                </span>
              </label>

              <label className="field">
                {label("Client id")}
                <input
                  className="input mono"
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={draftMt.client_id}
                  placeholder={PLACEHOLDER.idMt}
                  onChange={(e) => setMt("client_id", e.target.value)}
                />
                <span className="mqtt-key-note">
                  {!dirty && !knownMt.client_id ? "not in file · " : null}
                  a fabric appends the radio name
                </span>
              </label>

              <label className="field">
                {label("Gateway node id")}
                <input
                  className="input mono"
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={draftMt.gateway_id}
                  placeholder="[device] node_id or [nodeinfo]"
                  onChange={(e) => setMt("gateway_id", e.target.value)}
                />
                <span className="mqtt-key-note">
                  {!dirty && !knownMt.gateway_id ? "not in file · " : null}
                  blank = derived from <code>[device]</code>/<code>[nodeinfo]</code>
                </span>
              </label>

              <label className="mqtt-toggle">
                <input
                  type="checkbox"
                  checked={draftMt.encryption}
                  onChange={(e) => setMt("encryption", e.target.checked)}
                />
                <span>
                  <b>Send encrypted packets</b>
                  {!dirty && !knownMt.encryption ? (
                    <em className="mqtt-unstated">not in file</em>
                  ) : null}
                  <i>{draftMt.encryption ? "ciphertext as heard" : "decrypted only"}</i>
                </span>
              </label>
            </div>
          </section>

          {/* ── MeshCore: this project's own rows ───────────────────────────── */}
          <section className="mqtt-air">
            <div className="mqtt-air-head">
              <b>MeshCore</b>
              <span className="mqtt-air-sub">
                JSON rows · <code>rustrepeater/meshcore</code>
              </span>
            </div>
            <div className="mqtt-grid">
              <label className="field">
                {label("Broker URL")}
                <input
                  className="input mono"
                  type="text"
                  inputMode="url"
                  autoComplete="off"
                  spellCheck={false}
                  value={draftMc.url}
                  placeholder={PLACEHOLDER.url}
                  onChange={(e) => setMc("url", e.target.value)}
                />
                {unparseableMc ? (
                  <span className="mqtt-key-note warn">
                    not shown — unparseable; no password in the URL, no TLS
                  </span>
                ) : (
                  <span className="mqtt-key-note">
                    {!dirty && !knownMc.url ? "not in file · " : null}
                    blank = the shared broker above
                  </span>
                )}
              </label>

              <label className="field">
                {label("Topic root")}
                <input
                  className="input mono"
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={draftMc.topic_root}
                  placeholder={PLACEHOLDER.rootMc}
                  onChange={(e) => setMc("topic_root", e.target.value)}
                />
                <span className="mqtt-key-note">
                  {!dirty && !knownMc.topic_root ? "not in file · " : null}
                  its own tree, never <code>msh</code>
                </span>
              </label>

              <label className="field">
                {label("Client id")}
                <input
                  className="input mono"
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={draftMc.client_id}
                  placeholder={PLACEHOLDER.idMc}
                  onChange={(e) => setMc("client_id", e.target.value)}
                />
                <span className="mqtt-key-note">
                  {!dirty && !knownMc.client_id ? "not in file · " : null}
                  a fabric appends the radio name
                </span>
              </label>
            </div>
          </section>

          <p className="mqtt-cred-state">
            {/* Where the credential comes from, in words and never a value: the
                file's stored password, an environment variable that outranks it
                while it is set, or neither. The card above this form is what
                writes it — this card keeps no password field, because the field
                and the Save it needed were two different things. */}
            {pwEnv
              ? pwStated
                ? `Credential: ${pwEnv} while it is set, the file's stored password otherwise.`
                : `Credential: ${pwEnv}, and no password is stored beside it.`
              : pwStated
                ? "Credential: the password stored in the file — never read back."
                : "Credential: none."}{" "}
            Set it in the card above.
          </p>

          <div className="mqtt-foot">
            <span className="mqtt-sub">
              {matchesRunning === false ? "restart pending" : "file matches run"}
            </span>
            <div className="mqtt-foot-group">
              {dirty ? (
                <button type="button" className="btn ghost" disabled={busy} onClick={discard}>
                  Discard
                </button>
              ) : null}
              <button
                type="button"
                className="btn primary"
                disabled={busy || nothingToSend}
                onClick={() => void write()}
              >
                <Save size={15} />
                {busy ? "Writing…" : "Save"}
              </button>
            </div>
          </div>

          {nothingToSend && dirty ? (
            <span className="mqtt-key-note">Nothing to send · blank = keep file value</span>
          ) : null}

          {outcome ? <WriteOutcome {...outcome} className="mqtt-outcome" /> : null}

          <details className="inline-help mqtt-help">
            <summary>About this card</summary>
            <div className="page-help-body">
              <p>
                <b>Save</b> rewrites <code>[mqtt]</code> in the config file; running publishers keep
                their connections.
              </p>
              <p>
                Fields tagged <code>not in file</code> stay blank and only what you changed is
                sent, so a key the file already holds survives an unrelated save.
              </p>
            </div>
          </details>
        </>
      )}
    </div>
  );
}

/** What the running publishers have told the daemon — the half the form cannot
 * know, because the form is a file and this is a socket. Every value here was
 * pushed by a publisher thread at CONNACK, at a failed connect or at a clean
 * DISCONNECT; nothing on this strip is derived on the page from a config value.
 * The bus is per airframe, so one compact row per session. */
function BusLive({
  live,
  now,
}: {
  live: { meshtastic: BusView; meshcore: BusView } | undefined;
  now: number | undefined;
}) {
  if (!live) {
    return (
      <div className="mqtt-live">
        <div className="mqtt-live-head">
          <span className="badge dim">
            <Radio size={12} /> bus
          </span>
          <span className="mqtt-key-note">
            no <code>mqtt</code> row from this daemon
          </span>
        </div>
      </div>
    );
  }
  return (
    <div className="mqtt-live">
      <div className="mqtt-live-head">
        <span className="badge dim">
          <Radio size={12} /> bus
        </span>
        <span className="mqtt-key-note">one publisher per protocol</span>
      </div>
      <BusLiveRow air="Meshtastic" view={live.meshtastic} now={now} />
      <BusLiveRow air="MeshCore" view={live.meshcore} now={now} />
    </div>
  );
}

/** One airframe's live row: state first, then the facts that explain it. */
function BusLiveRow({
  air,
  view,
  now,
}: {
  air: string;
  view: BusView;
  now: number | undefined;
}) {
  const since = view.since_epoch && now ? Math.max(0, now - view.since_epoch) : null;
  const skips = Object.entries(view.skipped ?? {});
  const badge = !view.configured ? "dim" : view.connected ? "teal" : "red";
  const badgeText = !view.configured ? "no bus" : view.connected ? "publishing" : "not connected";
  return (
    <div className="mqtt-air-live">
      <div className="mqtt-live-head">
        <span className="badge dim">{air}</span>
        <span className={`badge ${badge}`}>{badgeText}</span>
        {/* A session the table does not configure has answered everything the
            operator can ask about it in the badge and the note: printing
            `no broker`, `no client id`, `qos 0` and `0 written` beside it is
            four facts that all say the same nothing. */}
        {view.configured ? (
          <>
            <span className="mqtt-topic">{view.topic_root ? `${view.topic_root}/…` : "no topic root"}</span>
            {view.format ? <span className="badge dim">{view.format}</span> : null}
            {view.encryption !== undefined ? (
              <span className="badge dim">{view.encryption ? "encrypted as heard" : "decrypted only"}</span>
            ) : null}
            {view.plaintext ? <span className="badge amber">decoded text</span> : null}
          </>
        ) : null}
      </div>
      {view.configured ? (
        <div className="chips">
          <span className="chip">{view.broker ?? "no broker"}</span>
          <span className="chip">{view.client_id ?? "no client id"}</span>
          <span className="chip">qos {view.qos}</span>
          <span className="chip" title="not acknowledged unless qos = 1">
            {view.publishes} written
          </span>
          {view.gateway ? (
            <span className="chip mono">{view.gateway}</span>
          ) : view.format === "firmware" ? (
            <span className="chip">no gateway node id</span>
          ) : null}
          {since !== null ? <span className="chip">{since} s up</span> : null}
        </div>
      ) : null}
      {view.note ? <p className="n">{view.note}</p> : null}
      {view.last_error ? <p className="n">last error: {view.last_error}</p> : null}
      {skips.length ? (
        <div className="mqtt-skips">
          <span className="mqtt-sub">skipped</span>
          <div className="chips">
            {skips.map(([reason, n]) => (
              <span key={reason} className="chip" title={SKIP_NOTES[reason] ?? undefined}>
                <span className="mono">{reason}</span> {n}
              </span>
            ))}
          </div>
        </div>
      ) : null}
    </div>
  );
}