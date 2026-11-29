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
import { useToken } from "../context/TokenContext";
import { countdown, period } from "../format";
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
  lines.push(res.changed ? `${label} written.` : `${label} did not move — no write, no backup, no diff.`);
  // The sentence the card must never leave out: a write is not a change on air.
  lines.push(
    res.restart_required
      ? "restart_required — nothing is on air until the daemon restarts; this run keeps the schedule it armed with."
      : "No restart needed: the run is already armed from exactly this text.",
  );
  if (res.matches_running === false) {
    lines.push("A restart was already pending: the file on disk is ahead of what this run armed.");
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
  if (monitor) return "this is a monitor run: every transmit is refused, so the schedule never fires";
  if (fabric) return "a fabric radio only carries a schedule whose slot belongs to that radio";
  return "the engine armed no scheduler for this airframe on this run";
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
  const { token } = useToken();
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
    (body: AdvertWrite) => void run("mc_advertise", () => postAdvertWrite(token, body)),
    [run, token],
  );
  const writeNodeInfo = useCallback(
    (body: NodeInfoWrite) => void run("nodeinfo", () => postNodeInfoWrite(token, body)),
    [run, token],
  );

  const mc = identity?.meshcore ?? null;
  const mt = identity?.meshtastic ?? null;
  const mcFile = effective?.mc_advertise ?? null;
  const mtFile = effective?.nodeinfo ?? null;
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
      <p className="n" style={{ marginTop: 0 }}>
        Both schedules are <b>file writes</b>: enabling one answers <code>restart_required</code> and
        arms nothing until the daemon restarts, because a MeshCore advert timestamp must be strictly
        newer than the last one a peer saw, and a schedule started mid-run would reset it. What is
        on air <em>now</em> is read from <code>GET /api/status</code>; what the file will arm is the
        write’s own answer.
      </p>

      <div className="ident-grid">
        <Half
          title="MeshCore adverts"
          table="[mc_advertise]"
          airframe="meshcore"
          side={mc}
          file={mcFile}
          monitor={monitor}
          fabric={fabric}
          now={now}
          busy={busy === "mc_advertise"}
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
                  {deviceName ? (
                    <>
                      Prefilled from <code>[device] name</code> — change it if the name you want on
                      air is not that one. It is a starting value, not a value the{" "}
                      <code>[mc_advertise]</code> block holds.
                    </>
                  ) : (
                    <>
                      <code>[device] name</code> is empty, so there is nothing to prefill — type the
                      name peers will see.
                    </>
                  )}{" "}
                  The server refuses an enable that would leave the block nameless, because MeshCore
                  drops a nameless advert (<code>onAdvertRecv</code>) instead of advertising an
                  anonymous node.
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
          monitor={monitor}
          fabric={fabric}
          now={now}
          busy={busy === "nodeinfo"}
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

/* ── one airframe's half ──────────────────────────────────────────────────── */

