import { useCallback, useRef, useState, type ReactNode } from "react";
import {
  AlertTriangle,
  CircleSlash,
  Eye,
  EyeOff,
  Info,
  Pencil,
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
import { countdown, relative } from "../format";
import { IntervalPicker, intervalLabel } from "./IntervalPicker";
import { RestartButton } from "./RestartButton";
import { WriteOutcome, type WriteOutcomeProps } from "./WriteOutcome";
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

/** Meshtastic's own maxima (`rr_meshtastic::identity::{LONG_NAME_MAX,
 * SHORT_NAME_MAX}`), which the route checks the same way. A long name is a
 * display name; the short one is what a crowded node list prints. */
const LONG_NAME_MAX = 24;
const SHORT_NAME_MAX = 4;

const utf8 = (s: string) => new TextEncoder().encode(s).length;

function advertNameProblem(name: string): string | null {
  const trimmed = name.trim();
  if (!trimmed) return "MeshCore drops a nameless advert";
  const banned = [...trimmed].filter((c) => BANNED_CHARS.includes(c));
  if (banned.length) return `MeshCore forbids ${banned.join(" ")} — it strips them on air`;
  const bytes = utf8(trimmed);
  if (bytes > ADVERT_NAME_MAX) return `at most ${ADVERT_NAME_MAX} bytes (this is ${bytes})`;
  return null;
}

/** Both Meshtastic names in one verdict, because the nodeinfo frame carries the
 * pair and a form that let one through and refused the other would post a write
 * the route sends back as a 400. */
function mtNameProblem(long: string, short: string): string | null {
  const l = long.trim();
  const s = short.trim();
  if (!l) return "a long name is required";
  if (utf8(l) > LONG_NAME_MAX) return `long name: at most ${LONG_NAME_MAX} bytes (this is ${utf8(l)})`;
  if (!s) return "a short name is required";
  if (utf8(s) > SHORT_NAME_MAX) return `short name: at most ${SHORT_NAME_MAX} bytes (this is ${utf8(s)})`;
  return null;
}

/** The name keys a `set` may carry, per airframe: MeshCore's advert takes
 * `name`, Meshtastic's `long_name`/`short_name`. One shape because one form
 * fills both, and the route refuses the other airframe's keys by name. */
type NameBody = { long_name?: string; short_name?: string; name?: string };

/** The name editor. One form for both airs, because the operator's question is
 * one question — "what should this radio call itself" — and the two airs answer
 * it with a different number of fields. Every value is prefilled from the
 * **file's** table, so opening it and writing is a no-op rather than a rewrite.
 */
function RenameForm({
  airframe,
  longName,
  shortName,
  busy,
  onSubmit,
  onCancel,
}: {
  airframe: "meshtastic" | "meshcore";
  longName: string;
  shortName: string;
  busy: boolean;
  onSubmit: (body: NameBody) => void;
  onCancel: () => void;
}) {
  const isMt = airframe === "meshtastic";
  const [main, setMain] = useState(longName);
  const [short, setShort] = useState(shortName);
  const problem = isMt ? mtNameProblem(main, short) : advertNameProblem(main);

  return (
    <form
      className="ident-form"
      onSubmit={(e) => {
        e.preventDefault();
        if (problem || busy) return;
        onSubmit(
          isMt ? { long_name: main.trim(), short_name: short.trim() } : { name: main.trim() },
        );
      }}
    >
      <label className="field">
        {isMt ? "Long name" : "Advert name"}
        <input
          className="input mono"
          type="text"
          autoComplete="off"
          spellCheck={false}
          maxLength={isMt ? LONG_NAME_MAX * 4 : ADVERT_NAME_MAX * 4}
          value={main}
          onChange={(e) => setMain(e.target.value)}
        />
      </label>
      {isMt ? (
        <label className="field">
          Short name
          <input
            className="input mono"
            type="text"
            autoComplete="off"
            spellCheck={false}
            maxLength={SHORT_NAME_MAX * 4}
            value={short}
            onChange={(e) => setShort(e.target.value)}
          />
        </label>
      ) : null}
      {problem ? <p className="muted-note">{problem}.</p> : null}
      <div className="ident-actions">
        <button type="submit" className="btn primary sm" disabled={!!problem || busy}>
          <Send size={13} /> {busy ? "Writing…" : "Save name"}
        </button>
        <button type="button" className="btn ghost sm" onClick={onCancel} disabled={busy}>
          Cancel
        </button>
      </div>
    </form>
  );
}

/** The name editor as the cadence picker is: a closed disclosure whose summary
 * names what it edits, seeding its fields when it opens — never from an
 * abandoned half-edit — and a write the card posts, so the outcome box and its
 * `Restart daemon` belong to the card, not to this form. */
function NameDisclosure({
  noun,
  airframe,
  longName,
  shortName,
  busy,
  onWrite,
}: {
  noun: string;
  airframe: "meshcore" | "meshtastic";
  longName: string;
  shortName: string;
  busy: boolean;
  onWrite: (body: NameBody) => void;
}) {
  const [open, setOpen] = useState(false);
  const closer = useRef<HTMLDetailsElement | null>(null);

  return (
    <details
      className="intv"
      ref={closer}
      onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)}
    >
      <summary className="intv-sum">
        <Pencil size={12} aria-hidden="true" />
        <span className="intv-n">{noun}</span>
      </summary>
      <div className="intv-body">
        {/* Mounted only while open, so every opening re-seeds from the table's
            current names: the file half when there is one, the armed value when
            there is not — and an edit abandoned last time is never posted. */}
        {open ? (
          <RenameForm
            airframe={airframe}
            longName={longName}
            shortName={shortName}
            busy={busy}
            onSubmit={(body) => {
              // Closes on submit the way the cadence picker does: the card's
              // outcome box carries the answer, and a failed write is retried
              // from a form re-seeded with the file's own names.
              onWrite(body);
              closer.current?.removeAttribute("open");
            }}
            onCancel={() => closer.current?.removeAttribute("open")}
          />
        ) : null}
      </div>
    </details>
  );
}

