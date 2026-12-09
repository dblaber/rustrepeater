import { useCallback, useRef, useState, type ReactNode } from "react";
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  CircleSlash,
  Eye,
  EyeOff,
  Info,
  Send,
} from "lucide-react";
import {
  ApiError,
  postAdvert,
  postAdvertWrite,
  postNodeInfoWrite,
  type AdvertWrite,
  type Effective,
  type IdentitySide,
  type IdentityTable,
  type IdentityView,
  type IdentityWriteResult,
  type McAdvertiseView,
  type NodeInfoView,
  type NodeInfoWrite,
} from "../api";
import { countdown, period, relative } from "../format";
import { IntervalPicker } from "./IntervalPicker";
import "../styles/identity.css";

/**
 * The two frames this radio puts on air to say *who it is*: a signed MeshCore
 * advert (`[mc_advertise]`) and a signed Meshtastic nodeinfo (`[nodeinfo]`).
 * They share a card because the operator's question is one question — what name
 * does this radio broadcast, and when does it say it next — and the answer has to
 * name the node, the timer and the slot, or a silent radio cannot be told from
 * one that was never configured to speak.
 *
 * Both halves are **file writes**. `POST /api/config/adverts` and
 * `POST /api/config/nodeinfo` write the table and answer `restart_required`;
 * neither starts a schedule mid-run, because the advert scheduler's `last_ts`
 * must be strictly increasing and a mid-run restart of it would reset it. So the
 * card reads the *running* truth from `/api/status`'s `identity` block and says
 * plainly when the file has moved ahead of it.
 *
 * Nothing here is secret and nothing here is treated as if it were: `key` is a
 * filesystem path, `public_key` is inside every frame this node sends, and no
 * value on this card is ever put in a password field or in `localStorage`.
 */

/** MeshCore's own rules, checked here too so a name is fixed before a round-trip.
 * The server refuses rather than writing what MeshCore would change on air:
 * `isValidName` forbids these characters and `advert_data` **strips** them, and
 * `MAX_NAME_LEN` is where the advertised name is truncated. */
const ADVERT_NAME_MAX = 31;
const BANNED_CHARS = "[]\\:,?*";

function advertNameProblem(name: string): string | null {
  const trimmed = name.trim();
  if (!trimmed) return "an empty name is refused — MeshCore drops a nameless advert";
  const banned = [...trimmed].filter((c) => BANNED_CHARS.includes(c));
  if (banned.length) {
    return `MeshCore forbids ${banned.join(" ")}: the advert would go out with them stripped, so the name you typed would not be the name peers see`;
  }
  const bytes = new TextEncoder().encode(trimmed).length;
  if (bytes > ADVERT_NAME_MAX) {
    return `at most ${ADVERT_NAME_MAX} UTF-8 bytes (this is ${bytes}) — MeshCore truncates the advertised name there, so the rest would be invisible`;
  }
  return null;
}

/** The one notice every write ends in: a sentence per fact, so nothing about what
 * just happened is carried by the tint of the box. */
interface Outcome {
  kind: "ok" | "err";
  title: string;
  lines: string[];
  warnings: string[];
  written: string | null;
  backup: string | null;
}

/** What the file will arm once the run restarts — the only view that knows about
 * a write this run has not loaded, because `effective` is the armed config. */
function plannedLine(res: IdentityWriteResult): string | null {
  if (res.table === "mc_advertise") {
    const adv = res.planned;
    if (!adv) return null;
    return adv.enabled
      ? `The file will advertise every ${period(adv.interval_s)} as “${adv.name ?? "?"}” from ${
          adv.slot ? `slot ${adv.slot}` : "the plan's MeshCore slot"
        }.`
      : "The file will advertise nothing.";
  }
  const ni = res.planned;
  if (!ni) return null;
  return ni.enabled
    ? `The file will broadcast nodeinfo every ${period(ni.interval_s)} as “${ni.long_name}” from ${
        ni.slot_resolved ? `slot ${ni.slot_resolved}` : "the plan's Meshtastic slot"
      }.`
    : "The file will broadcast no nodeinfo.";
}