function Half({
  title,
  table,
  airframe,
  side,
  file,
  monitor,
  fabric,
  now,
  busy,
  onEnable,
  onDisable,
  enableLabel,
  enableHint,
  panel,
}: {
  title: string;
  table: string;
  airframe: "meshcore" | "meshtastic";
  side: IdentitySide | null;
  file: McAdvertiseView | NodeInfoView | null;
  monitor: boolean;
  fabric: boolean;
  now: number;
  busy: boolean;
  onEnable: () => void;
  onDisable: () => void;
  enableLabel: string;
  enableHint: string;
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
  // The engine's interval if it answered, else the file's. Null only when neither
  // did, which is a different answer from `0`.
  const interval = side?.interval_s ?? file?.interval_s ?? null;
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
          <div className="hist-label">from [device] name — this block sets no long_name</div>
        ) : name && file ? (
          <div className="hist-label">the name this block sets</div>
        ) : null}
      </div>

      {!side ? (
        <p className="muted-note">
          <code>GET /api/status</code> answered no <code>identity</code> block, so this run reports
          the config only — the node id, the count and the timer are the engine’s to give.
        </p>
      ) : enabled && !armed ? (
        <p className="muted-note">
          Enabled in the config, {notArmedReason(monitor, fabric)}. The schedule below is what the
          file says, not what this run will do.
        </p>
      ) : null}

      <div className="chips">
        {interval !== null ? (
          <span className="chip">
            every <b>{period(interval)}</b>
          </span>
        ) : (
          // No interval from either side: "every 0 s" would be a number the daemon
          // never answered.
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
                  : // A resolved slot with no provenance: the daemon named the air it
                    // leaves on but not which config key decided it (the not-armed arm
                    // of `identity` answers `slot_source: null`).
                    "which config key resolved this slot was not reported"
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
              sent <b>{side.sent.toLocaleString()}</b>
              {/* A schedule that was never armed has sent 0 because nothing could
                  send, which is not the same fact as one that has run and sent 0. */}
              <span className="ident-qual">{side.armed ? "across restarts" : "nothing armed"}</span>
            </>
          ) : (
            <>
              sent <span className="ident-absent">not reported — no identity block</span>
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
            // absent one means an older daemon, not a missing key file.
            <span className="ident-absent">not reported by this run</span>
          )}
        </Line>

        {isMt ? (
          <Line k="channel">
            {!channelName ? (
              <span className="ident-absent">
                {side || mtFile
                  ? // A view that knows about the channel said there is none.
                    <>
                      no <code>[channel]</code> row is armed, so a nodeinfo has nothing to sign with
                    </>
                  : // Neither view exists (a daemon older than both), so the page has
                    // not been told either way and must not claim the row is missing.
                    "not reported: this run serves no identity block and no [nodeinfo] view"}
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
                <span className="ident-absent"> — MeshCore adverts carry a type, not a role</span>
              </>
            ) : (
              // `effective.mc_advertise` is an object on every daemon that knows the
              // table, so an absent one is an older daemon, not an absent block.
              <span className="ident-absent">not reported by this run</span>
            )}
          </Line>
        )}

        {isMt ? (
          <Line k="role">
            {mtFile ? (
              <>
                <b>{mtFile.role.replace(/_/g, " ")}</b>
                <span className="ident-absent">
                  {" "}
                  · number {mtFile.role_number}, published in the <code>User</code> and taken from{" "}
                  <code>[relay] role</code>
                </span>
              </>
            ) : side?.role != null ? (
              // The engine answers the number even when the config view does not
              // carry the spelling, so show what there is instead of nothing.
              <>
                <b>role number {side.role}</b>
                <span className="ident-absent"> — this run serves no [nodeinfo] view to name it</span>
              </>
            ) : (
              <span className="ident-absent">not reported by this run</span>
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
          <span className="hist-label">writes the file · restart to arm it</span>
        </div>
      )}
    </section>
  );
}

/* ── the sentences a null has to come with ─────────────────────────────────── */

function nameAbsence(enabled: boolean, isMt: boolean): string {
  if (!enabled) return "off — no name is broadcast";
  return isMt
    ? "no name resolved: [device] name is empty and [nodeinfo] sets no long_name"
    : "no name in [mc_advertise] — MeshCore would drop the advert";
}

function slotAbsence(side: IdentitySide | null, enabled: boolean, armed: boolean, isMt: boolean): string {
  const airframe = isMt ? "Meshtastic" : "MeshCore";
  if (!side) return "not reported";
  if (!enabled) return `off — nothing is scheduled on the plan's ${airframe} egress`;
  if (!armed) return `not armed on this run, so the plan's ${airframe} egress was never resolved`;
  // Armed with no slot: the run has a schedule but could not name the air it
  // leaves on, which is not the same sentence as "not armed".
  return `armed, but this run named no ${airframe} slot for it`;
}

function nextAbsence(side: IdentitySide | null, enabled: boolean): string {
  if (!side) return "not reported";
  if (!enabled) return "off — nothing is scheduled";
  if (!side.armed) return "not armed on this run";
  return "no timer published";
}

function nodeIdAbsence(side: IdentitySide | null, enabled: boolean): string {
  if (!side) return "the engine reported no identity block";
  if (!enabled) return "off — no identity is armed";
  if (!side.armed) return "unknown on this run: the key file is only opened by a scheduler";
  return "the key file has not been opened yet";
}

function publicKeyAbsence(side: IdentitySide | null, enabled: boolean, isMt: boolean): string {
  if (!isMt) {
    return "MeshCore sends no separate key field: the node id is the public key’s leading bytes and the key itself travels inside every advert";
  }
  if (!side) return "the engine reported no identity block";
  if (!enabled) return "off — no identity is armed";
  if (!side.armed) return "unknown on this run: the key file is only opened by a scheduler";
  return "not published by this daemon";
}