/** The confirmation box, as the operator asked for it on 2026-12-11: two
 * things — `Config updated` and a button that makes it live. Everything the
 * box used to say (which table moved, what the run will do after the restart,
 * the armed run's countdown) is on the card above this box, where it belongs:
 * the box confirms the write, the card reports the run. */
function describe(res: IdentityWriteResult, reload: () => void): WriteOutcomeProps {
  return {
    kind: "ok",
    title: res.changed ? "Config updated" : "Config unchanged",
    line: null,
    details: [],
    warnings: res.warnings ?? [],
    wrote: res.written ?? null,
    backup: res.backup ?? null,
    children:
      res.changed && res.restart_required ? (
        <RestartButton onDone={reload} />
      ) : null,
  };
}

/** Why `enabled: true` next to `armed: false` — the state that reads as a broken
 * schedule and is not one. The badge carries "on · not armed"; this line is only
 * the cause, because "not armed" without a reason is the same dead end as a
 * blank cell. */
function notArmedReason(monitor: boolean, fabric: boolean): string {
  if (monitor) return "a monitor run never transmits";
  if (fabric) return "another board in the fabric owns this slot";
  return "not armed on this run";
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
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);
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
        setOutcome(describe(res, () => reloadRef.current()));
        setNameDraft(null);
      } catch (e) {
        // The daemon's own sentence, verbatim: a 400 from `Config::validate` says
        // which key it refused, and paraphrasing it would lose the remedy.
        const msg = e instanceof ApiError ? e.message : (e as Error).message;
        setOutcome({
          kind: "err",
          title: "Not written",
          line: msg,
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
  /** The two name writes. Both are a plain `set` — no `action` — so only the name
   * keys move and `enabled`, `interval_s` and `slot` keep the file's own text. */
  const renameAdvert = useCallback(
    (b: { name?: string }) => void run("mc_advertise", () => postAdvertWrite({ ...b })),
    [run],
  );
  const renameNodeInfo = useCallback(
    (b: { long_name?: string; short_name?: string }) =>
      void run("nodeinfo", () => postNodeInfoWrite({ ...b })),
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
        <span>Broadcast names and schedules.</span>
        <details className="inline-help ident-help">
          <summary>Help</summary>
          <p className="n">
            Names and cadences write the file; a restart arms them.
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
            mcHasName ? "writes enabled = true" : "the file has no name, so this asks for one"
          }
          onRename={renameAdvert}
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
                    maxLength={ADVERT_NAME_MAX * 4}
                    placeholder="the name peers will see"
                    value={nameDraft}
                    onChange={(e) => setNameDraft(e.target.value)}
                  />
                </label>
                <p className="muted-note">
                  {deviceName
                    ? "Starts from [device] name — edit if it should differ."
                    : "No [device] name — type one."}
                </p>
                {nameProblem ? <p className="muted-note">{nameProblem}.</p> : null}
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
          enableHint="writes enabled = true"
          onRename={renameNodeInfo}
        />
      </div>

      {outcome ? <WriteOutcome {...outcome} className="ident-outcome" /> : null}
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
  onRename,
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
  /** Post a name write. The disclosure that collects it is this half's; the
   * outcome box and the restart belong to the card. */
  onRename: (body: NameBody) => void;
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
  // A name write moves the file and not the run, so until the restart the two
  // names disagree — the same pending-write fact the cadence picker states, and
  // the reason the headline above keeps saying the armed one. The editor seeds
  // from the file's table, and from the armed value only when there is no file
  // half — which the form does not claim to know apart.
  const armedName = side?.name?.trim() ?? "";
  const fileName = (isMt ? mtFile?.long_name : mcFile?.name)?.trim() ?? "";
  const namePending = !!side && !!armedName && !!fileName && fileName !== armedName;
  const seedLong = isMt
    ? (mtFile?.long_name ?? side?.name ?? "")
    : (mcFile?.name ?? side?.name ?? "");
  const seedShort = mtFile?.short_name ?? side?.short_name ?? "";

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
          // The route's floor, beside the picker's: a file cadence the menu would
          // not offer — this bench's 900 s advert — still has to be writable.
          route_min_s: file.interval_route_min_s ?? null,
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
          {name ? name : <span className="ident-absent">{nameAbsence(enabled)}</span>}
        </div>
        {/* Where the name came from, when the daemon told us. `name_from_device`
            is the difference between a name this table authored and `[device]
            name` standing in, and presenting the inherited one as authored is a
            claim the config never made. With no table view there is nothing to
            say, so nothing is said. */}
        {name && fromDevice ? <div className="hist-label">from [device] name</div> : null}
        {namePending ? (
          <p className="muted-note">
            File names <code>{fileName}</code> — this run airs <code>{armedName}</code> until
            restart.
          </p>
        ) : null}
      </div>

      <NameDisclosure
        noun={isMt ? "nodeinfo names" : "advert name"}
        airframe={airframe}
        longName={seedLong}
        shortName={seedShort}
        busy={busy}
        onWrite={onRename}
      />

      {!side ? (
        <p className="muted-note">
          file only — no node id or timer yet.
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
            route_min_s={bounds.route_min_s}
            table={table}
            busy={busy}
            onWrite={onInterval}
          />
        ) : interval !== null ? (
          // No served range (a daemon older than the picker), or no table at all:
          // a period the daemon never answered would be a number this page made up.
          <span className="chip">
            interval <b>{intervalLabel(interval)}</b>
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
          File names slot <code>{ownSlot}</code>; this run leaves on <b>{slot}</b> until restart.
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

        {/* The key is inside every frame this node signs, so this row is a
            convenience rather than a fact about the run: when the daemon has not
            read one yet the row is left out instead of printing a sentence about
            its absence. */}
        {side?.public_key ? (
          <Line k="public key">
            <HexValue value={side.public_key} />
          </Line>
        ) : null}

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
                  <span className="ident-absent"> — no hash until the key decodes</span>
                )}
              </>
            )}
          </Line>
        ) : (
          <Line k="advert type">
            {mcFile ? (
              <span className="mono">{mcFile.type}</span>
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
                <b>{side.role}</b>
                <span className="ident-absent"> — number, not name</span>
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
              why={monitor ? "a monitor run never transmits" : "not armed in this run"}
              reload={reload}
            />
          ) : null}
        </div>
      )}
    </section>
  );
}

/* ── the sentences a null has to come with ─────────────────────────────────── */

function nameAbsence(enabled: boolean): string {
  return enabled ? "no name set" : "off";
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
