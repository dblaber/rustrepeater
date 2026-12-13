import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { KeyRound, Power, Save, Send, Trash2 } from "lucide-react";
import {
  ApiError,
  getEffective,
  postAdvert,
  postIdentityWrite,
  type Effective,
  type GeneratedIdentity,
  type IdentityEntity,
  type IdentityEntityWrite,
  type IdentityEntityWriteResult,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { latLon } from "../format";
import { usePoll } from "../hooks/usePoll";
import { useRoute } from "../router";
import { IntervalPicker, intervalLabel } from "./IntervalPicker";
import { PageTitle } from "./PageTitle";
import { WriteOutcome, type WriteOutcomeProps, writeOutcome } from "./WriteOutcome";
import "../styles/identities.css";

/**
 * `/identities` — the three scheduled broadcasts that say *who this radio is*:
 * the MeshCore advert (`[mc_advertise]`), the Meshtastic nodeinfo (`[nodeinfo]`)
 * and the fixed position (`[position]`), each with the slot whose assignment
 * carries it.
 *
 * The page is a pure API consumer of `GET /api/config/effective`, and it reads
 * the two halves the endpoint deliberately keeps apart: `*_file` is what the
 * file will arm at the next start — the editable half, because every write here
 * is a file write — and the plain key is what this run armed, shown only as
 * "running now" until a restart. A field is seeded from the file, only what
 * moved goes in the body (an absent key keeps the file's text), and a card says
 * out loud when the two halves disagree instead of presenting the armed value
 * as just-written.
 *
 * Slot assignment is owned by the slots (`Slot.identities`), not by these
 * tables: `/api/config/effective` resolves `mc_advertise.slot`,
 * `nodeinfo.slot` and `position.slot` from it. So this page never offers a slot
 * picker and writes no `slot`; it states the derived fact — `carried by slot X`
 * — and points at `/slots`, where the assignment is edited. A dormant identity
 * (no slot carries it) is said plainly, not treated as an error.
 *
 * Nothing here is secret: `key` is a filesystem path, and no value on this page
 * is ever put in a password field or in `localStorage`.
 */

/** MeshCore's name rules and Meshtastic's maxima, checked here too so a name is
 * fixed before a round-trip — the same pair the Overview's identity card
 * enforces for the same two routes. */
const ADVERT_NAME_MAX = 31;
const BANNED_CHARS = "[]\\:,?*";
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

/** Each Meshtastic name on its own: a write moves one or the other, and the
 * other's state is the file's, not this form's to refuse. */
function longNameProblem(long: string): string | null {
  const trimmed = long.trim();
  if (!trimmed) return "a long name is required";
  const bytes = utf8(trimmed);
  return bytes > LONG_NAME_MAX
    ? `long name: at most ${LONG_NAME_MAX} bytes (this is ${bytes})`
    : null;
}

function shortNameProblem(short: string): string | null {
  const trimmed = short.trim();
  if (!trimmed) return "a short name is required";
  const bytes = utf8(trimmed);
  return bytes > SHORT_NAME_MAX
    ? `short name: at most ${SHORT_NAME_MAX} bytes (this is ${bytes})`
    : null;
}

/** The slot whose assignment carries this identity, as `/api/config/effective`
 * resolves it. `slot` is the resolved value on a daemon new enough to fold the
 * assignment in; `slot_resolved` is the older table's own fallback field. Null
 * means no slot carries it — dormant, not broken. */
function carriedSlot(
  file: { slot?: string | null; slot_resolved?: string | null } | null,
): string | null {
  return file?.slot || file?.slot_resolved || null;
}

/** Read-only, and the page's one word on the assignment: the slot owns it, so
 * changing it is a click on /slots, never a write here. */
function CarriedBy({ slot }: { slot: string | null }) {
  if (slot) {
    return (
      <p className="muted-note idp-carried">
        carried by slot <b>{slot}</b>
      </p>
    );
  }
  return (
    <p className="muted-note idp-carried">
      No slot carries this identity yet — assign it on Slots.
    </p>
  );
}

/** The confirmation box every identity write ends in, in the dashboard's shared
 * words — `writeOutcome` is the one definition of those words, so an identity
 * write cannot read differently from a channel or a bus write. All three tables
 * answer it, so all three cards render it the same way. `extra` is the shared
 * box's own hook: a page adds what only it knows (a generated node id, a key
 * path) without copying the rest. */
function describe(
  res: IdentityEntityWriteResult,
  reload: () => void,
  extra?: Partial<WriteOutcomeProps>,
): WriteOutcomeProps {
  return writeOutcome(res, reload, extra);
}

/** One card's write plumbing: a single in-flight write, the outcome box, and a
 * refusal shown as the daemon's own sentence — a 400 names the key it refused,
 * and paraphrasing it would lose the remedy. `extra` decorates the answer with
 * what the action produced (the generator's node id and key path), computed
 * from the result itself. */
function useCardWrite(reload: () => void) {
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);

  const run = useCallback(
    async (
      send: () => Promise<IdentityEntityWriteResult>,
      extra?: (res: IdentityEntityWriteResult) => Partial<WriteOutcomeProps>,
    ) => {
      setBusy(true);
      setOutcome(null);
      try {
        const res = await send();
        reload();
        setOutcome(describe(res, reload, extra ? extra(res) : undefined));
      } catch (e) {
        const msg = e instanceof ApiError ? e.message : (e as Error).message;
        setOutcome({ kind: "err", title: "Not written", line: msg });
      } finally {
        setBusy(false);
      }
    },
    [reload],
  );

  return { busy, outcome, run };
}