function describe(res: IdentityWriteResult): Outcome {
  const label = res.table === "mc_advertise" ? "[mc_advertise]" : "[nodeinfo]";
  const lines: string[] = [];
  // The path is the chips' job below, exactly as on /channels — a sentence that
  // quotes it too just makes the box longer.
  lines.push(res.changed ? `${label} written.` : `${label} already said this — nothing written.`);
  // The sentence the card must never leave out: a write is not a change on air.
  lines.push(
    res.restart_required
      ? "Takes effect at the next restart."
      : "Already in effect — no restart needed.",
  );
  if (res.matches_running === false) {
    lines.push("A restart was already pending: the file is ahead of this run.");
  }
  if (res.note) lines.push(res.note);
  const planned = plannedLine(res);
  if (planned) lines.push(planned);

  return {
    kind: "ok",
    title: res.changed ? "Config written" : "Nothing written",
    lines,
    warnings: res.warnings ?? [],
    written: res.written ?? null,
    backup: res.backup ?? null,
  };
}

/** Why `enabled: true` next to `armed: false` — the state that reads as a broken
 * schedule and is not one. Each cause is named, because "not armed" without a
 * reason is the same dead end as a blank cell. */
function notArmedReason(monitor: boolean, fabric: boolean): string {
  if (monitor) return "On in the file. Not armed: a monitor run never transmits.";
  if (fabric) return "On in the file. Not armed: this radio in the fabric is not the one that slot schedules.";
  return "On in the file. Not armed on this run.";
}

/** `0x78`, from the number the API answers (`120`). */
function hexHash(n: number): string {
  return `0x${n.toString(16).toUpperCase().padStart(2, "0")}`;
}

/** A long hex value abbreviated in the middle, with the whole thing one click
 * away and in the `title` — the value is on air in every frame, so the only
 * reason to hide it is that 64 hex characters break a table cell. */
function HexValue({ value }: { value: string }) {
  const [shown, setShown] = useState(false);
  const long = value.length > 24;
  const text =
    shown || !long ? value : `${value.slice(0, 10)}…${value.slice(-10)} (${value.length} hex chars)`;
  return (
    <button
      type="button"
      className="ident-reveal"
      onClick={() => setShown((v) => !v)}
      title={shown ? "Abbreviate again" : `Show the whole value to copy it — ${value}`}
      aria-expanded={shown}
    >
      {long ? (shown ? <EyeOff size={13} /> : <Eye size={13} />) : null}
      <span className="mono">{text}</span>
    </button>
  );
}

/** One labelled row of the identity block. A null value is always given a
 * sentence, never a dash: a dash in a table of numbers reads as a zero. */
function Line({ k, children }: { k: string; children: ReactNode }) {
  return (
    <div className="ident-line">
      <span className="k">{k}</span>
      <span className="v">{children}</span>
    </div>
  );
}

