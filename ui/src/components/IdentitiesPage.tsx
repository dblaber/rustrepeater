import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { Power, Save, Send } from "lucide-react";
import {
  ApiError,
  getEffective,
  postAdvert,
  postAdvertWrite,
  postNodeInfoWrite,
  postPosition,
  type AdvertWrite,
  type Effective,
  type EffectiveSlot,
  type IdentityWriteResult,
  type NodeInfoWrite,
  type PositionWrite,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { usePoll } from "../hooks/usePoll";
import { latLon, period } from "../format";
import { IntervalPicker, intervalLabel } from "./IntervalPicker";
import { PageTitle } from "./PageTitle";
import { RestartButton } from "./RestartButton";
import { WriteOutcome, type WriteOutcomeProps } from "./WriteOutcome";
import "../styles/identities.css";

/**
 * `/identities` — the three scheduled broadcasts that say *who this radio is*:
 * the MeshCore advert (`[mc_advertise]`), the Meshtastic nodeinfo (`[nodeinfo]`)
 * and the fixed position (`[position]`), each with the slot it leaves from.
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
 * An identity is never shown slot-less: a table that names no `slot` shows the
 * plan's first slot of its protocol, and moving the picker is how a slot gets
 * pinned — leaving it at the default writes nothing, because that is the slot
 * the daemon already resolves to.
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

function protocolLabel(p: string): string {
  if (p === "meshcore") return "MeshCore";
  if (p === "meshtastic") return "Meshtastic";
  return p;
}

/** The confirmation box every identity write ends in, in the dashboard's shared
 * words: `Config updated` / `Config unchanged`, the daemon's clause, its
 * warnings verbatim, the paths as chips, and the restart that arms a changed
 * file. All three tables answer it, so all three cards render it the same way. */
function describe(res: IdentityWriteResult, reload: () => void): WriteOutcomeProps {
  return {
    kind: "ok",
    title: res.changed ? "Config updated" : "Config unchanged",
    line: res.note ?? null,
    warnings: res.warnings ?? [],
    wrote: res.written ?? null,
    backup: res.backup ?? null,
    children:
      res.changed && res.restart_required ? (
        <RestartButton onDone={reload} />
      ) : null,
  };
}

/** One card's write plumbing: a single in-flight write, the outcome box, and a
 * refusal shown as the daemon's own sentence — a 400 names the key it refused,
 * and paraphrasing it would lose the remedy. */
function useCardWrite(reload: () => void) {
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);

  const run = useCallback(
    async (send: () => Promise<IdentityWriteResult>) => {
      setBusy(true);
      setOutcome(null);
      try {
        const res = await send();
        reload();
        setOutcome(describe(res, reload));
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

interface SlotOption {
  value: string;
  label: string;
}

/** The picker's options: the run's slots for this card, plus the draft's own
 * value when it names a slot the plan no longer has — a select that silently
 * shows another slot is worse than one that names the stale one. */
function slotOptions(
  slots: EffectiveSlot[],
  current: string,
  withProtocol: boolean,
): SlotOption[] {
  const opts: SlotOption[] = slots.map((s) => ({
    value: s.name,
    label: withProtocol ? `${s.name} · ${protocolLabel(s.protocol)}` : s.name,
  }));
  if (current && !opts.some((o) => o.value === current)) {
    opts.unshift({ value: current, label: `${current} — not in plan` });
  }
  return opts;
}

function SlotField({
  options,
  value,
  busy,
  onChange,
}: {
  options: SlotOption[];
  value: string;
  busy: boolean;
  onChange: (name: string) => void;
}) {
  return (
    <label className="field">
      Slot
      <select
        value={value}
        disabled={busy || options.length === 0}
        onChange={(e) => onChange(e.target.value)}
      >
        {options.length === 0 ? <option value="">no slot in plan</option> : null}
        {options.map((o) => (
          <option key={o.value} value={o.value}>
            {o.label}
          </option>
        ))}
      </select>
    </label>
  );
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
function DriftNotes({ lines }: { lines: ReactNode[] }) {
  if (lines.length === 0) return null;
  return (
    <>
      {lines.map((line, i) => (
        <p className="muted-note" key={i}>
          {line}
        </p>
      ))}
    </>
  );
}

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

/* ── the three cards ─────────────────────────────────────────────────────── */

/** `[mc_advertise]`: the signed MeshCore advert — the frame that makes this
 * radio a node in a MeshCore app. */
function AdvertCard({ eff, reload }: { eff: Effective; reload: () => void }) {
  // The editable half is the **file's** table; the armed one is only ever
  // "running now". `?? armed` is the older daemon that serves one half.
  const file = eff.mc_advertise_file ?? eff.mc_advertise;
  const armed = eff.mc_advertise;
  const noFile = eff.mc_advertise_file === null && armed != null;
  const slots = eff.slots.filter((s) => s.protocol === "meshcore");
  const defaultSlot = slots[0]?.name ?? null;
  const monitor = eff.monitor_only;
  const { busy, outcome, run } = useCardWrite(reload);

  const seed = useMemo(
    () => ({
      name: file?.name ?? "",
      slot: file?.slot ?? defaultSlot ?? "",
      key: file?.key ?? "",
    }),
    // Primitives, so the seed's identity moves when a *value* moved — not on
    // every poll tick — and a clean draft is never re-seeded for nothing.
    [file?.name, file?.slot, file?.key, defaultSlot],
  );
  const { draft, set, base, dirty, adopt, discard } = useDraft(seed);

  const nameMoved = draft.name.trim() !== base.name.trim();
  const slotMoved = draft.slot !== base.slot;
  const keyMoved = draft.key.trim() !== base.key.trim();
  const nameProblem = nameMoved ? advertNameProblem(draft.name) : null;
  const nothingToSend = !nameMoved && !slotMoved && !keyMoved;

  // MeshCore refuses a nameless advert, so an enable the file cannot do without
  // carries the field's name — the rule the route enforces, met up front.
  const fileHasName = !!(file?.name ?? "").trim();
  const enableProblem = fileHasName ? null : advertNameProblem(draft.name);

  const save = () => {
    const body: AdvertWrite = {
      action: "set",
      ...(nameMoved ? { name: draft.name.trim() } : {}),
      ...(slotMoved ? { slot: draft.slot } : {}),
      ...(keyMoved ? { key: draft.key.trim() } : {}),
    };
    void run(async () => {
      const res = await postAdvertWrite(body);
      adopt(draft);
      return res;
    });
  };

  const toggle = () => {
    const body: AdvertWrite = fileHasName
      ? { action: "enable" }
      : { action: "enable", name: draft.name.trim() };
    void run(() =>
      postAdvertWrite(file?.enabled ? { action: "disable" } : body),
    );
  };

  const drift: ReactNode[] = [];
  if (file && armed && file !== armed) {
    if (file.enabled !== armed.enabled) {
      drift.push(
        <>
          File says {file.enabled ? "on" : "off"} — this run is{" "}
          {armed.enabled ? "on" : "off"} until restart.
        </>,
      );
    }
    if ((file.name ?? "") !== (armed.name ?? "")) {
      drift.push(
        <>
          File names <code>{file.name || "—"}</code> — this run airs{" "}
          <code>{armed.name || "—"}</code> until restart.
        </>,
      );
    }
    const fileSlot = file.slot ?? defaultSlot;
    const runSlot = armed.slot ?? defaultSlot;
    if (fileSlot !== runSlot) {
      drift.push(
        <>
          File names slot <code>{fileSlot ?? "none"}</code>; this run leaves on{" "}
          <b>{runSlot ?? "none"}</b> until restart.
        </>,
      );
    }
    if ((file.key ?? "") !== (armed.key ?? "")) {
      drift.push(
        <>
          File key <code>{file.key ?? "none"}</code>; this run signs with{" "}
          <code>{armed.key ?? "none"}</code> until restart.
        </>,
      );
    }
  }

  const badge = !file ? (
    <span className="badge dim">not reported</span>
  ) : file.enabled ? (
    <span className="badge teal">on</span>
  ) : (
    <span className="badge dim">off</span>
  );

  return (
    <section className="card pad idp-card" aria-label="MeshCore adverts">
      <CardHead title="MeshCore adverts" table="[mc_advertise]" badge={badge} />
      {noFile ? (
        <p className="muted-note">No readable config file — showing this run's values.</p>
      ) : null}
      {file && file.slot == null && defaultSlot ? (
        <p className="muted-note">No slot named — showing the plan's first MeshCore slot.</p>
      ) : null}
      <DriftNotes lines={drift} />
      {!file ? (
        <p className="muted-note">this daemon does not report this table.</p>
      ) : (
        <>
          <div className="chips">
            <span className="chip" title="not writable from this page">
              type <b>{file.type}</b>
            </span>
          </div>
          <div className="idp-fields">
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
            <SlotField
              options={slotOptions(slots, draft.slot, false)}
              value={draft.slot}
              busy={busy}
              onChange={(name) => set("slot", name)}
            />
            <label className="field">
              Key path
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                placeholder="~/.config/rustrepeater/mc-identity.key"
                value={draft.key}
                onChange={(e) => set("key", e.target.value)}
              />
            </label>
          </div>
          {nameProblem ? <p className="muted-note">{nameProblem}.</p> : null}
          {dirty && nothingToSend && !nameProblem ? (
            <p className="muted-note">Nothing to write — the file keeps its value.</p>
          ) : null}
          <div className="idp-actions">
            <ToggleButton
              enabled={!!file.enabled}
              busy={busy}
              disabled={!!enableProblem}
              why={enableProblem ?? undefined}
              onClick={toggle}
            />
            <button
              type="button"
              className="btn primary sm"
              disabled={busy || nothingToSend || !!nameProblem}
              onClick={save}
            >
              <Save size={13} /> {busy ? "Writing…" : "Save advert"}
            </button>
            {dirty ? (
              <button type="button" className="btn ghost sm" disabled={busy} onClick={discard}>
                Discard
              </button>
            ) : null}
            {file.enabled ? (
              <SendNow
                protocol="meshcore"
                disabled={monitor || !armed?.enabled}
                why={monitor ? "a monitor run never transmits" : "not armed in this run"}
                reload={reload}
              />
            ) : null}
          </div>
          <div className="chips">
            <IntervalRow
              bounds={boundsOf(file)}
              fileInterval={file.interval_s}
              running={armed?.interval_s ?? null}
              table="[mc_advertise]"
              busy={busy}
              onWrite={(s) =>
                void run(() => postAdvertWrite({ action: "set", interval_s: s }))
              }
            />
          </div>
        </>
      )}
      {outcome ? <WriteOutcome {...outcome} /> : null}
    </section>
  );
}

/** `[nodeinfo]`: the signed Meshtastic `User` broadcast — the name and role
 * peers see in a node list. */
function NodeInfoCard({ eff, reload }: { eff: Effective; reload: () => void }) {
  const file = eff.nodeinfo_file ?? eff.nodeinfo;
  const armed = eff.nodeinfo;
  const noFile = eff.nodeinfo_file === null && armed != null;
  const slots = eff.slots.filter((s) => s.protocol === "meshtastic");
  const defaultSlot = slots[0]?.name ?? null;
  const monitor = eff.monitor_only;
  const { busy, outcome, run } = useCardWrite(reload);

  const seed = useMemo(
    () => ({
      longName: file?.long_name ?? "",
      shortName: file?.short_name ?? "",
      slot: file?.slot ?? defaultSlot ?? "",
      key: file?.key ?? "",
    }),
    [file?.long_name, file?.short_name, file?.slot, file?.key, defaultSlot],
  );
  const { draft, set, base, dirty, adopt, discard } = useDraft(seed);

  const longMoved = draft.longName.trim() !== base.longName.trim();
  const shortMoved = draft.shortName.trim() !== base.shortName.trim();
  const slotMoved = draft.slot !== base.slot;
  const keyMoved = draft.key.trim() !== base.key.trim();
  const nameProblem =
    (longMoved ? longNameProblem(draft.longName) : null) ??
    (shortMoved ? shortNameProblem(draft.shortName) : null);
  const nothingToSend = !longMoved && !shortMoved && !slotMoved && !keyMoved;

  const save = () => {
    const body: NodeInfoWrite = {
      action: "set",
      ...(longMoved ? { long_name: draft.longName.trim() } : {}),
      ...(shortMoved ? { short_name: draft.shortName.trim() } : {}),
      ...(slotMoved ? { slot: draft.slot } : {}),
      ...(keyMoved ? { key: draft.key.trim() } : {}),
    };
    void run(async () => {
      const res = await postNodeInfoWrite(body);
      adopt(draft);
      return res;
    });
  };

  const toggle = () =>
    void run(() =>
      postNodeInfoWrite(file?.enabled ? { action: "disable" } : { action: "enable" }),
    );

  const drift: ReactNode[] = [];
  if (file && armed && file !== armed) {
    if (file.enabled !== armed.enabled) {
      drift.push(
        <>
          File says {file.enabled ? "on" : "off"} — this run is{" "}
          {armed.enabled ? "on" : "off"} until restart.
        </>,
      );
    }
    if (
      file.long_name !== armed.long_name ||
      file.short_name !== armed.short_name
    ) {
      drift.push(
        <>
          File names <code>{file.long_name}</code>/<code>{file.short_name}</code> —
          this run airs <code>{armed.long_name}</code>/<code>{armed.short_name}</code>{" "}
          until restart.
        </>,
      );
    }
    const fileSlot = file.slot ?? defaultSlot;
    const runSlot = armed.slot ?? defaultSlot;
    if (fileSlot !== runSlot) {
      drift.push(
        <>
          File names slot <code>{fileSlot ?? "none"}</code>; this run leaves on{" "}
          <b>{runSlot ?? "none"}</b> until restart.
        </>,
      );
    }
    if ((file.key ?? "") !== (armed.key ?? "")) {
      drift.push(
        <>
          File key <code>{file.key ?? "none"}</code>; this run signs with{" "}
          <code>{armed.key ?? "none"}</code> until restart.
        </>,
      );
    }
  }

  const badge = !file ? (
    <span className="badge dim">not reported</span>
  ) : file.enabled ? (
    <span className="badge teal">on</span>
  ) : (
    <span className="badge dim">off</span>
  );

  return (
    <section className="card pad idp-card" aria-label="Meshtastic nodeinfo">
      <CardHead title="Meshtastic nodeinfo" table="[nodeinfo]" badge={badge} />
      {noFile ? (
        <p className="muted-note">No readable config file — showing this run's values.</p>
      ) : null}
      {file && file.slot == null && defaultSlot ? (
        <p className="muted-note">
          No slot named — showing the plan's first Meshtastic slot.
        </p>
      ) : null}
      <DriftNotes lines={drift} />
      {!file ? (
        <p className="muted-note">this daemon does not report this table.</p>
      ) : (
        <>
          <div className="idp-fields">
            <label className="field">
              Long name
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                maxLength={LONG_NAME_MAX * 4}
                placeholder="the name peers will see"
                value={draft.longName}
                onChange={(e) => set("longName", e.target.value)}
              />
              {file.name_from_device ? (
                <span className="muted-note">currently [device] name standing in.</span>
              ) : null}
            </label>
            <label className="field">
              Short name
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                maxLength={16}
                placeholder="RR"
                value={draft.shortName}
                onChange={(e) => set("shortName", e.target.value)}
              />
            </label>
            <SlotField
              options={slotOptions(slots, draft.slot, false)}
              value={draft.slot}
              busy={busy}
              onChange={(name) => set("slot", name)}
            />
            <label className="field">
              Key path
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                placeholder="~/.config/rustrepeater/mt-identity.key"
                value={draft.key}
                onChange={(e) => set("key", e.target.value)}
              />
            </label>
          </div>
          {nameProblem ? <p className="muted-note">{nameProblem}.</p> : null}
          {dirty && nothingToSend && !nameProblem ? (
            <p className="muted-note">Nothing to write — the file keeps its value.</p>
          ) : null}
          <div className="idp-actions">
            <ToggleButton enabled={!!file.enabled} busy={busy} onClick={toggle} />
            <button
              type="button"
              className="btn primary sm"
              disabled={busy || nothingToSend || !!nameProblem}
              onClick={save}
            >
              <Save size={13} /> {busy ? "Writing…" : "Save nodeinfo"}
            </button>
            {dirty ? (
              <button type="button" className="btn ghost sm" disabled={busy} onClick={discard}>
                Discard
              </button>
            ) : null}
            {file.enabled ? (
              <SendNow
                protocol="meshtastic"
                disabled={monitor || !armed?.enabled}
                why={monitor ? "a monitor run never transmits" : "not armed in this run"}
                reload={reload}
              />
            ) : null}
          </div>
          <div className="chips">
            <IntervalRow
              bounds={boundsOf(file)}
              fileInterval={file.interval_s}
              running={armed?.interval_s ?? null}
              table="[nodeinfo]"
              busy={busy}
              onWrite={(s) =>
                void run(() => postNodeInfoWrite({ action: "set", interval_s: s }))
              }
            />
          </div>
        </>
      )}
      {outcome ? <WriteOutcome {...outcome} /> : null}
    </section>
  );
}

/** `[position]`: the fixed coordinates this radio broadcasts. A host-side
 * repeater has no GPS — the pair is a config value, and the card says so. */
function FixedPositionCard({ eff, reload }: { eff: Effective; reload: () => void }) {
  const file = eff.position_file ?? eff.position;
  const armed = eff.position;
  const noFile = eff.position_file === null && armed != null;
  // The position rides any protocol's air, so its picker spans the whole plan.
  const slots = eff.slots;
  const defaultSlot = slots[0]?.name ?? null;
  const { busy, outcome, run } = useCardWrite(reload);

  const seed = useMemo(
    () => ({
      lat: file?.lat != null ? String(file.lat) : "",
      lon: file?.lon != null ? String(file.lon) : "",
      alt: file?.alt_m != null ? String(file.alt_m) : "",
      precision: file?.precision_bits != null ? String(file.precision_bits) : "",
      slot: file?.slot ?? defaultSlot ?? "",
    }),
    [file?.lat, file?.lon, file?.alt_m, file?.precision_bits, file?.slot, defaultSlot],
  );
  const { draft, set, base, dirty, adopt, discard } = useDraft(seed);

  const latT = draft.lat.trim();
  const lonT = draft.lon.trim();
  const altT = draft.alt.trim();
  const precT = draft.precision.trim();
  const latMoved = latT !== base.lat.trim();
  const lonMoved = lonT !== base.lon.trim();
  const altMoved = altT !== base.alt.trim();
  const precMoved = precT !== base.precision.trim();
  const slotMoved = draft.slot !== base.slot;
  const pairMoved = latMoved || lonMoved;

  const latN = Number(latT);
  const lonN = Number(lonT);
  const altN = Number(altT);
  const precN = Number(precT);

  // The pair travels together — the server refuses half of it — so a move of
  // either field is a move of both, and both must be there and in range.
  let problem: string | null = null;
  if (pairMoved) {
    if (latT === "" || lonT === "" || !Number.isFinite(latN) || !Number.isFinite(lonN)) {
      problem = "lat and lon go together — fill in both";
    } else if (Math.abs(latN) > 90 || Math.abs(lonN) > 180) {
      problem = "lat is −90..90 and lon is −180..180";
    } else if (latN === 0 && lonN === 0) {
      problem = "0,0 is refused — firmware's all-zero no position";
    }
  }
  if (!problem && altMoved && altT !== "" && !Number.isFinite(altN)) {
    problem = "altitude must be a number";
  }
  if (
    !problem &&
    precMoved &&
    precT !== "" &&
    (!Number.isFinite(precN) || !Number.isInteger(precN))
  ) {
    problem = "precision must be a whole number of bits";
  }

  const altWrites = altMoved && altT !== "" && Number.isFinite(altN);
  const precWrites = precMoved && precT !== "" && Number.isFinite(precN);
  const nothingToSend = !pairMoved && !altWrites && !precWrites && !slotMoved;

  const save = () => {
    const body: PositionWrite = {
      action: "set",
      ...(pairMoved ? { lat: latN, lon: lonN } : {}),
      ...(altWrites ? { alt_m: Math.round(altN) } : {}),
      ...(precWrites ? { precision_bits: Math.round(precN) } : {}),
      ...(slotMoved ? { slot: draft.slot } : {}),
    };
    void run(async () => {
      const res = await postPosition(body);
      adopt(draft);
      return res;
    });
  };

  const toggle = () =>
    void run(() => postPosition({ action: "set", enabled: !file?.enabled }));

  const drift: ReactNode[] = [];
  if (file && armed && file !== armed) {
    if (file.enabled !== armed.enabled) {
      drift.push(
        <>
          File says {file.enabled ? "on" : "off"} — this run is{" "}
          {armed.enabled ? "on" : "off"} until restart.
        </>,
      );
    }
    const fPair = file.lat != null && file.lon != null;
    const aPair = armed.lat != null && armed.lon != null;
    if (
      fPair !== aPair ||
      (fPair && aPair && (file.lat !== armed.lat || file.lon !== armed.lon))
    ) {
      drift.push(
        <>
          File position <code>{latLon(file.lat)},{latLon(file.lon)}</code> — this run
          airs <code>{latLon(armed.lat)},{latLon(armed.lon)}</code> until restart.
        </>,
      );
    }
    if ((file.alt_m ?? null) !== (armed.alt_m ?? null)) {
      drift.push(
        <>
          File altitude <code>{file.alt_m ?? "none"}</code> m — this run uses{" "}
          <code>{armed.alt_m ?? "none"}</code> m until restart.
        </>,
      );
    }
    if (file.precision_bits !== armed.precision_bits) {
      drift.push(
        <>
          File precision <code>{file.precision_bits}</code> bits — this run uses{" "}
          <code>{armed.precision_bits}</code> bits until restart.
        </>,
      );
    }
    const fileSlot = file.slot ?? defaultSlot;
    const runSlot = armed.slot ?? defaultSlot;
    if (fileSlot !== runSlot) {
      drift.push(
        <>
          File names slot <code>{fileSlot ?? "none"}</code>; this run leaves on{" "}
          <b>{runSlot ?? "none"}</b> until restart.
        </>,
      );
    }
  }

  const badge = !file ? (
    <span className="badge dim">not reported</span>
  ) : file.enabled ? (
    <span className="badge teal">on</span>
  ) : (
    <span className="badge dim">off</span>
  );
  // Firmware's stationary raise: the file's cadence is what was written, this
  // is what peers actually receive — said separately, never folded into the
  // picker's number.
  const raised = !!file && file.effective_interval_s !== file.interval_s;

  return (
    <section className="card pad idp-card" aria-label="Fixed position">
      <CardHead title="Fixed position" table="[position]" badge={badge} />
      {noFile ? (
        <p className="muted-note">No readable config file — showing this run's values.</p>
      ) : null}
      {file && file.slot == null && defaultSlot ? (
        <p className="muted-note">No slot named — showing the plan's first slot.</p>
      ) : null}
      <DriftNotes lines={drift} />
      {!file ? (
        <p className="muted-note">this daemon does not report this table.</p>
      ) : (
        <>
          <div className="idp-fields">
            <label className="field idp-half">
              Latitude
              <input
                className="input mono"
                type="text"
                inputMode="decimal"
                autoComplete="off"
                placeholder="37.7749"
                value={draft.lat}
                onChange={(e) => set("lat", e.target.value)}
              />
            </label>
            <label className="field idp-half">
              Longitude
              <input
                className="input mono"
                type="text"
                inputMode="decimal"
                autoComplete="off"
                placeholder="-122.4194"
                value={draft.lon}
                onChange={(e) => set("lon", e.target.value)}
              />
            </label>
            <label className="field idp-half">
              Altitude (m)
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                placeholder="100"
                value={draft.alt}
                onChange={(e) => set("alt", e.target.value)}
              />
            </label>
            <label className="field idp-half">
              Precision (bits)
              <input
                className="input mono"
                type="text"
                inputMode="numeric"
                autoComplete="off"
                value={draft.precision}
                onChange={(e) => set("precision", e.target.value)}
              />
            </label>
            <SlotField
              options={slotOptions(slots, draft.slot, true)}
              value={draft.slot}
              busy={busy}
              onChange={(name) => set("slot", name)}
            />
          </div>
          {problem ? <p className="muted-note">{problem}.</p> : null}
          {dirty && nothingToSend && !problem ? (
            <p className="muted-note">Nothing to write — the file keeps its value.</p>
          ) : null}
          <div className="idp-actions">
            <ToggleButton enabled={!!file.enabled} busy={busy} onClick={toggle} />
            <button
              type="button"
              className="btn primary sm"
              disabled={busy || nothingToSend || !!problem}
              onClick={save}
            >
              <Save size={13} /> {busy ? "Writing…" : "Save position"}
            </button>
            {dirty ? (
              <button type="button" className="btn ghost sm" disabled={busy} onClick={discard}>
                Discard
              </button>
            ) : null}
          </div>
          <div className="chips">
            <IntervalRow
              bounds={boundsOf(file)}
              fileInterval={file.interval_s}
              running={armed?.interval_s ?? null}
              floorS={file.interval_floor_s}
              table="[position]"
              busy={busy}
              onWrite={(s) =>
                void run(() => postPosition({ action: "set", interval_s: s }))
              }
            />
            {raised ? (
              <span
                className="chip"
                title="a stationary node is raised to firmware's own dedup interval"
              >
                on air <b>{period(file.effective_interval_s)}</b>
              </span>
            ) : null}
          </div>
        </>
      )}
      {outcome ? <WriteOutcome {...outcome} /> : null}
    </section>
  );
}

/* ── the page ────────────────────────────────────────────────────────────── */

export function IdentitiesPage() {
  const credential = useAuth().version();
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

  return (
    <>
      <PageTitle
        title="Identities"
        summary="The broadcasts that say who this radio is, and their slots."
        help={
          <p>
            Every write here moves the config file; the restart button arms it, and
            until then each card names what this run airs.
          </p>
        }
      />
      <div className="idp-grid">
        <AdvertCard eff={eff} reload={refresh} />
        <NodeInfoCard eff={eff} reload={refresh} />
        <FixedPositionCard eff={eff} reload={refresh} />
      </div>
    </>
  );
}