/** "Send now" is not a file write: `POST /api/advert` parks one frame that the
 * scan loop transmits between dwells, so the answer is `queued` — a browser
 * thread cannot send, and claiming otherwise would describe a transmit it never
 * watched. Shown only while the file enables the table; disabled when the run
 * cannot put it on air (a monitor run) or has not armed it. */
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
      const label = protocol === "meshcore" ? "MeshCore advert" : "Meshtastic nodeinfo";
      setMsg({ kind: "ok", text: `${label} queued` });
      reload();
    } catch (e) {
      setMsg({ kind: "err", text: e instanceof ApiError ? e.message : (e as Error).message });
    } finally {
      setBusy(false);
    }
  }, [protocol, reload]);

  const label = protocol === "meshcore" ? "MeshCore advert" : "Meshtastic nodeinfo";
  return (
    <span className="idp-send">
      <button
        type="button"
        className="btn sm"
        onClick={send}
        disabled={disabled || busy}
        title={disabled ? why : `Queue the ${label} for the next dwell`}
      >
        <Send size={13} /> {busy ? "Queuing…" : "Send now"}
      </button>
      {msg ? (
        <span className={msg.kind === "ok" ? "idp-send-msg ok" : "idp-send-msg err"}>
          {msg.text}
        </span>
      ) : null}
    </span>
  );
}

/** A card's editable fields: seeded from the file's table, dirty only when a
 * field moved, re-seeded when the file moves under a clean draft — the same
 * mechanism the /config bus panel's fields use. `adopt` is what a successful
 * write calls: the file now holds the draft, so the draft is the baseline. */
function useDraft<S extends object>(seed: S) {
  const [draft, setDraft] = useState<S>(seed);
  const [base, setBase] = useState<S>(seed);
  const dirty = useMemo(
    () => JSON.stringify(draft) !== JSON.stringify(base),
    [draft, base],
  );
  useEffect(() => {
    if (!dirty) {
      setDraft(seed);
      setBase(seed);
    }
    // Only the seed's arrival re-seeds: `dirty` is read, not a dependency, so
    // a write's own baseline move cannot wipe a draft below.
  }, [seed]);
  const set = useCallback(<K extends keyof S>(key: K, value: S[K]) => {
    setDraft((prev) => ({ ...prev, [key]: value }) as S);
  }, []);
  const adopt = useCallback((next: S) => setBase(next), []);
  const discard = useCallback(() => {
    setDraft(seed);
    setBase(seed);
  }, [seed]);
  return { draft, set, base, dirty, adopt, discard };
}

interface IntervalBounds {
  min_s: number;
  max_s: number;
  default_s: number;
  route_min_s: number | null;
}

/** The picker's range from the table's own view; null when the daemon serves
 * none (older than the picker), which falls back to the read-only chip — a
 * period the daemon never answered would be a number this page made up. */