export function IdentityCard({
  identity,
  effective,
  monitor,
  now,
  reload,
}: {
  identity: IdentityView | null | undefined;
  effective: Effective | null;
  monitor: boolean;
  now: number;
  reload: () => void;
}) {
  /** The table whose write is in flight; a second one would race the same file. */
  const [busy, setBusy] = useState<IdentityTable | null>(null);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  /** The MeshCore enable still waiting for a name. Not a secret, and still only
   * component state — nothing on this card is persisted. */
  const [nameDraft, setNameDraft] = useState<string | null>(null);

  // The parent's refresh is rebuilt on every render (it closes over `usePoll`'s
  // own tick), so it is read through a ref rather than made a dependency: the
  // write handlers stay stable, and the notice is built from the write's answer,
  // not from whatever the refetch happens to have landed by then.
  const reloadRef = useRef(reload);
  reloadRef.current = reload;

  const run = useCallback(
    async (table: IdentityTable, send: () => Promise<IdentityWriteResult>) => {
      setBusy(table);
      setOutcome(null);
      try {
        const res = await send();
        reloadRef.current();
        setOutcome(describe(res));
        setNameDraft(null);
      } catch (e) {
        // The daemon's own sentence, verbatim: a 400 from `Config::validate` says
        // which key it refused, and paraphrasing it would lose the remedy.
        const msg = e instanceof ApiError ? e.message : (e as Error).message;
        setOutcome({
          kind: "err",
          title: "Not written",
          lines: [msg],
          warnings: [],
          written: null,
          backup: null,
        });
      } finally {
        setBusy(null);
      }
    },
    [],
  );

  const writeAdverts = useCallback(
    (body: AdvertWrite) => void run("mc_advertise", () => postAdvertWrite(body)),
    [run],
  );
  const writeNodeInfo = useCallback(
    (body: NodeInfoWrite) => void run("nodeinfo", () => postNodeInfoWrite(body)),
    [run],
  );

  const mc = identity?.meshcore ?? null;
  const mt = identity?.meshtastic ?? null;
  // The editable half is the **file's** table: an identity write only moves the
  // file, so the cadence or name just picked has to be read back from
  // `*_file`, or the card would keep showing what this run armed and the edit
  // would look like a dead button until the next restart. The armed tables stay
  // beside them as "running now", and `?? armed` is the older daemon that serves
  // only one half — there, the two are the same table by definition.
  const mcFile = effective?.mc_advertise_file ?? effective?.mc_advertise ?? null;
  const mtFile = effective?.nodeinfo_file ?? effective?.nodeinfo ?? null;
  const mcArmed = effective?.mc_advertise ?? null;
  const mtArmed = effective?.nodeinfo ?? null;
  const fabric = effective?.fabric ?? false;

  // MeshCore cannot be enabled without a name anywhere: firmware drops a nameless
  // advert and `Config::validate` refuses the file, so the server answers a 400
  // that says to send `name`. The form therefore collects one before posting
  // rather than letting the operator discover the rule from a refusal.
  const mcHasName = !!(mc?.name?.trim() || mcFile?.name?.trim());
  // `[device] name`, not `[nodeinfo] long_name`: the two airs have nothing to say
  // to each other, and prefilling a MeshCore advert from a Meshtastic name would
  // put a value on air that the operator never connected to this table.
  const deviceName = effective?.device?.name?.trim() || "";

  const openNamePanel = () => setNameDraft(deviceName);
  const nameProblem = nameDraft === null ? null : advertNameProblem(nameDraft);

  return (
    <div className="card pad">
      {/* One sentence: what the card is for. The mechanics belong in the
          disclosure, where a reader who wants them can open it. */}
      <div className="ident-intro">
        <span>The name this radio broadcasts, and when it says it next.</span>
        <details className="inline-help ident-help">
          <summary>How this works</summary>
          <p className="n">
            Both are config: enabling one edits the file and takes effect at the next restart. The
            timers and node ids are this run&rsquo;s own.
          </p>
        </details>
      </div>

      <div className="ident-grid">
        <Half
          title="MeshCore adverts"
          table="[mc_advertise]"
          airframe="meshcore"
          side={mc}
          file={mcFile}
          running={mcArmed}
          monitor={monitor}
          fabric={fabric}
          now={now}
          busy={busy === "mc_advertise"}
          onInterval={(s) => writeAdverts({ interval_s: s })}
          reload={reload}
          onEnable={mcHasName ? () => writeAdverts({ action: "enable" }) : openNamePanel}
          onDisable={() => writeAdverts({ action: "disable" })}
          enableLabel={mcHasName ? "Enable adverts" : "Enable adverts…"}
          enableHint={
            mcHasName
              ? "writes enabled = true and nothing else"
              : "the file has no name, so this asks for one first"
          }
          panel={
            nameDraft === null ? null : (
              <form
                className="ident-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  if (nameProblem || busy) return;
                  writeAdverts({ action: "enable", name: nameDraft.trim() });
                }}
              >
                <label className="field">
                  Advert name
                  <input
                    className="input mono"
                    type="text"
                    autoComplete="off"
                    spellCheck={false}
                    maxLength={ADVERT_NAME_MAX}
                    placeholder="the name peers will see"
                    value={nameDraft}
                    onChange={(e) => setNameDraft(e.target.value)}
                  />
                </label>
                <p className="muted-note">
                  {deviceName
                    ? "Starts from [device] name — edit it if the on-air name should differ."
                    : "No [device] name to start from — type the name peers will see."}
                  {" "}MeshCore drops a nameless advert, so the server refuses one.
                </p>
                {nameProblem ? <p className="muted-note">Name: {nameProblem}.</p> : null}
                <div className="ident-actions">
                  <button type="submit" className="btn primary" disabled={!!nameProblem || busy !== null}>
                    <Send size={14} /> {busy === "mc_advertise" ? "Writing…" : "Advertise as this name"}
                  </button>
                  <button type="button" className="btn ghost" onClick={() => setNameDraft(null)} disabled={busy !== null}>
                    Cancel
                  </button>
                </div>
              </form>
            )
          }
        />

        <Half
          title="Meshtastic nodeinfo"
          table="[nodeinfo]"
          airframe="meshtastic"
          side={mt}
          file={mtFile}
          running={mtArmed}
          monitor={monitor}
          fabric={fabric}
          now={now}
          busy={busy === "nodeinfo"}
          onInterval={(s) => writeNodeInfo({ interval_s: s })}
          reload={reload}
          onEnable={() => writeNodeInfo({ action: "enable" })}
          onDisable={() => writeNodeInfo({ action: "disable" })}
          enableLabel="Enable broadcasts"
          enableHint="writes enabled = true and nothing else"
        />
      </div>

      {outcome ? (
        <section className={`notice ${outcome.kind === "ok" ? "ok" : "err"}`} aria-live="polite" style={{ marginTop: 16 }}>
          {outcome.kind === "ok" ? <CheckCircle2 size={16} /> : <AlertCircle size={16} />}
          <span>
            <b>{outcome.title}</b>
            {outcome.lines.map((l, i) => (
              <div key={i} style={{ marginTop: 6 }}>
                {l}
              </div>
            ))}
            {outcome.warnings.map((w, i) => (
              <div key={`w${i}`} style={{ marginTop: 6, fontSize: 12.5 }}>
                · {w}
              </div>
            ))}
            {outcome.written || outcome.backup ? (
              <div className="chips" style={{ marginTop: 8 }}>
                {outcome.written ? (
                  <span className="chip">
                    wrote <b>{outcome.written}</b>
                  </span>
                ) : null}
                {outcome.backup ? (
                  <span className="chip">
                    backup <b>{outcome.backup}</b>
                  </span>
                ) : null}
              </div>
            ) : null}
          </span>
        </section>
      ) : null}
    </div>
  );
}

