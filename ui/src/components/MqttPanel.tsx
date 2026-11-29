import { useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Info,
  Radio,
  RotateCcw,
  Save,
} from "lucide-react";
import {
  ApiError,
  get,
  postMqtt,
  type BusFormat,
  type BusView,
  type Effective,
  type MqttFile,
  type MqttWrite,
  type MqttWriteResult,
  type Status,
} from "../api";
import { useToken } from "../context/TokenContext";
import { usePoll } from "../hooks/usePoll";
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
 * The form seeds from what the file **states**. A key the file omits is left blank
 * and tagged `not in the file`, not filled with a default copied into this
 * component: an input that displayed `firmware` in a file that says nothing would
 * make an untouched Save claim a key the operator never wrote. Only fields whose
 * text actually moved go in the body, because an absent field keeps the file's
 * value — which is the only way a password the file already holds stays alone.
 *
 * The broker password is the one value this page writes and never reads: a
 * `password` input, no autofill, nothing in `localStorage`, cleared on submit and
 * on unmount. `POST /api/config/mqtt` is gated by `[web] key_edits` for exactly
 * that reason — a password typed into a browser over cleartext is readable on the
 * path — so a refused write repeats the server's remedy instead of a bare 403.
 * `new_toml` and `diff` come back from the route and are deliberately **not**
 * rendered, as on `/channels`: the page must not paint server text that contains
 * the key line on the assumption the server masked it.
 */

/** The form's fields: text for everything numeric or free-form (an empty string is
 * "the file does not state this"), plus the two switches and the format picker. */
interface Draft {
  enabled: boolean;
  url: string;
  client_id: string;
  topic_root: string;
  gateway_id: string;
  format: BusFormat;
  encryption: boolean;
  plaintext: boolean;
  qos: string;
  keepalive_s: string;
  status_interval_s: string;
  metrics_interval_s: string;
}

/** Placeholders only, and only because the daemon's own refusals name these same
 * numbers. Never a `value`: that would turn an unstated key into one the operator
 * appears to have written. */
const PLACEHOLDER = {
  url: "mqtt://host:1883",
  topic_root: "rustrepeater",
  client_id: "rustrepeater-<radio>",
  qos: "0",
  keepalive_s: "30",
  status_interval_s: "30",
  metrics_interval_s: "60",
} as const;

const BLANK: Draft = {
  enabled: false,
  url: "",
  client_id: "",
  topic_root: "",
  gateway_id: "",
  format: "firmware",
  encryption: true,
  plaintext: false,
  qos: "",
  keepalive_s: "",
  status_interval_s: "",
  metrics_interval_s: "",
};

/** The file's keys into form fields. An absent key stays absent; `format` and
 * `encryption` fall back to the build's default because the picker and the switch
 * have to show one thing, and the tag beside them says the file does not state it. */
function seed(file: MqttFile): Draft {
  return {
    enabled: file.enabled === true,
    // `url` is answered as the parsed `mqtt://host:port`, or as `{unparseable:
    // true}` when the file's URL cannot be read at all — a refusal waiting at
    // startup, not a value to edit over. Blank in that case, and the field says why.
    url: typeof file.url === "string" ? file.url : "",
    client_id: file.client_id ?? "",
    topic_root: file.topic_root ?? "",
    gateway_id: file.gateway_id ?? "",
    format: file.format === "json" ? "json" : "firmware",
    encryption: file.encryption !== false,
    plaintext: file.plaintext === true,
    qos: file.qos === undefined ? "" : String(file.qos),
    keepalive_s: file.keepalive_s === undefined ? "" : String(file.keepalive_s),
    status_interval_s: file.status_interval_s === undefined ? "" : String(file.status_interval_s),
    metrics_interval_s: file.metrics_interval_s === undefined ? "" : String(file.metrics_interval_s),
  };
}

/** Which keys the file itself wrote, so an inherited default can be labelled as
 * one instead of looking like a choice the operator made. */