function boundsOf(
  view:
    | {
        interval_min_s?: number;
        interval_max_s?: number;
        interval_default_s?: number;
        interval_route_min_s?: number;
      }
    | null,
): IntervalBounds | null {
  if (!view || view.interval_min_s == null || view.interval_max_s == null) return null;
  return {
    min_s: view.interval_min_s,
    max_s: view.interval_max_s,
    default_s: view.interval_default_s ?? 12 * 3600,
    route_min_s: view.interval_route_min_s ?? null,
  };
}

function CardHead({
  title,
  table,
  badge,
}: {
  title: string;
  table: string;
  badge: ReactNode;
}) {
  return (
    <div className="idp-head">
      <div className="idp-title">
        {title}
        <small>{table}</small>
      </div>
      {badge}
    </div>
  );
}

/** What the file says against what this run airs: one sentence per differing
 * fact, in the Overview's own words, so a write is never presented as live
 * before the restart arms it. */

/** The on/off write. The badge in the head carries the file's state; this is
 * the control that moves it, and `aria-pressed` says which state it is in
 * without reading the tint. */
function ToggleButton({
  enabled,
  busy,
  disabled,
  why,
  onClick,
}: {
  enabled: boolean;
  busy: boolean;
  disabled?: boolean;
  why?: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className="btn sm"
      aria-pressed={enabled}
      disabled={busy || disabled}
      title={why}
      onClick={onClick}
    >
      <Power size={13} /> {busy ? "Writing…" : enabled ? "Turn off" : "Turn on"}
    </button>
  );
}

/** The cadence control, or the read-only chip when the daemon serves no range. */
function IntervalRow({
  bounds,
  fileInterval,
  running,
  floorS,
  table,
  busy,
  onWrite,
}: {
  bounds: IntervalBounds | null;
  fileInterval: number | null;
  running: number | null;
  floorS?: number | null;
  table: string;
  busy: boolean;
  onWrite: (seconds: number) => void;
}) {
  if (!bounds) {
    return (
      <span className="chip">
        interval{" "}
        <b>{fileInterval === null ? "not reported" : intervalLabel(fileInterval)}</b>
      </span>
    );
  }
  return (
    <IntervalPicker
      fileInterval={fileInterval}
      runningInterval={running}
      min_s={bounds.min_s}
      max_s={bounds.max_s}
      default_s={bounds.default_s}
      route_min_s={bounds.route_min_s}
      floor_s={floorS}
      table={table}
      busy={busy}
      onWrite={onWrite}
    />
  );
}

/* ── the identity list ────────────────────────────────────────────────────── */

/** The kind's human label and the config line it is stored under. */
function kindLabel(kind: string): string {
  switch (kind) {
    case "mc_advertise":
      return "MeshCore advert";
    case "nodeinfo":
      return "Meshtastic nodeinfo";
    default:
      return "Fixed position";
  }
}

/** One named identity entity: its editable fields, the on/off and interval
 * writes, the read-only carrier, and a two-step remove. Position has no name
 * or key; advert/nodeinfo do. */