/** "Send now": the one control that is not a file write.
 *
 * `POST /api/advert` parks a request the scan loop picks up between dwells, so
 * the answer is `queued` — it can never be "sent" from the browser thread, and a
 * page that claimed otherwise would be describing a transmit it did not watch.
 * The button is disabled per airframe the run has armed: an unarmed side would
 * be refused at the door, so the page says which halves can actually go.
 */
function SendNow({
  protocol,
  disabled,
  why,
  reload,
}: {
  protocol: "meshcore" | "meshtastic";
  disabled: boolean;
  why: string;
  reload: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const send = useCallback(async () => {
    setBusy(true);
    setMsg(null);
    try {
      await postAdvert(protocol);
      // One phrase, and nothing after it: the operator asked for the queue
      // confirmation, not the daemon's explanation of when the loop picks the
      // request up. The API still answers `note` for scripts that read the
      // body; the page does not paint it.
      const label = protocol === "meshcore" ? "MeshCore advert" : "Meshtastic nodeinfo";
      setMsg({ kind: "ok", text: `${label} queued` });
      reload();
    } catch (e) {
      const text = e instanceof ApiError ? e.message : (e as Error).message;
      setMsg({ kind: "err", text });
    } finally {
      setBusy(false);
    }
  }, [protocol, reload]);

  return (
    <div className="ident-send">
      <button
        type="button"
        className="btn sm"
        onClick={send}
        disabled={disabled || busy}
        title={disabled ? why : `Ask the daemon to transmit the ${protocol === "meshcore" ? "MeshCore advert" : "Meshtastic nodeinfo"} on its next dwell`}
      >
        <Send size={13} />
        {busy ? "Queuing…" : "Send now"}
      </button>
      {msg ? (
        // A sentence, not a chip label: `.hist-label` uppercases its text and
        // this message must read as prose. The two tints are named by class so
        // neither carries the fact alone — the words do.
        <span className={msg.kind === "ok" ? "ident-send-msg ok" : "ident-send-msg err"}>
          {msg.text}
        </span>
      ) : null}
    </div>
  );
}

/* ── one airframe's half ──────────────────────────────────────────────────── */

function Half({
  title,
  table,
  airframe,
  side,
  file,
  running,
  monitor,
  fabric,
  now,
  busy,
  onInterval,
  onEnable,
  onDisable,
  enableLabel,
  enableHint,
  reload,
  panel,
}: {
  title: string;
  table: string;
  airframe: "meshcore" | "meshtastic";
  side: IdentitySide | null;
  file: McAdvertiseView | NodeInfoView | null;
  /** What **this run** armed, kept beside the file's table so a cadence write can
   * say "written, and the running timer still says 12 h" instead of pretending. */
  running: IdentitySide | McAdvertiseView | NodeInfoView | null;
  monitor: boolean;
  fabric: boolean;
  now: number;
  busy: boolean;
  onInterval: (seconds: number) => void;
  onEnable: () => void;
  onDisable: () => void;
  enableLabel: string;
  enableHint: string;
  reload: () => void;
  panel?: ReactNode;
}) {
  // Which airframe this half is, from the prop the caller set — not from which
  // table view happens to be present, because an absent `[mc_advertise]` block is
  // still the MeshCore half.
  const isMt = airframe === "meshtastic";
  // One prop carries either table's view, so the two are separated by the key
  // only one of them has rather than by `airframe`, which TypeScript cannot use
  // to narrow a union.
  const mtFile = file && "long_name" in file ? file : null;
  const mcFile = file && "type" in file ? file : null;
  const enabled = side ? side.enabled : (file?.enabled ?? false);
  const armed = side ? side.armed : false;
  const next = countdown(side?.next_epoch, now);

  // The name peers will see. The engine's copy wins: it is what went out.
  const name = side?.name ?? mtFile?.long_name ?? mcFile?.name ?? null;
  const fromDevice = mtFile?.name_from_device === true;

  const slot = side?.slot ?? null;
  const source = side?.slot_source ?? null;
  // Two numbers, and both are true of different things: the **file's** cadence is
  // what this control edits and what the next start arms, the **armed** one is what
  // is counting down right now. A cadence write moves the first and not the second,
  // so a card that read only the armed table would show no change at all.
  const interval = file?.interval_s ?? side?.interval_s ?? null;
  const armedInterval = running?.interval_s ?? null;
  // The picker needs the route's own range. An older daemon serves none of it, and
  // a picker without a range would offer values the server answers 400 to, so the
  // card falls back to the read-only chip it used before.
  const bounds =
    file && file.interval_min_s != null && file.interval_max_s != null
      ? {
          min_s: file.interval_min_s,
          max_s: file.interval_max_s,
          default_s: file.interval_default_s ?? 12 * 3600,
        }
      : null;
  // The file's own `slot` key. It only earns a sentence when it disagrees with
  // where this run actually leaves — which is exactly the pending-write case.
  const ownSlot = file?.slot ?? null;
  const slotMoved = !!ownSlot && !!slot && ownSlot !== slot;

  // Either view can be the one that knows the channel: the engine's is what went
  // out, the config's is what the file arms. The hash arrives as a number from one
  // (`0x78` answers `120`) and as hex text from the other, so both are normalised
  // to the `0x..` a reader expects.
  const channelName = side?.channel ?? mtFile?.channel?.name ?? null;
  const channelHash =
    side?.channel_hash != null
      ? hexHash(side.channel_hash)
      : mtFile?.channel?.hash
        ? `0x${mtFile.channel.hash}`
        : null;

  return (
    <section className="ident-half" aria-label={title}>
      <div className="ident-head">
        <div className="ident-title">
          {title}
          <small>{table}</small>
        </div>
        {!side ? (
          <span className="badge dim">
            <Info size={11} /> no identity block
          </span>
        ) : !enabled ? (
          <span className="badge dim">
            <CircleSlash size={11} /> off
          </span>
        ) : !armed ? (
          <span className="badge amber">
            <AlertTriangle size={11} /> on · not armed
          </span>
        ) : (
          <span className="badge teal">
            <Send size={11} /> on
          </span>
        )}
      </div>

      <div>
        <div className="ident-name">
          {name ? name : <span className="ident-absent">{nameAbsence(enabled, isMt)}</span>}
        </div>
        {/* Where the name came from, when the daemon told us. `name_from_device`
            is the difference between a name this table authored and `[device]
            name` standing in, and presenting the inherited one as authored is a
            claim the config never made. With no table view there is nothing to
            say, so nothing is said. */}
        {name && fromDevice ? (
          <div className="hist-label">inherited from [device] name</div>
        ) : name && file ? (
          <div className="hist-label">set by this block</div>
        ) : null}
      </div>

      {!side ? (
        <p className="muted-note">
          This run reports the file only, so there is no node id or timer to show yet.
        </p>
      ) : enabled && !armed ? (
        <p className="muted-note">{notArmedReason(monitor, fabric)}</p>
      ) : null}

      <div className="chips">
        {bounds ? (
          // The cadence is a config key, so this is a file write like the enable
          // beside it: the picker shows the file's value and says what this run is
          // still on until the restart.
          <IntervalPicker
            fileInterval={file?.interval_s ?? null}
            runningInterval={armedInterval}
            min_s={bounds.min_s}
            max_s={bounds.max_s}
            default_s={bounds.default_s}
            table={table}
            busy={busy}
            onWrite={onInterval}
          />
        ) : interval !== null ? (
          // No served range (a daemon older than the picker), or no table at all:
          // "every 0 s" would be a number the daemon never answered.
          <span className="chip">
            every <b>{period(interval)}</b>
          </span>
        ) : (
          <span className="chip">
            interval <span className="ident-absent">not reported</span>
          </span>
        )}
        {slot ? (
          <span
            className="chip"
            title={
              source === "slot"
                ? "this table's own `slot` key"
                : source === "plan"
                  ? "the table names no slot, so it uses the plan's own " +
                    (isMt ? "Meshtastic" : "MeshCore") +
                    " egress"
                  : // A resolved slot with no provenance: the run named the air
                    // but not which config key chose it.
                    "chosen by this run"
            }
          >
            slot <b>{slot}</b>
            {source ? ` · ${source}` : ""}
          </span>
        ) : (
          <span className="chip">
            slot <span className="ident-absent">{slotAbsence(side, enabled, armed, isMt)}</span>
          </span>
        )}
        <span className="chip">
          {side ? (
            <>
              sent <b>{side.sent.toLocaleString()}</b>{" "}
              {/* A schedule that was never armed has sent 0 because nothing could
                  send, which is not the same fact as one that has run and sent 0. */}
              <span className="ident-qual">{side.armed ? "this run" : "nothing armed"}</span>
            </>
          ) : (
            <>
              sent <span className="ident-absent">not known yet</span>
            </>
          )}
        </span>
        <span className="chip">
          {/* The other end of the same schedule: a "sent 40 min ago / next in
              5 h 51 m" pair is two reads of one clock. `last_epoch` is persisted
              with the counter and the packet id, so it survives a restart — and
              it is `null` only before the first frame, or for a state file
              written before that field existed (`sent` without a stamp). */}
          {side?.last_epoch ? (
            <>
              last sent <b>{relative(side.last_epoch, now)}</b>
            </>
          ) : (
            <>
              last sent <span className="ident-absent">{side?.armed ? "no stamp recorded" : "—"}</span>
            </>
          )}
        </span>
        <span className="chip">
          {next ? (
            <>
              next <b>{next}</b>
            </>
          ) : (
            <>
              next <span className="ident-absent">{nextAbsence(side, enabled)}</span>
            </>
          )}
        </span>
      </div>

      {slotMoved ? (
        <p className="muted-note">
          The file now names <code>slot = "{ownSlot}"</code>, but this run leaves on{" "}
          <b>{slot}</b>: a pending write, armed at the next start.
        </p>
      ) : null}

      <div className="ident-lines">
        <Line k="node id">
          {side?.node_id ? (
            <span className="mono">{side.node_id}</span>
          ) : (
            <span className="ident-absent">{nodeIdAbsence(side, enabled)}</span>
          )}
        </Line>

        <Line k="public key">
          {side?.public_key ? (
            <HexValue value={side.public_key} />
          ) : (
            <span className="ident-absent">{publicKeyAbsence(side, enabled, isMt)}</span>
          )}
        </Line>

        <Line k="key path">
          {side?.key || file?.key ? (
            <span className="mono">{side?.key ?? file?.key}</span>
          ) : (
            // The daemon resolves this path even when nothing is armed, so an
            // absent one is a daemon that cannot answer, not a missing key file.
            <span className="ident-absent">not known yet</span>
          )}
        </Line>

        {isMt ? (
          <Line k="channel">
            {!channelName ? (
              <span className="ident-absent">
                {side || mtFile
                  ? // A view that knows about the channel said there is none.
                    <>
                      no <code>[channel]</code> — add one on the Channels page
                    </>
                  : // Neither view exists (a daemon older than both), so the page has
                    // not been told either way and must not claim the row is missing.
                    "not known yet"}
              </span>
            ) : (
              <>
                <span className="mono">{channelName}</span>
                {channelHash ? (
                  <>
                    {" · "}
                    <span className="mono">{channelHash}</span>
                  </>
                ) : (
                  // The row exists; only its hash is unavailable, which is a
                  // different fact from having no row at all.
                  <span className="ident-absent"> — no hash until the channel key decodes</span>
                )}
              </>
            )}
          </Line>
        ) : (
          <Line k="advert type">
            {mcFile ? (
              <>
                <span className="mono">{mcFile.type}</span>
                <span className="ident-absent"> — MeshCore calls this a type, not a role</span>
              </>
            ) : (
              // `effective.mc_advertise` is an object on every daemon that knows the
              // table, so an absent one is an older daemon, not an absent block.
              <span className="ident-absent">not known yet</span>
            )}
          </Line>
        )}

        {isMt ? (
          <Line k="role">
            {mtFile ? (
              <>
                <b>{mtFile.role.replace(/_/g, " ")}</b>
                <span className="ident-absent"> · role {mtFile.role_number}</span>
              </>
            ) : side?.role != null ? (
              // The engine answers the number even when the config view does not
              // carry the spelling, so show what there is instead of nothing.
              <>
                <b>role {side.role}</b>
                <span className="ident-absent"> — the run reports the number, not the name</span>
              </>
            ) : (
              <span className="ident-absent">not known yet</span>
            )}
          </Line>
        ) : null}
      </div>

      {panel ? (
        panel
      ) : (
        <div className="ident-actions">
          {enabled ? (
            <button type="button" className="btn sm" onClick={onDisable} disabled={busy}>
              <CircleSlash size={13} /> {busy ? "Writing…" : "Disable"}
            </button>
          ) : (
            <button type="button" className="btn sm" onClick={onEnable} disabled={busy} title={enableHint}>
              <Send size={13} /> {busy ? "Writing…" : enableLabel}
            </button>
          )}
          {/* The one control that transmits now rather than arming a file: it
              only exists for an armed frame, and it queues (never sends) from
              the browser's point of view (see SendNow). */}
          {enabled ? (
            <SendNow
              protocol={airframe === "meshcore" ? "meshcore" : "meshtastic"}
              disabled={!armed || monitor}
              why={
                monitor
                  ? "a monitor run never transmits — switch to relaying first"
                  : "not armed in this run (for example, this radio's slots belong to another board in a fabric)"
              }
              reload={reload}
            />
          ) : null}
          <span className="hist-label">writes the file · restart to arm it</span>
        </div>
      )}
    </section>
  );
}

/* ── the sentences a null has to come with ─────────────────────────────────── */

function nameAbsence(enabled: boolean, isMt: boolean): string {
  if (!enabled) return "off — no name is broadcast";
  return isMt ? "no name set" : "no name — MeshCore drops a nameless advert";
}

function slotAbsence(side: IdentitySide | null, enabled: boolean, armed: boolean, isMt: boolean): string {
  if (!side) return "not known yet";
  if (!enabled) return "off";
  if (!armed) return "no slot until this run arms it";
  return isMt ? "no Meshtastic slot in the plan" : "no MeshCore slot in the plan";
}

function nextAbsence(side: IdentitySide | null, enabled: boolean): string {
  if (!side) return "not known yet";
  if (!enabled) return "off";
  if (!side.armed) return "waits for a restart";
  return "no timer yet";
}

function nodeIdAbsence(side: IdentitySide | null, enabled: boolean): string {
  if (!side) return "this daemon does not report one";
  if (!enabled) return "off";
  if (!side.armed) return "unknown until the next restart";
  return "not read yet";
}

function publicKeyAbsence(side: IdentitySide | null, enabled: boolean, isMt: boolean): string {
  // MeshCore has no place that holds a key separately: the node id *is* the
  // key's first bytes. So this row is never a gap there, and a page that prints
  // "absent" would be wrong about a node that is signing fine.
  if (!isMt) return "carried by the id above";
  if (!side) return "this daemon does not report one";
  if (!enabled) return "off";
  if (!side.armed) return "unknown until the next restart";
  return "not published";
}