function stated(file: MqttFile): Record<keyof Draft, boolean> {
  return {
    enabled: file.enabled !== undefined,
    url: file.url !== undefined,
    client_id: file.client_id !== undefined,
    topic_root: file.topic_root !== undefined,
    gateway_id: file.gateway_id !== undefined,
    format: file.format !== undefined,
    encryption: file.encryption !== undefined,
    plaintext: file.plaintext !== undefined,
    qos: file.qos !== undefined,
    keepalive_s: file.keepalive_s !== undefined,
    status_interval_s: file.status_interval_s !== undefined,
    metrics_interval_s: file.metrics_interval_s !== undefined,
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
  meshcore: "a MeshCore frame has no Meshtastic envelope to put it in",
  no_gateway_id: "no gateway node id, so there is no topic to publish under",
  no_channel_name: "a frame on a channel with no name this side can resolve",
  no_ciphertext: "an encrypted frame whose bytes this run did not keep",
  not_decrypted: "a frame this daemon could not open — firmware publishes none of those either",
  ring_wrap: "frames the snoop ring dropped before the publisher read them",
};

/** The one notice every write ends in: a sentence per fact, so nothing about what
 * just happened is carried by the tint of the box. */
interface Outcome {
  kind: "ok" | "err";
  title: string;
  lines: string[];
  warnings: string[];
  chips: string[];
}

function describe(res: MqttWriteResult): Outcome {
  const lines: string[] = [];
  lines.push(res.changed ? "[mqtt] written." : "[mqtt] did not move — no write, no backup, no diff.");
  // `restart_required` and `matches_running` in this reply are about the text just
  // written, not about a state that already held: `matches_running: false` after a
  // successful write is the same fact as `restart_required: true`, so saying both
  // would be saying it twice — and saying it as "already pending" would be wrong.
  lines.push(
    res.restart_required
      ? "restart_required — the bus this run started with keeps publishing until the daemon restarts."
      : "No restart needed: the run is already armed from exactly this text.",
  );
  if (res.effective?.example_topic) {
    lines.push("Frames would go to the topic in the chip below — the route never publishes anything to check it.");
  }
  if (res.note) lines.push(res.note);
  const chips: string[] = [];
  if (res.written) chips.push(`wrote ${res.written}`);
  if (res.backup) chips.push(`backup ${res.backup}`);
  if (res.effective?.example_topic) chips.push(res.effective.example_topic);
  return {
    kind: "ok",
    title: res.written ? "Written" : "Nothing changed",
    lines,
    warnings: res.warnings ?? [],
    chips,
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
  const { token } = useToken();
  const { data: effective, refresh: reloadFile } = usePoll<Effective>(
    () => get<Effective>("/api/config/effective", token),
    10000,
    [token],
  );
  const { data: status } = usePoll<Status>(() => get<Status>("/api/status", token), 5000, [token]);
  const file = effective?.mqtt_file;
  const live = status?.mqtt;
  const now = status?.now;
  const initial = useMemo(() => (file ? seed(file) : BLANK), [file]);
  const known = useMemo(() => (file ? stated(file) : stated({})), [file]);
  const [draft, setDraft] = useState<Draft>(initial);
  const [dirty, setDirty] = useState(false);
  const [password, setPassword] = useState("");
  const [clearPassword, setClearPassword] = useState(false);
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<Outcome | null>(null);

  // Re-seed when the file's table changes underneath the page — after a write, or
  // after an operator who edited the file by hand. Never while the draft holds
  // unsent edits: those belong to the operator, and a poll does not own them.
  useEffect(() => {
    if (!dirty) setDraft(initial);
  }, [initial, dirty]);

  // The password exists only inside this mounted card, and leaving the page must
  // not leave it behind in a closed panel or a closed tab's memory.
  useEffect(() => () => setPassword(""), []);

  const unparseable = typeof file?.url === "object" && file.url !== null;
  const pwStated = file?.password?.set === true;
  const pwEnv = file?.password_env;

  const set = <K extends keyof Draft>(key: K, value: Draft[K]) => {
    setDraft((d) => ({ ...d, [key]: value }));
    setDirty(true);
  };

  /** Only what moved. A field the operator did not touch is absent from the body,
   * which is how the file's own text for it survives the rewrite. */
  function body(): MqttWrite {
    const b: MqttWrite = {};
    if (draft.enabled !== initial.enabled) b.enabled = draft.enabled;
    const url = draft.url.trim();
    if (url !== initial.url.trim() && url !== "") b.url = url;
    if (draft.client_id.trim() !== initial.client_id.trim()) b.client_id = draft.client_id.trim();
    if (draft.topic_root.trim() !== initial.topic_root.trim()) b.topic_root = draft.topic_root.trim();
    if (draft.gateway_id.trim() !== initial.gateway_id.trim()) {
      // Blank means "let the daemon resolve it again", which is a file with no
      // `gateway_id` at all — not a node id of `""`.
      b.gateway_id = draft.gateway_id.trim() === "" ? null : draft.gateway_id.trim();
    }
    if (draft.format !== initial.format) b.format = draft.format;
    if (draft.encryption !== initial.encryption) b.encryption = draft.encryption;
    if (draft.plaintext !== initial.plaintext) b.plaintext = draft.plaintext;
    for (const key of ["qos", "keepalive_s", "status_interval_s", "metrics_interval_s"] as const) {
      if (draft[key].trim() === initial[key].trim()) continue;
      const value = whole(draft[key]);
      if (value !== undefined) b[key] = value;
    }
    if (clearPassword) b.password = "";
    else if (password !== "") b.password = password;
    return b;
  }

  const edits = body();
  const nothingToSend = Object.keys(edits).length === 0;

  const write = async () => {
    setBusy(true);
    setOutcome(null);
    try {
      setOutcome(describe(await postMqtt(token, edits)));
      setDirty(false);
      // The file moved, so the card's own half must move with it now, not on the
      // next poll tick; the page behind may also be showing the file's text.
      reloadFile();
      onWritten?.();
    } catch (e) {
      const err = e as ApiError;
      const lines = [err.message ?? "the write failed"];
      if (err.code === "not_loopback") {
        lines.push(
          "This route can write a broker password, so it is gated by [web] key_edits: reach the dashboard through ssh -L 8080:127.0.0.1:8080 <host>, or set key_edits = \"any\" knowing a password typed over cleartext is readable on the path.",
        );
      }
      lines.push("Nothing was written.");
      setOutcome({
        kind: "err",
        title: err.code ? `Refused · ${err.code}` : "Refused",
        lines,
        warnings: [],
        chips: [],
      });
    } finally {
      // Either way: the value has been sent or abandoned, and stays neither.
      setPassword("");
      setClearPassword(false);
      setBusy(false);
    }
  };

  const discard = () => {
    setDraft(initial);
    setDirty(false);
    setPassword("");
    setClearPassword(false);
    setOutcome(null);
  };

  /** A field label plus the tag that says whether the file states the key. */
  const label = (key: keyof Draft, text: string) => (
    <>
      <span>
        {text}
        {dirty || known[key] ? null : <em className="mqtt-unstated">not in the file</em>}
      </span>
    </>
  );

  return (
    <div className="mqtt-card">
      <BusLive live={live} now={now} />

      {file === undefined ? (
        <div className="notice">
          <Info size={16} />
          <span>
            {effective
              ? "This daemon’s GET /api/config/effective answers no mqtt_file, so this card has " +
                "nothing to edit — the bus state above is all it can honestly say."
              : "Reading the config file’s [mqtt] table from GET /api/config/effective…"}
          </span>
        </div>
      ) : file === null ? (
        <div className="notice">
          <Info size={16} />
          <span>
            This daemon was not started from a file it can read back, so there is no{" "}
            <b>[mqtt]</b> table to edit here. Everything above is what the <b>run</b> is doing,
            which no restart will change.
          </span>
        </div>
      ) : (
        <>
          <div className="mqtt-grid">
            <label className="mqtt-check">
              <input type="checkbox" checked={draft.enabled} onChange={(e) => set("enabled", e.target.checked)} />
              <span>Publish to a broker</span>
              <span className="mqtt-sub">
                {draft.enabled ? "[mqtt] enabled = true" : "no bus: nothing leaves this host"}
              </span>
            </label>

            <label className="field">
              {label("url", "Broker URL")}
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
                  the file’s URL cannot be parsed, so it is not shown. A URL that carries a
                  username and password is refused outright — write the address here and the
                  credential below.
                </span>
              ) : (
                <span className="mqtt-key-note">
                  credentials go in the fields below, never in the URL: a URL password ends up in
                  the run log. <code>mqtts://</code> is refused too — this build has no TLS and
                  will not downgrade to one.
                </span>
              )}
            </label>

            <label className="field">
              {label("client_id", "Client id")}
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                value={draft.client_id}
                placeholder={PLACEHOLDER.client_id}
                onChange={(e) => set("client_id", e.target.value)}
              />
              <span className="mqtt-key-note">
                two connections sharing one id and the broker drops one of them; a{" "}
                <code>[[radios]]</code> fabric always adds the radio name.
              </span>
            </label>

            <label className="field">
              {label("topic_root", "Topic root")}
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                value={draft.topic_root}
                placeholder={PLACEHOLDER.topic_root}
                onChange={(e) => set("topic_root", e.target.value)}
              />
              <span className="mqtt-key-note">
                official clients use <code>msh/&lt;country&gt;/&lt;region&gt;</code>; a blank,{" "}
                <code>+</code>, <code>#</code> and a leading <code>$</code> are refused.
              </span>
            </label>

            <label className="field">
              {label("gateway_id", "Gateway node id")}
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                value={draft.gateway_id}
                placeholder="[device] node_id or [nodeinfo]"
                onChange={(e) => set("gateway_id", e.target.value)}
              />
              <span className="mqtt-key-note">
                the id every uplink topic ends with and every envelope carries. Left blank the
                daemon resolves it from <code>[device]</code> or an existing <code>[nodeinfo]</code>{" "}
                key; naming none means a firmware-shaped run puts no heard frame on the bus.
              </span>
            </label>

            <label className="field">
              {label("format", "Payload format")}
              <select
                className="input"
                value={draft.format}
                onChange={(e) => set("format", e.target.value as BusFormat)}
              >
                <option value="firmware">firmware — Meshtastic ServiceEnvelope</option>
                <option value="json">json — this daemon’s own rows</option>
              </select>
              <span className="mqtt-key-note">
                <code>firmware</code> is the shape an official client or meshmonitor subscribes
                to. MeshCore frames have no envelope, so they only ever appear in <code>json</code>{" "}
                rows.
              </span>
            </label>

            <label className="mqtt-check">
              <input
                type="checkbox"
                checked={draft.encryption}
                onChange={(e) => set("encryption", e.target.checked)}
              />
              <span>Send encrypted packets to MQTT</span>
              <span className="mqtt-sub">
                {draft.encryption
                  ? "frames go up as the ciphertext they arrived with, as firmware does"
                  : "only a frame this daemon can open goes up, as plaintext"}
              </span>
            </label>

            <label className="mqtt-check">
              <input
                type="checkbox"
                checked={draft.plaintext}
                onChange={(e) => set("plaintext", e.target.checked)}
              />
              <span>Publish decoded text</span>
              <span className="mqtt-sub">
                the one switch here that changes what leaves this host in clear
              </span>
            </label>

            <label className="field">
              {label("qos", "QoS")}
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
                0 or 1. A broker that never answers is usually a credential, not a QoS.
              </span>
            </label>

            <label className="field">
              {label("keepalive_s", "Keepalive (s)")}
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={draft.keepalive_s}
                placeholder={PLACEHOLDER.keepalive_s}
                onChange={(e) => set("keepalive_s", e.target.value)}
              />
              <span className="mqtt-key-note">how often the session proves it is still up.</span>
            </label>

            <label className="field">
              {label("status_interval_s", "Status every (s)")}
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
                the retained status row and its Last Will; 0 is refused.
              </span>
            </label>

            <label className="field">
              {label("metrics_interval_s", "Metrics every (s)")}
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={draft.metrics_interval_s}
                placeholder={PLACEHOLDER.metrics_interval_s}
                onChange={(e) => set("metrics_interval_s", e.target.value)}
              />
              <span className="mqtt-key-note">0 publishes no metrics row.</span>
            </label>
          </div>

          <div className="mqtt-pw">
            <label className="field">
              <span>Broker password</span>
              <input
                className="input mono"
                type="password"
                autoComplete="new-password"
                // Blank whether or not the file holds one: no endpoint serves a
                // password, so this field cannot show a value it does not have.
                value={password}
                placeholder={pwStated ? "already set — type to replace it" : "not set"}
                onChange={(e) => setPassword(e.target.value)}
              />
            </label>
            <div className="mqtt-pw-side">
              <span className="mqtt-key-note">
                {pwEnv ? (
                  <>
                    <code>[mqtt] password_env = {pwEnv}</code> is in the file, so that variable
                    wins over a password written here.
                  </>
                ) : pwStated ? (
                  <>
                    the file holds a password of {file?.password?.len ?? 0} bytes; it is never
                    shown here and never sent back by this page.
                  </>
                ) : (
                  <>no password in the file.</>
                )}
              </span>
              {pwStated && !clearPassword ? (
                <button type="button" className="btn sm ghost" onClick={() => setClearPassword(true)}>
                  <RotateCcw size={13} />
                  Remove the password
                </button>
              ) : null}
              {clearPassword ? (
                <div className="notice warn" role="status">
                  <AlertTriangle size={16} />
                  <span>
                    The next write removes <b>[mqtt] password</b>. A broker that needs one will
                    refuse the connection after the restart.{" "}
                    <button type="button" className="btn sm ghost" onClick={() => setClearPassword(false)}>
                      Keep it
                    </button>
                  </span>
                </div>
              ) : null}
            </div>
          </div>

          <div className="mqtt-foot">
            <span className="mqtt-sub">
              {pwStated ? `password set · ${file.password?.len ?? 0} bytes` : "password not set"}
              {" · "}
              {matchesRunning === false
                ? "the file and this run already differ"
                : "the file is what this run armed"}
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
                {busy ? "Writing…" : "Write [mqtt]"}
              </button>
            </div>
          </div>

          {nothingToSend && dirty ? (
            <span className="mqtt-key-note">
              Nothing to send: every field matches the file, and a blank number means “leave the
              file’s own value”.
            </span>
          ) : null}

          {outcome ? (
            <section className={`notice ${outcome.kind === "ok" ? "ok" : "err"}`} aria-live="polite">
              <div className="mqtt-outcome">
                {outcome.kind === "ok" ? <CheckCircle2 size={16} /> : <AlertTriangle size={16} />}
                <b>{outcome.title}</b>
              </div>
              {outcome.lines.map((l, i) => (
                <p className="n" key={i} style={{ marginTop: 6 }}>
                  {l}
                </p>
              ))}
              {outcome.warnings.length ? (
                <ul className="confirm-list">
                  {outcome.warnings.map((w) => (
                    <li key={w}>{w}</li>
                  ))}
                </ul>
              ) : null}
              {outcome.chips.length ? (
                <div className="chips mqtt-chips">
                  {outcome.chips.map((c) => (
                    <span className="chip mono" key={c}>
                      {c}
                    </span>
                  ))}
                </div>
              ) : null}
            </section>
          ) : null}

          <div className="mqtt-foot-note">
            <Info size={13} />
            <span>
              POST /api/config/mqtt · writes the file, never retunes a running publisher · a key
              the file does not state stays unstated
            </span>
          </div>
        </>
      )}
    </div>
  );
}