function IdentityCard({ entity, reload }: { entity: IdentityEntity; reload: () => void }) {
  const { busy, outcome, run } = useCardWrite(reload);
  const isMc = entity.kind === "mc_advertise";
  const isMt = entity.kind === "nodeinfo";
  const isPos = entity.kind === "position";

  const seed = useMemo(
    () => ({
      name: entity.name ?? "",
      long: entity.long_name ?? "",
      short: entity.short_name ?? "",
      key: entity.key ?? "",
    }),
    [entity.name, entity.long_name, entity.short_name, entity.key],
  );
  const { draft, set, base, dirty, adopt, discard } = useDraft(seed);

  const nameMoved = isMc
    ? draft.name.trim() !== base.name.trim()
    : isMt
      ? draft.long.trim() !== base.long.trim() || draft.short.trim() !== base.short.trim()
      : false;
  const keyMoved = draft.key.trim() !== base.key.trim();
  let nameProblem: string | null = null;
  if (isMc && draft.name.trim() !== base.name.trim()) nameProblem = advertNameProblem(draft.name);
  if (isMt && draft.long.trim() !== base.long.trim()) nameProblem = longNameProblem(draft.long);
  if (isMt && draft.short.trim() !== base.short.trim() && nameProblem === null)
    nameProblem = shortNameProblem(draft.short);
  const nothingToSend = !nameMoved && !keyMoved;

  const save = () => {
    const body: IdentityEntityWrite = { action: "set", id: entity.id };
    if (isMc && draft.name.trim() !== base.name.trim()) body.name = draft.name.trim();
    if (isMt) {
      if (draft.long.trim() !== base.long.trim()) body.long_name = draft.long.trim();
      if (draft.short.trim() !== base.short.trim()) body.short_name = draft.short.trim();
    }
    if (keyMoved) body.key = draft.key.trim();
    void run(async () => {
      const res = await postIdentityWrite(body);
      adopt(draft);
      return res;
    });
  };

  const toggle = () =>
    void run(() =>
      postIdentityWrite({
        action: entity.enabled ? "disable" : "enable",
        id: entity.id,
      }),
    );

  const [confirmRemove, setConfirmRemove] = useState(false);
  const remove = () =>
    void run(async () => {
      const res = await postIdentityWrite({ action: "remove", id: entity.id });
      return res;
    });

  const bounds = boundsOf(entity);
  return (
    <section className="card pad idp-card" aria-label={kindLabel(entity.kind)}>
      <CardHead
        title={kindLabel(entity.kind)}
        table={entity.id === entity.kind ? `[${entity.kind}]` : `[[identities]] ${entity.id}`}
        badge={
          <span className={`badge ${entity.enabled ? "teal" : "dim"}`}>
            {entity.enabled ? "on" : "off"}
          </span>
        }
      />
      <div className="idp-id-row">
        <CarriedBy slot={carriedSlot(entity)} />
        {/* The key's node id, when the key file exists — a fact the daemon read
            for us, never one this page derives. "no key yet" is the honest
            null, not an error: `generate` (or a first start) is what makes it. */}
        {!isPos ? (
          <span className="chip">
            {entity.node_id ? (
              <>
                node <b>{entity.node_id}</b>
              </>
            ) : (
              "no key yet"
            )}
          </span>
        ) : null}
      </div>
      <div className="idp-fields">
        {isMc ? (
          <label className="field">
            Name
            <input
              className="input mono"
              type="text"
              autoComplete="off"
              spellCheck={false}
              maxLength={ADVERT_NAME_MAX * 4}
              placeholder="the name peers will see"
              value={draft.name}
              onChange={(e) => set("name", e.target.value)}
            />
          </label>
        ) : null}
        {isMt ? (
          <>
            <label className="field">
              Long name
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                maxLength={LONG_NAME_MAX * 4}
                value={draft.long}
                onChange={(e) => set("long", e.target.value)}
              />
            </label>
            <label className="field">
              Short name
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                maxLength={SHORT_NAME_MAX * 4}
                value={draft.short}
                onChange={(e) => set("short", e.target.value)}
              />
            </label>
          </>
        ) : null}
        {isPos ? (
          <div className="chips">
            {entity.lat != null && entity.lon != null ? (
              <>
                <span className="chip mono">{latLon(entity.lat)}</span>
                <span className="chip mono">{latLon(entity.lon)}</span>
                {entity.alt_m != null ? <span className="chip">{entity.alt_m} m</span> : null}
              </>
            ) : (
              <span className="chip">no coordinates</span>
            )}
          </div>
        ) : null}
      </div>
      {/* The key path is a path, not a daily control — one collapsed word, and
          the body carries the `details:not([open])` rule so nothing paints
          inside a closed disclosure (the trap the interval and password
          pickers already carry). */}
      {!isPos ? (
        <details className="adv idp-adv">
          <summary>Advanced — key path</summary>
          <div className="idp-adv-body">
            <label className="field">
              Key path
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                placeholder="identity seed file (a path, never a key)"
                value={draft.key}
                onChange={(e) => set("key", e.target.value)}
              />
            </label>
          </div>
        </details>
      ) : null}
      {nameProblem ? <p className="muted-note">{nameProblem}.</p> : null}
      {dirty && nothingToSend && !nameProblem ? (
        <p className="muted-note">Nothing to write — the file keeps its value.</p>
      ) : null}
      <div className="idp-actions">
        <ToggleButton enabled={entity.enabled} busy={busy} onClick={toggle} />
        <button
          type="button"
          className="btn primary sm"
          disabled={busy || nothingToSend || !!nameProblem}
          onClick={save}
        >
          <Save size={13} /> {busy ? "Writing…" : "Save"}
        </button>
        {dirty ? (
          <button type="button" className="btn ghost sm" disabled={busy} onClick={discard}>
            Discard
          </button>
        ) : null}
        {!isPos ? (
          <SendNow
            protocol={isMc ? "meshcore" : "meshtastic"}
            disabled={!entity.enabled}
            why="turn this identity on first"
            reload={reload}
          />
        ) : null}
        {confirmRemove ? (
          <>
            <button type="button" className="btn danger sm" disabled={busy} onClick={remove}>
              <Trash2 size={13} /> Remove
            </button>
            <button
              type="button"
              className="btn ghost sm"
              disabled={busy}
              onClick={() => setConfirmRemove(false)}
            >
              Keep
            </button>
          </>
        ) : (
          <button
            type="button"
            className="btn ghost sm"
            disabled={busy}
            onClick={() => setConfirmRemove(true)}
          >
            <Trash2 size={13} /> Remove…
          </button>
        )}
      </div>
      <div className="chips">
        <IntervalRow
          bounds={bounds}
          fileInterval={entity.interval_s}
          running={null}
          floorS={entity.interval_floor_s ?? null}
          table={entity.id === entity.kind ? `[${entity.kind}]` : entity.id}
          busy={busy}
          onWrite={(s) =>
            void run(() => postIdentityWrite({ action: "set", id: entity.id, interval_s: s }))
          }
        />
      </div>
      {outcome ? <WriteOutcome {...outcome} /> : null}
    </section>
  );
}