/** What the running publisher has told the daemon — the half the form cannot know,
 * because the form is a file and this is a socket. Every value here was pushed by
 * the publisher thread at CONNACK, at a failed connect or at a clean DISCONNECT;
 * nothing on this strip is derived on the page from a config value. */
function BusLive({ live, now }: { live: BusView | undefined; now: number | undefined }) {
  if (!live) {
    return (
      <div className="mqtt-live">
        <div className="mqtt-live-head">
          <span className="badge dim">
            <Radio size={12} /> bus
          </span>
          <span className="mqtt-key-note">
            this daemon answers no <code>mqtt</code> row, so nothing here is claimed about a bus.
          </span>
        </div>
      </div>
    );
  }
  const since = live.since_epoch && now ? Math.max(0, now - live.since_epoch) : null;
  const skips = Object.entries(live.skipped ?? {});
  const badge = !live.configured ? "dim" : live.connected ? "teal" : "red";
  const badgeText = !live.configured ? "no bus" : live.connected ? "publishing" : "not connected";
  return (
    <div className="mqtt-live">
      <div className="mqtt-live-head">
        <span className={`badge ${badge}`}>
          <Radio size={12} />
          {badgeText}
        </span>
        <span className="mqtt-topic">{live.topic_root ? `${live.topic_root}/…` : "no topic root"}</span>
        {live.format ? <span className="badge dim">{live.format}</span> : null}
        {live.encryption !== undefined ? (
          <span className="badge dim">{live.encryption ? "encrypted as heard" : "decrypted only"}</span>
        ) : null}
        {live.plaintext ? <span className="badge amber">decoded text</span> : null}
      </div>
      <div className="chips">
        <span className="chip">{live.broker ?? "no broker resolved"}</span>
        <span className="chip">{live.client_id ?? "no client id"}</span>
        <span className="chip">qos {live.qos}</span>
        <span className="chip" title="written to the broker's socket, not acknowledged unless qos = 1">
          {live.publishes} written to the broker
        </span>
        {live.gateway ? (
          <span className="chip mono">{live.gateway}</span>
        ) : (
          <span className="chip">no gateway node id</span>
        )}
        {since !== null ? <span className="chip">{since} s on this socket</span> : null}
      </div>
      {live.note ? <p className="n">{live.note}</p> : null}
      {live.last_error ? <p className="n">last failure this run has not forgotten: {live.last_error}</p> : null}
      {skips.length ? (
        <div className="mqtt-skips">
          <span className="mqtt-sub">this shape could not carry</span>
          <div className="chips">
            {skips.map(([reason, n]) => (
              <span key={reason} className="chip" title={SKIP_NOTES[reason] ?? undefined}>
                <span className="mono">{reason}</span> {n}
              </span>
            ))}
          </div>
        </div>
      ) : (
        <span className="mqtt-key-note">
          nothing has been held back from the bus by this shape so far.
        </span>
      )}
    </div>
  );
}