/** The generator: pick the mesh protocol, give it a name, one click makes or
 * adopts the identity key and writes the row on. The node id and key path the
 * daemon answered ride in the shared box as two facts, and `Assign on Slots`
 * is the new row's next step — a generated identity has no carrier yet. */
function GenerateIdentity({ reload }: { reload: () => void }) {
  const { navigate } = useRoute();
  const [kind, setKind] = useState<"nodeinfo" | "mc_advertise">("nodeinfo");
  const [name, setName] = useState("");
  const [longName, setLongName] = useState("");
  const [shortName, setShortName] = useState("");
  const [made, setMade] = useState<GeneratedIdentity | null>(null);
  const { busy, outcome, run } = useCardWrite(reload);

  const isMc = kind === "mc_advertise";
  // MeshCore drops a nameless advert, so an empty field is a blocker here; a
  // Meshtastic name is optional — the daemon falls back to `[device] name`
  // and its first four bytes, so an empty field is the default, not a problem.
  const nameProblem = isMc ? advertNameProblem(name) : null;

  const generate = () => {
    setMade(null);
    void run(async () => {
      const body: IdentityEntityWrite = { action: "generate", kind };
      if (isMc) {
        body.name = name.trim();
      } else {
        if (longName.trim()) body.long_name = longName.trim();
        if (shortName.trim()) body.short_name = shortName.trim();
      }
      const res = await postIdentityWrite(body);
      setMade(res.identity ?? null);
      // The row exists now; the generator's fields belong to the next one.
      setName("");
      setLongName("");
      setShortName("");
      return res;
    }, (res) => ({
      details: [
        res.identity && `node ${res.identity.node_id}`,
        res.identity && `key ${res.identity.key_path}`,
      ],
    }));
  };

  return (
    <section className="card pad idp-card" aria-label="generate an identity">
      <CardHead title="Generate identity" table="[[identities]]" badge={null} />
      <div className="idp-fields">
        <label className="field">
          Mesh protocol
          <select
            className="input"
            value={kind}
            disabled={busy}
            onChange={(e) => {
              setKind(e.target.value as "nodeinfo" | "mc_advertise");
              setMade(null);
            }}
          >
            <option value="nodeinfo">Meshtastic nodeinfo</option>
            <option value="mc_advertise">MeshCore advert</option>
          </select>
        </label>
        {isMc ? (
          <label className="field">
            Name
            <input
              className="input mono"
              type="text"
              autoComplete="off"
              spellCheck={false}
              maxLength={ADVERT_NAME_MAX * 4}
              placeholder="the name peers will see"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </label>
        ) : (
          <>
            <label className="field">
              Long name
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                maxLength={LONG_NAME_MAX * 4}
                placeholder="defaults to the device name"
                value={longName}
                onChange={(e) => setLongName(e.target.value)}
              />
            </label>
            <label className="field">
              Short name
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                maxLength={SHORT_NAME_MAX * 4}
                placeholder="first four bytes of the long name"
                value={shortName}
                onChange={(e) => setShortName(e.target.value)}
              />
            </label>
          </>
        )}
      </div>
      {nameProblem ? <p className="muted-note">{nameProblem}.</p> : null}
      <div className="idp-actions">
        <button
          type="button"
          className="btn primary sm"
          disabled={busy || !!nameProblem}
          onClick={generate}
        >
          <KeyRound size={13} /> {busy ? "Generating…" : "Generate identity"}
        </button>
      </div>
      {outcome ? <WriteOutcome {...outcome} /> : null}
      {outcome && made ? (
        <div className="idp-actions">
          <button type="button" className="btn ghost sm" onClick={() => navigate("/slots")}>
            Assign on Slots
          </button>
        </div>
      ) : null}
    </section>
  );
}

/** An older daemon that serves no `identities` array: synthesise the three
 * legacy entities from the singleton tables so the page still renders. */
function legacyIdentities(eff: Effective): IdentityEntity[] {
  const out: IdentityEntity[] = [];
  const mc = eff.mc_advertise_file ?? eff.mc_advertise;
  if (mc) {
    out.push({
      id: "mc_advertise",
      kind: "mc_advertise",
      enabled: mc.enabled,
      interval_s: mc.interval_s,
      key: mc.key ?? null,
      name: mc.name ?? null,
      adv_type: mc.type,
      slot: mc.slot ?? null,
    });
  }
  const ni = eff.nodeinfo_file ?? eff.nodeinfo;
  if (ni) {
    out.push({
      id: "nodeinfo",
      kind: "nodeinfo",
      enabled: ni.enabled,
      interval_s: ni.interval_s,
      key: ni.key ?? null,
      long_name: ni.long_name ?? null,
      short_name: ni.short_name ?? null,
      slot: ni.slot ?? ni.slot_resolved ?? null,
    });
  }
  const pos = eff.position_file ?? eff.position;
  if (pos) {
    out.push({
      id: "position",
      kind: "position",
      enabled: pos.enabled,
      interval_s: pos.interval_s,
      key: null,
      lat: pos.lat ?? null,
      lon: pos.lon ?? null,
      alt_m: pos.alt_m ?? null,
      precision_bits: pos.precision_bits,
      slot: pos.slot ?? pos.slot_resolved ?? null,
    });
  }
  return out;
}

/* ── the page ────────────────────────────────────────────────────────────── */

export function IdentitiesPage() {
  const credential = useAuth().version();
  const { navigate } = useRoute();
  const { data: eff, error, loading, refresh } = usePoll(
    () => getEffective(),
    5000,
    [credential],
  );

  if (error && !eff) {
    return (
      <div className="card pad">
        <div className="empty">
          <div className="big">⚠</div>
          <p>Could not read the running config.</p>
          <p className="n">{error.message}</p>
        </div>
      </div>
    );
  }
  if (loading && !eff) {
    return (
      <div className="card pad">
        <div className="empty">Reading the identities…</div>
      </div>
    );
  }
  if (!eff) return null;

  // An empty array is a real answer: every identity table is off or removed.
  // Falling back to the legacy tables whenever the array is empty re-rendered
  // the entity the operator had just removed, so Remove looked broken.
  const identities = eff.identities != null ? eff.identities : legacyIdentities(eff);

  return (
    <>
      <PageTitle
        title="Identities"
        summary="The broadcasts that say who this radio is."
        help={<p>A slot carries each identity. Writes apply themselves.</p>}
      >
        <button
          type="button"
          className="btn ghost sm"
          onClick={() => navigate("/slots")}
        >
          Go to Slots
        </button>
      </PageTitle>
      <div className="idp-grid">
        <GenerateIdentity reload={refresh} />
        {identities.map((e) => (
          <IdentityCard key={e.id} entity={e} reload={refresh} />
        ))}
      </div>
    </>
  );
}
