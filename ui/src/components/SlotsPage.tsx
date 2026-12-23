import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Plus, Trash2, RefreshCw, ShieldCheck, Save, AlertTriangle, CheckCircle2,
  AlertCircle, Eraser, FileWarning, ChevronUp, ChevronDown,
} from "lucide-react";
import {
  ApiError, getSlots, postSlots, getPresets,
  type SlotDraft, type SlotView, type SlotsData, type SlotsPreview, type SlotsErrorBody,
  type PresetsData, type RadioPreset, type RadioRegion, type Starter, type IdentityOption,
  type IdentityEntityWriteResult,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { waitForDaemon } from "../hooks/useDaemonRestart";
import { CreateIdentityDialog } from "./CreateIdentityDialog";
import { PageTitle } from "./PageTitle";
import { freqMHz } from "../format";
import { writeOutcome, WriteOutcome } from "./WriteOutcome";
import "../styles/slots.css";

/** The draft lives in localStorage between visits — a page reload must never
 * throw away an in-progress slot plan. Cleared after a successful apply, when
 * the file on disk is the draft. */
const DRAFT_KEY = "rustrepeater.slots";

/** The picker's sentinel for "Create new identity…": not an entity id, so it
 * can never collide with one the daemon serves, and selecting it opens the
 * shared dialog instead of changing the draft. */
const CREATE_IDENTITY = "__create__";

const DEFAULT_SLOT: SlotDraft = {
  name: "slot-1",
  protocol: "meshtastic",
  freq_hz: 906_875_000,
  bw_khz: 250,
  sf: 11,
  cr: 5,
  /** `[]` is an explicit "this slot carries no identity" — the write path takes
   * ownership rather than falling back to a legacy table-owned assignment. */
  identities: [],
};

function loadStoredDrafts(): SlotDraft[] | null {
  try {
    const raw = window.localStorage.getItem(DRAFT_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed) || parsed.length === 0) return null;
    return parsed as SlotDraft[];
  } catch {
    return null;
  }
}

function persistDrafts(drafts: SlotDraft[]): void {
  try {
    window.localStorage.setItem(DRAFT_KEY, JSON.stringify(drafts));
  } catch { /* private mode; the draft still works for this visit */ }
}

function uniqueName(drafts: SlotDraft[], protocol = "slot"): string {
  const used = new Set(drafts.map((d) => d.name));
  for (let i = 1; ; i++) {
    const candidate = `${protocol}-${i}`;
    if (!used.has(candidate)) return candidate;
  }
}

/** Add one prefilled slot to a plan, renaming it when the name is taken so two
 * scans never stack under one name. */
function foldIn(drafts: SlotDraft[], seed: SlotDraft): SlotDraft[] {
  const used = new Set(drafts.map((d) => d.name));
  let name = seed.name;
  for (let i = 2; used.has(name); i++) name = `${seed.name}-${i}`;
  return [...drafts, { ...seed, name }];
}

/** Identities are a set, not a string: order carries no meaning and a toggle
 * that only moves one is not an edit the file should report. */
function sameIdentities(a: string[] | undefined, b: string[] | undefined): boolean {
  const x = a ?? [];
  const y = b ?? [];
  return x.length === y.length && x.every((v) => y.includes(v));
}

function sameDraft(a: SlotDraft, b: SlotDraft): boolean {
  const keys = ["name", "protocol", "freq_hz", "bw_khz", "sf", "cr", "preamble", "sync_word", "ldro", "dwell_ms", "radio", "duty_pct", "role"] as const;
  return keys.every((k) => (a[k] ?? null) === (b[k] ?? null)) && sameIdentities(a.identities, b.identities);
}

/** Take ownership of the server-resolved assignment on load: a legacy file's
 * inherited kinds (or declared entity ids) land in `draft.identities` so the
 * picker shows — and the write persists — exactly what the run is using. */
function seedIdentities(draft: SlotDraft, slots: SlotView[]): SlotDraft {
  if (draft.identities !== undefined) return draft;
  const view = slots.find((s) => s.name === draft.name);
  return { ...draft, identities: view ? view.identities : [] };
}

/** Heal a **stored** draft's carried identity against what the daemon offers
 * now (operator ask, 2026-12-20 night: the picker must be blank until a choice, and
 * a dead "no longer available" entry must not linger). A stored draft is this
 * browser's memory of an edit, and the file may have moved underneath it — an
 * identity removed, disabled or re-homed since the draft was stored. When the
 * carried id is no longer offered for this slot's airframe, fall back to what
 * the file carries for the same slot when that is offered, and to unassigned
 * otherwise. File drafts are the file itself and are never healed: a value
 * the file carries stays visible to the write that owns it. */
function healIdentity(
  draft: SlotDraft,
  fileDrafts: SlotDraft[],
  options: IdentityOption[],
): SlotDraft {
  const carried = draft.identities?.[0];
  if (!carried) return draft;
  const offers = (id: string) =>
    options.some((o) => o.value === id && o.protocol === draft.protocol);
  if (offers(carried)) return draft;
  const fromFile = fileDrafts.find((f) => f.name === draft.name)?.identities?.[0];
  return { ...draft, identities: fromFile && offers(fromFile) ? [fromFile] : [] };
}

/** The save body: every slot names the identity entities it carries. `[]` is
 * meaningful — it says this slot carries none — so it is not omitted. */
function outgoingDrafts(drafts: SlotDraft[]): SlotDraft[] {
  return drafts.map((d) => ({ ...d, identities: d.identities ?? [] }));
}

/** One server row as an editable draft, taking the resolved assignment with it
 * so a legacy file does not lose the binding the moment its plan is written. */
function fileDraft(s: SlotView): SlotDraft {
  return { ...s.draft, identities: s.draft.identities ?? s.identities };
}

function renderedDiffLines(diff: string): Array<{ text: string; kind: "add" | "del" | "hunk" | "meta" | "ctx" }> {
  if (!diff) return [];
  return diff
    .split("\n")
    .filter((l, i, arr) => !(i === arr.length - 1 && l === ""))
    .map((l) => {
      if (l.startsWith("@@") || l.startsWith("+++") || l.startsWith("---")) return { text: l, kind: "hunk" as const };
      if (l.startsWith("+")) return { text: l, kind: "add" as const };
      if (l.startsWith("-")) return { text: l, kind: "del" as const };
      return { text: l, kind: "ctx" as const };
    });
}

/** The keys a preset writes. Everything else on the slot — name, duty budget,
 * target radio — is deliberately left alone. The derived four (preamble, sync
 * word, LDRO, dwell) are CLEARED so they re-derive from the new protocol and
 * SF: a preset that kept the old slot's sync word would reintroduce the failure
 * AGENTS.md fact 30 records (a MeshCore slot on Meshtastic's sync word is deaf
 * in both directions and looks exactly like a quiet net), and a dwell tuned for
 * SF11/250 left on an SF7 slot — or the other way round — is blind. */
function presetPatch(p: RadioPreset): Partial<SlotDraft> {
  return {
    protocol: p.protocol,
    freq_hz: p.freq_hz,
    bw_khz: p.bw_khz,
    sf: p.sf,
    cr: p.cr,
    preamble: undefined,
    sync_word: undefined,
    ldro: undefined,
    dwell_ms: undefined,
  };
}

/** Which preset a slot currently matches, exactly. A slot the operator has
 * nudged by one key reads "Custom", which is the truth, rather than silently
 * claiming a preset it no longer describes. */
function presetsFor(presets: PresetsData): RadioPreset[] {
  return [...presets.meshtastic, ...presets.meshcore];
}

function presetMatch(presets: PresetsData | null, d: SlotDraft): RadioPreset | null {
  if (!presets) return null;
  return (
    presetsFor(presets).find(
      (p) =>
        p.protocol === d.protocol &&
        p.freq_hz === d.freq_hz &&
        p.bw_khz === d.bw_khz &&
        p.sf === d.sf &&
        p.cr === d.cr,
    ) ?? null
  );
}

/** The region menu, flattened. The two tables use different code spaces — `US`
 * is a firmware region code, `US/CA` a MeshCore region name — so a filter key
 * carries the airframe alongside the code, and a MeshCore region can never match
 * a Meshtastic row. */
function regionMenu(presets: PresetsData): { key: string; proto: string; region: RadioRegion }[] {
  return (["meshtastic", "meshcore"] as const).flatMap((proto) =>
    (presets.regions?.[proto] ?? []).map((region) => ({
      key: `${proto}:${region.code}`,
      proto,
      region,
    })),
  );
}

/** The presets one filter shows. `"all"` is every row, which is what a slot that
 * matches no preset opens on: narrowing the list around a slot that belongs to
 * no region would be inventing a region for it. */
function filterByRegion(presets: PresetsData, key: string): RadioPreset[] {
  if (key === "all") return presetsFor(presets);
  const [proto, ...rest] = key.split(":");
  const code = rest.join(":");
  return presetsFor(presets).filter((p) => p.protocol === proto && p.region === code);
}

/** The filter a slot opens with: the region of the preset it already matches, so
 * editing a 906.875 MHz slot shows the US menu the way the official clients show
 * the region a node is configured for. */
function regionOfMatch(presets: PresetsData | null, d: SlotDraft): string {
  const m = presetMatch(presets, d);
  return m ? `${m.protocol}:${m.region}` : "all";
}

/** The selected region in one line. For a Meshtastic region that is the legal
 * envelope firmware publishes for it — the band, the duty cycle and the power
 * limit, which is why an EU net moves up the SFs instead of to another channel.
 * For MeshCore it is the absence of one, said rather than left as a blank. */
function regionLine(proto: string, r: RadioRegion): string {
  if (proto !== "meshtastic") {
    return `${r.label} · MeshCore does not publish band or duty-cycle limits`;
  }
  const duty =
    r.duty_percent === undefined
      ? ""
      : r.duty_percent >= 100
        ? " · no duty-cycle limit"
        : ` · ${r.duty_percent}% duty cycle`;
  const power = r.power_dbm === undefined ? "" : ` · ${r.power_dbm} dBm maximum`;
  return `${r.label} · ${r.count} presets${duty}${power}`;
}

export function SlotsPage() {
  const credential = useAuth().version();

  const [data, setData] = useState<SlotsData | null>(null);
  const [presets, setPresets] = useState<PresetsData | null>(null);
  const [loadError, setLoadError] = useState<Error | null>(null);
  const [drafts, setDrafts] = useState<SlotDraft[]>([]);
  const [fileDrafts, setFileDrafts] = useState<SlotDraft[]>([]);
  const [draftOrigin, setDraftOrigin] = useState<"storage" | "file" | "loading">("loading");
  const [preview, setPreview] = useState<SlotsPreview | null>(null);
  const [refused, setRefused] = useState<{ message: string; detail: SlotsErrorBody | null } | null>(null);
  /** The apply's answer: title, one clause, the paths as chips. The restart
   * control is *part of the answer*, so it is the box's child, not a sibling —
   * `writeOutcome` offers it only when the daemon did not park its own reload
   * for this write. `landed` is the wait's end: the daemon answered again after
   * a reload this write parked (or after the button's restart did), which is the
   * only moment the page may say the plan is live. */
  const [applyMsg, setApplyMsg] = useState<SlotsPreview | null>(null);
  const [applyErr, setApplyErr] = useState<string | null>(null);
  const [landed, setLanded] = useState(false);
  const [busy, setBusy] = useState<"preview" | "apply" | null>(null);

  const invalidate = useCallback(() => {
    setPreview(null);
    setRefused(null);
    // The apply's answer dies with the draft it described — box, refusal and the
    // wait's end together, so an edit never leaves a stale confirmation on screen.
    setApplyMsg(null);
    setApplyErr(null);
    setLanded(false);
  }, []);

  const refresh = useCallback(async () => {
    try {
      const d = await getSlots();
      setData(d);
      setLoadError(null);
      return d;
    } catch (e) {
      setLoadError(e as Error);
      return null;
    }
  }, [credential]);

  useEffect(() => {
    let alive = true;
    void (async () => {
      const d = await refresh();
      if (!alive || !d) return;
      // The daemon resolves a legacy file's inherited assignment into
      // `SlotView.identities` while its draft omits the key. Seeding the draft
      // from that value is what lets the picker show — and the write own — the
      // assignment this run is actually using.
      const fromFile = d.slots.map(fileDraft);
      setFileDrafts(fromFile);
      // "Use in a slot" on /scan leaves a draft here; it is added to the plan,
      // not swapped in for it.
      let seeded: SlotDraft[] | null = null;
      try {
        const raw = window.localStorage.getItem("rustrepeater.slots.prefill");
        if (raw) {
          window.localStorage.removeItem("rustrepeater.slots.prefill");
          const parsed: unknown = JSON.parse(raw);
          if (Array.isArray(parsed) && parsed.length > 0) seeded = parsed as SlotDraft[];
        }
      } catch {
        // A malformed prefill is the browser's own paste, not a fault worth a
        // page: the file's rows answer instead.
      }
      const stored = loadStoredDrafts();
      const seed = (draft: SlotDraft) => healIdentity(seedIdentities(draft, d.slots), fromFile, d.identity_options ?? []);
      let next = stored && stored.length > 0 ? stored.map(seed) : fromFile;
      if (seeded && seeded.length > 0) {
        for (const s of seeded) next = foldIn(next, seed(s));
        persistDrafts(next);
        setDrafts(next);
        setDraftOrigin("storage");
      } else if (stored && stored.length > 0) {
        setDrafts(next);
        setDraftOrigin("storage");
      } else {
        setDrafts(next);
        setDraftOrigin("file");
      }
    })();
    // The preset menu is optional: a daemon that predates the endpoint answers
    // 404, and the slot editor is fully usable without it, so a failure here
    // hides the picker instead of alarming the operator.
    void getPresets()
      .then((p) => { if (alive) setPresets(p); })
      .catch(() => { if (alive) setPresets(null); });
    return () => { alive = false; };
  }, [refresh, credential]);

  const updateSlot = useCallback((i: number, patch: Partial<SlotDraft>) => {
    setDrafts((prev) => {
      const next = prev.map((d, j) => (j === i ? { ...d, ...patch } : d));
      persistDrafts(next);
      return next;
    });
    setDraftOrigin("storage");
    invalidate();
  }, [invalidate]);

  /** A slot carries ONE identity entity (2026-12-14, the operator's decision):
   * picking replaces the whole assignment — `""` clears it — and the pick moves
   * the entity off any other slot that carried it, the uniqueness the draft
   * check and `Config::validate` enforce. A draft holding more than one (an old
   * file, or a daemon older than the rule) collapses to the pick. */
  const pickIdentity = useCallback((i: number, value: string) => {
    setDrafts((prev) => {
      const next = prev.map((d, j) => {
        if (j === i) return { ...d, identities: value ? [value] : [] };
        const list = d.identities ?? [];
        return value && list.includes(value)
          ? { ...d, identities: list.filter((v) => v !== value) }
          : d;
      });
      persistDrafts(next);
      return next;
    });
    setDraftOrigin("storage");
    invalidate();
  }, [invalidate]);

  /** The picker's "Create new identity…": the shared dialog, locked to this
   * slot's airframe. The generate write is a config write, so it parks the
   * daemon's own reload — the new row only exists in the picker once the run is
   * back — so wait for it, re-read the plan, then assign the row to the draft.
   * The assignment is a draft edit like any other: Apply is still the
   * operator's. */
  const [createFor, setCreateFor] = useState<number | null>(null);
  const [idMsg, setIdMsg] = useState<IdentityEntityWriteResult | null>(null);

  const onIdentityCreated = useCallback(
    async (slotIndex: number, res: IdentityEntityWriteResult) => {
      setCreateFor(null);
      setIdMsg(res);
      const id = res.entity?.id ?? null;
      if (!id) return;
      if (res.restarting) {
        const up = await waitForDaemon();
        if (!up) return;
      }
      await refresh();
      pickIdentity(slotIndex, id);
    },
    [refresh, pickIdentity],
  );

  /** The generate box's reload proof: the daemon answered again on the file it
   * just wrote, so the picker re-reads it. */
  const onIdApplied = useCallback(() => {
    void refresh();
  }, [refresh]);

  /** One click on a starting plan replaces the drafts with that plan's slots.
   * It is a *draft* change, not a write: the operator still sees the diff and
   * presses Apply, which is the one place a file is touched. */
  const startFrom = useCallback((starter: Starter) => {
    // `slots` came from the daemon resolved for *this file*, so it already
    // includes whatever airframe the file requires. The drafts are exactly those
    // slots — never a mix of the button and the file.
    const next = starter.slots.map((d) => ({ ...d, identities: d.identities ?? [] }));
    if (next.length === 0) return;
    setDrafts(next);
    persistDrafts(next);
    setDraftOrigin("storage");
    invalidate();
  }, [invalidate]);

  const addSlot = useCallback(() => {
    setDrafts((prev) => {
      const next = [...prev, { ...DEFAULT_SLOT, name: uniqueName(prev) }];
      persistDrafts(next);
      return next;
    });
    setDraftOrigin("storage");
    invalidate();
  }, [invalidate]);

  const removeSlot = useCallback((i: number) => {
    setDrafts((prev) => {
      if (prev.length <= 1) return prev;
      const next = prev.filter((_, j) => j !== i);
      persistDrafts(next);
      return next;
    });
    setDraftOrigin("storage");
    invalidate();
  }, [invalidate]);

  /** Order is not cosmetic here: slot 0 becomes the file's `[slot]` table — the
   * one the derived single-radio plan and `rmesh` treat as primary — and the
   * scan visits slots in plan order. So moving a slot is how you switch the
   * primary slot; there is deliberately no separate "make primary" toggle that
   * would have to reorder behind the operator's back. */
  const moveSlot = useCallback((i: number, delta: number) => {
    setDrafts((prev) => {
      const j = i + delta;
      if (i < 0 || j < 0 || j >= prev.length) return prev;
      const next = [...prev];
      const [moved] = next.splice(i, 1);
      next.splice(j, 0, moved);
      persistDrafts(next);
      return next;
    });
    setDraftOrigin("storage");
    invalidate();
  }, [invalidate]);

  const reloadFromFile = useCallback(() => {
    void (async () => {
      const d = await refresh();
      if (!d) return;
      const next = d.slots.map(fileDraft);
      setFileDrafts(next);
      setDrafts(next);
      setDraftOrigin("file");
      try { window.localStorage.removeItem(DRAFT_KEY); } catch { /* ignore */ }
      invalidate();
    })();
  }, [refresh, invalidate]);

  const discardDraft = useCallback(() => {
    // The same thing as reload: the file is the untouched source of truth.
    reloadFromFile();
  }, [reloadFromFile]);

  const rewritable = data?.rewritable === true;
  const matchesRunning = data?.matches_running ?? null;
  const isFabric = data?.is_fabric === true;
  const radios = data?.radios ?? [];
  // The role picker's rows and the fallback a slot that names none takes, both
  // from the same summary /api/config answers: the page must not keep its own
  // list of what a role means, or it could offer a role the daemon refuses.
  const roleChoices = data?.effective?.role_choices ?? [];
  const planRole = data?.effective?.role ?? null;
  // The plan-wide MeshCore switch the per-slot select falls back to, so its
  // "default" option can name what it means on this file (operator ask,
  // 2026-12-20: the relay switch belongs to the slot, not the table). The
  // table's key is three-state: absent (`null`) means relaying is **on by
  // default**, so only an explicit `false` makes the inherited state off.
  const mcRelayEnabled = data?.effective?.mc_relay?.enabled;
  const mcRelayDefault = mcRelayEnabled === true || mcRelayEnabled === null;
  const isPendingRestart = matchesRunning === false;

  const fileSnapshotCurrent = useMemo(() => {
    return drafts.length === fileDrafts.length && drafts.every((d, i) => sameDraft(d, fileDrafts[i]));
  }, [drafts, fileDrafts]);

  // The server-driven identity menu, offered per slot by protocol. The page
  // never keeps its own list: the daemon's validator is what decides which
  // identities exist and which airframe each rides.
  const identityOptions = data?.identity_options ?? [];

  const runPreview = useCallback(async () => {
    setBusy("preview");
    setRefused(null);
    setApplyMsg(null);
    setApplyErr(null);
    setLanded(false);
    try {
      // Preview is `dry_run`: the daemon validates the candidate exactly as a
      // write would — so the refusal here is the refusal Apply would give — but
      // the file, the `.bak` and the run are untouched. Before this flag, the
      // Preview button POSTed the write route and wrote the file, which made the
      // page's own "nothing is written until Apply" a lie.
      const res = await postSlots(outgoingDrafts(drafts), null, true);
      setPreview(res);
    } catch (e) {
      if (e instanceof ApiError) {
        setPreview(null);
        setRefused({ message: e.message, detail: (e.detail ?? null) as SlotsErrorBody | null });
      } else {
        setPreview(null);
        setRefused({ message: (e as Error).message, detail: null });
      }
    } finally {
      setBusy(null);
    }
  }, [drafts, credential]);

  const runApply = useCallback(async () => {
    // Apply no longer demands a Preview: the route validates the plan and refuses
    // what it cannot run, so Preview is an optional look, not a gate that hides
    // Save behind one more click. That one missing click is why a first-time
    // operator saw a dead button under every starter.
    if (drafts.length === 0) return;
    setBusy("apply");
    setApplyMsg(null);
    setApplyErr(null);
    setLanded(false);
    try {
      // `POST /api/config/slots` is the write **and the apply**: it splices the
      // slot region, and when the bytes moved it also parks the daemon's own
      // cooperative reload, so the plan is on the air a moment later without a
      // second button. The answer's `restarting` is what the box waits on; it is
      // false only for a no-op, a staged write, or a `[[radios]]` fabric, and
      // those are exactly the cases `writeOutcome` then offers a restart for.
      const res = await postSlots(outgoingDrafts(drafts));
      setApplyMsg(res);
      // The file now holds the draft: drop the stored copy and re-read the plan.
      try { window.localStorage.removeItem(DRAFT_KEY); } catch { /* ignore */ }
      setPreview(null);
      setRefused(null);
      setDraftOrigin("file");
      const d = await refresh();
      if (d) setFileDrafts(d.slots.map(fileDraft));
    } catch (e) {
      setApplyMsg(null);
      setApplyErr(e instanceof ApiError ? e.message : (e as Error).message);
    } finally {
      setBusy(null);
    }
  }, [drafts, preview, credential, refresh]);

  /** The reload's second half: the daemon answered again, so the plan it just
   * loaded is the one on screen. Fires for a write that reloaded itself and for
   * the box's own restart button — one callback for both, because the proof is
   * the same. The draft is never touched here: the apply already dropped it, and
   * an edit made since must survive a restart that arms only the file. */
  const onApplied = useCallback(() => {
    setLanded(true);
    void refresh();
  }, [refresh]);

  // Derived views for the current drafts come from a fresh preview (or the
  // refusal, which carries the same data). The file's own view is shown only
  // while the drafts are unchanged — an edit never keeps stale numbers on
  // screen.
  const refusedSlots = refused?.detail?.slots ?? null;
  const diffLines = preview ? renderedDiffLines(preview.diff) : refused?.detail?.diff ? renderedDiffLines(refused.detail.diff) : [];
  const showDiff = preview ? preview.changed && diffLines.length > 0 : false;

  // Apply is live whenever there is a draft to write and the run can write a file.
  // The daemon refuses an invalid plan with its own words, so the button no
  // longer needs Preview to unlock — that gate is the reported bug.
  const applyEnabled = !busy && rewritable && drafts.length > 0;

  if (loadError && !data) {
    return (
      <div className="card pad">
        <div className="empty">
          <div className="big">⚠</div>
          <p>Could not read the slot plan.</p>
          <p className="n">{loadError.message}</p>
          <button type="button" className="btn" style={{ marginTop: 12 }} onClick={() => void refresh()}>
            <RefreshCw size={14} /> Retry
          </button>
        </div>
      </div>
    );
  }

  if (!data && !drafts.length) {
    return <div className="card pad"><div className="empty">Loading the slot plan…</div></div>;
  }

  const fabric = isFabric;

  return (
    <>
      <PageTitle
        title="Slots"
        summary="Edit the radio scan plan."
        help="Preview checks without saving; Apply saves and applies the slot plan, rewriting only the slot section."
      >
        <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
          {fabric ? <span className="badge violet">multi-radio</span> : null}
          {isPendingRestart ? <span className="badge amber">restart to apply</span> : null}
          {matchesRunning === true && !isPendingRestart ? <span className="badge dim">file matches running configuration</span> : null}
        </div>
      </PageTitle>

      {data?.note ? (
        <div className="notice warn">
          <FileWarning size={16} />
          <span>{data.note}</span>
        </div>
      ) : null}

      {draftOrigin === "storage" && !fileSnapshotCurrent ? (
        <div className="notice">
          <CheckCircle2 size={16} />
          <span>
            Unsaved changes in this browser — not applied.{" "}
            <button type="button" className="btn ghost sm" style={{ padding: "2px 8px", verticalAlign: "middle" }} onClick={discardDraft}>
              <Eraser size={12} /> Discard unsaved changes
            </button>
          </span>
        </div>
      ) : null}

      {(data?.starters?.length ?? 0) > 0 ? (
        // "Start from" is the first-run path: pick a shape, look at the diff,
        // press Apply. Buttons come from the daemon resolved for THIS file, with
        // what it kept (an airframe the file needs) stated on the button.
        <section className="starters" aria-label="start from a common plan">
          <div className="section-title"><h2>Start from</h2><span className="rule" /></div>
          <p className="n" style={{ marginTop: 4 }}>
            One click fills the slots below.
          </p>
          <div className="starter-row">
            {data!.starters!.map((st) => (
              <button
                key={st.id}
                type="button"
                className="btn starter"
                onClick={() => startFrom(st)}
                title={st.note}
              >
                <b>{st.label}</b>
                <span className="n">
                  {st.slots.length} {st.slots.length === 1 ? "slot" : "slots"}
                  {st.added?.length ? ` · keeps ${st.added.length} additional slot${st.added.length === 1 ? "" : "s"}` : ""}
                </span>
              </button>
            ))}
          </div>
          {data!.starters!.some((st) => st.added?.length) ? (
            <p className="n" style={{ marginTop: 6 }}>These plans keep the protocols your setup needs.</p>
          ) : null}
          {data!.starter_notes?.length ? (
            <p className="n" style={{ marginTop: 4 }}>{data!.starter_notes.join(" ")}</p>
          ) : null}
        </section>
      ) : null}

      {radios.length > 0 ? (
        <div className="chips" aria-label="radios in this config">
          {radios
            // A nameless config's derived radio is "a" — a 1-char word is noise,
            // the same rule the Overview subtitle uses.
            .filter((r) => r.name.trim().length > 2)
            .map((r) => (
              <span key={r.name} className="chip"><b>{r.name}</b>{r.primary ? " · primary" : ""}</span>
            ))}
          <span className="chip"><b>{drafts.length}</b> slot{drafts.length === 1 ? "" : "s"}</span>
          {presets ? (
            // The legend for the picker's only marker: state is never carried by
            // colour alone, and a preset list mixing measured and cited numbers
            // without saying which is which is how a wrong frequency gets trusted.
            <span className="chip">presets · <b>{presetsFor(presets).length}</b> in <b>{regionMenu(presets).length}</b> regions · “heard here” means received by this radio</span>
          ) : null}
          {data ? <span className="chip">scan cycle <b>{data.cycle_ms}</b> ms · <b>{data.frame_bytes}</b>-byte frame</span> : null}
        </div>
      ) : null}

      <section aria-label="slots" style={{ display: "flex", flexDirection: "column", gap: 16 }}>
        {drafts.map((draft, i) => (
          <SlotCard
            key={String(i)}
            index={i}
            total={drafts.length}
            draft={draft}
            primary={i === 0}
            fileSlot={fileSnapshotCurrent ? data?.slots[i] ?? null : null}
            radios={radios}
            fabric={fabric}
            canRemove={drafts.length > 1}
            presets={presets}
            roleChoices={roleChoices}
            planRole={planRole}
            mcRelayDefault={mcRelayDefault}
            identityOptions={identityOptions}
            onChange={(patch) => updateSlot(i, patch)}
            onPickIdentity={(value) => pickIdentity(i, value)}
            onCreateIdentity={() => setCreateFor(i)}
            onRemove={() => removeSlot(i)}
            onMove={(delta) => moveSlot(i, delta)}
          />
        ))}
      </section>

      <button type="button" className="add-slot" onClick={addSlot}>
        <Plus size={15} /> Add slot
      </button>

      {/* ── Preview ─────────────────────────────────────────────────── */}
      {preview && preview.changed ? (
        <section className="card pad" aria-label="proposed change">
          <div className="section-title"><h2>Proposed change</h2><span className="rule" /></div>
          {preview.warnings && preview.warnings.length > 0 ? (
            <div className="notice warn" style={{ marginTop: 10 }}>
              <AlertTriangle size={16} />
              <span>
                <b>{preview.warnings.length} warning{preview.warnings.length === 1 ? "" : "s"}</b>
                <ul style={{ margin: "4px 0 0", paddingLeft: 18 }}>
                  {preview.warnings.map((w, k) => <li key={k}>{w}</li>)}
                </ul>
              </span>
            </div>
          ) : null}
          {showDiff ? (
            <Diff lines={diffLines} />
          ) : null}
          <PerSlotDerived slots={preview.slots} />
          {preview.note ? <p className="n" style={{ marginTop: 10 }}>{preview.note}</p> : null}
        </section>
      ) : preview && !preview.changed ? (
        <section className="card pad" aria-label="preview result">
          <div className="section-title"><h2>No changes to apply</h2><span className="rule" /></div>
          <p className="n" style={{ marginTop: 8 }}>{preview.note}</p>
          <PerSlotDerived slots={preview.slots} />
        </section>
      ) : refused ? (
        <section className="card pad" aria-label="refused plan">
          <div className="section-title"><h2>Refused</h2><span className="rule" /></div>
          <div className="notice err" style={{ marginTop: 10 }}>
            <AlertCircle size={16} />
            <span><b>The plan is not valid.</b> {refused.message}</span>
          </div>
          {refused.detail?.diff ? <Diff lines={diffLines} /> : null}
          {refusedSlots ? <PerSlotDerived slots={refusedSlots} /> : null}
        </section>
      ) : (
        <section className="card pad" aria-label="preview hint">
          <div className="empty">
            <div className="big">◉</div>
            <p>Pick a starting plan above, or edit a slot, then press <b>Apply</b>.</p>
          </div>
        </section>
      )}

      {idMsg ? (
        // The generate write's own box: the identity row is a config write like
        // any other, so it ends in the shared confirmation — and while the
        // daemon reloads for it, `Applying…` → `Live` is the wait.
        <WriteOutcome
          {...writeOutcome(idMsg, onIdApplied, { className: "slot-outcome" })}
        />
      ) : null}

      {applyErr ? (
        <WriteOutcome kind="err" title="Apply refused" line={applyErr} className="slot-outcome" />
      ) : applyMsg ? (
        // The box is the shared one, so /slots cannot word this write differently
        // from the other six: `Config updated` / `No changes`, the daemon's note,
        // the paths as chips, and a `Restart daemon` **only** when the daemon did
        // not park a reload for this write — a no-op, a staged write, or a
        // `[[radios]]` fabric, which is the one run that refuses to re-exec a
        // process serving every radio. While its own reload is in flight the box
        // waits (`Applying…` → `Live`) instead of offering a second restart.
        <WriteOutcome
          {...writeOutcome(
            applyMsg,
            onApplied,
            landed
              ? { title: "Plan applied", line: "running the saved configuration", className: "slot-outcome" }
              : { className: "slot-outcome" },
          )}
        />
      ) : null}

      <div className="sticky-bar">
        <div className="sticky-status">
          {applyErr ? (
            "Apply refused"
          ) : applyMsg ? (
            landed ? "applied — running the saved configuration"
            : applyMsg.restarting ? "applying the plan…"
            : applyMsg.changed === false
              ? "the saved configuration already holds this plan"
              : applyMsg.restart_required
                ? "saved — restart to apply"
                : "saved — the run already holds it"
          ) : preview ? (
            preview.changed ? "changes differ — review the diff" : "no changes to apply"
          ) : refused ? (
            "fix the plan — validation failed"
          ) : fileSnapshotCurrent ? (
            "matches the saved configuration"
          ) : (
            "unsaved changes — preview the changes"
          )}
        </div>
        <span style={{ fontSize: 11, color: "var(--dim)", alignSelf: "center", whiteSpace: "nowrap" }}>
          Preview checks; Apply saves and applies the slot plan.
        </span>
        <button type="button" className="btn ghost sm" onClick={reloadFromFile} title="discard unsaved changes and reload the saved configuration">
          <RefreshCw size={13} /> Reload
        </button>
        <button type="button" className="btn" onClick={() => void runPreview()} disabled={!rewritable || busy !== null}>
          <ShieldCheck size={14} /> {busy === "preview" ? "Previewing…" : "Preview changes"}
        </button>
        <button type="button" className="btn primary" onClick={() => void runApply()} disabled={!applyEnabled} title={rewritable ? "save and apply the scan plan" : "this run has no configuration file, so there is nothing to save"}>
          <Save size={14} /> {busy === "apply" ? "Applying…" : "Apply"}
        </button>
      </div>

      {createFor !== null ? (
        // The shared create-identity dialog, locked to the slot's airframe: the
        // identity a slot carries must ride the slot's protocol.
        <CreateIdentityDialog
          lockedKind={drafts[createFor]?.protocol === "meshcore" ? "mc_advertise" : "nodeinfo"}
          onCreated={(res) => void onIdentityCreated(createFor, res)}
          onClose={() => setCreateFor(null)}
        />
      ) : null}

    </>
  );
}

/* ── per-slot card ──────────────────────────────────────────────────────── */

function SlotCard({
  index,
  total,
  draft,
  primary,
  fileSlot,
  radios,
  fabric,
  canRemove,
  presets,
  roleChoices,
  planRole,
  mcRelayDefault,
  identityOptions,
  onChange,
  onPickIdentity,
  onCreateIdentity,
  onRemove,
  onMove,
}: {
  index: number;
  total: number;
  draft: SlotDraft;
  primary: boolean;
  /** The same slot read back from the config on disk — the "as written" strip.
   * Null when that file is not what this run armed, because then it is not the
   * plan being edited. */
  fileSlot: SlotView | null;
  radios: { name: string; primary: boolean }[];
  fabric: boolean;
  canRemove: boolean;
  presets: PresetsData | null;
  roleChoices: { name: string; note: string }[];
  planRole: string | null;
  /** The plan-wide `[mc_relay] enabled`: what this slot inherits when its own
   * switch is absent. */
  mcRelayDefault: boolean;
  /** The server-driven identity kinds a slot may carry, each tagged with the
   * airframe that has to own it. */
  identityOptions: IdentityOption[];
  onChange: (patch: Partial<SlotDraft>) => void;
  /** Picks the ONE identity this slot carries (`""` = none); the page replaces
   * any previous value and removes the pick from any other slot. */
  onPickIdentity: (value: string) => void;
  /** The picker's "Create new identity…" entry: opens the shared dialog
   * locked to this slot's airframe. */
  onCreateIdentity: () => void;
  onRemove: () => void;
  onMove: (delta: number) => void;
}) {
  // The identity entities this slot carries, seeded from the server's resolved
  // list. A slot carries ONE (2026-12-14): more than one is a legacy or older-
  // daemon state, shown as a warning that the next pick collapses.
  const assigned = draft.identities ?? [];
  // Only this slot's airframe can carry these entities: a MeshCore slot offers
  // its adverts, a Meshtastic slot its nodeinfos (and the position). The list
  // itself comes from the daemon.
  const offered = identityOptions.filter((o) => o.protocol === draft.protocol);
  // The carried value this slot's airframe can actually offer right now. A
  // carried id it does not offer — a draft older than the file, or an entity
  // removed, disabled or re-homed under an open page — shows the prompt
  // instead of a dead entry: the draft keeps the value and the next pick
  // replaces it (stored drafts are healed on load, see `healIdentity`).
  const carried = assigned.length > 0 ? assigned[0] : "";
  const carriedOffered = carried !== "" && offered.some((o) => o.value === carried);
  const matched = presetMatch(presets, draft);
  // The region filter is per slot and starts on the region the slot's own preset
  // belongs to. It is view state, never a slot key: a filter written into the
  // draft would end up in the config file.
  const [pickedRegion, setPickedRegion] = useState<string | null>(null);
  const regionKey = pickedRegion ?? regionOfMatch(presets, draft);
  const visible = presets ? filterByRegion(presets, regionKey) : [];
  const regionPick =
    presets && regionKey !== "all"
      ? regionMenu(presets).find((r) => r.key === regionKey)
      : undefined;
  // A match outside the filter stays visible as the select's own label: the
  // operator's filter may not turn a preset the slot does match into "custom".
  const matchedVisible = !!matched && visible.some((p) => p.id === matched.id);
  // The caveat belongs to the airframe the slot is being edited as, not to
  // whichever table happens to be listed first: an operator on a MeshCore slot
  // needs to know MeshCore's SF is an owner setting, and Meshtastic's caveat
  // (a frequency is a band plus a name hash) is a different warning.
  const caveat = presets?.caveats?.[draft.protocol === "meshcore" ? "meshcore" : "meshtastic"];
  const setNum = (key: keyof SlotDraft, raw: string) => {
    if (raw === "") {
      const patch: Partial<SlotDraft> = { [key]: undefined } as Partial<SlotDraft>;
      onChange(patch);
      return;
    }
    const n = Number(raw);
    if (Number.isNaN(n)) return; // keep the raw field; the server refuses it, clearly
    onChange({ [key]: n } as Partial<SlotDraft>);
  };

  return (
    <div className="card pad slot-editor">
      <div className="slot-editor-head">
        <span className={`badge mono ${primary ? "teal" : "dim"}`} title={primary ? "primary slot — this is the file's [slot] table" : `slot ${index + 1} of the plan — written as a [[slots]] entry`}>
          {primary ? "primary slot" : `slot ${index + 1}`}
        </span>
        <span className="slot-order">
          <button
            type="button"
            className="btn ghost sm icon-only"
            onClick={() => onMove(-1)}
            disabled={index === 0}
            title={index === 0 ? "Already first — this is the primary slot" : "Move earlier in the scan plan"}
            aria-label={`Move slot ${draft.name || index + 1} earlier`}
          >
            <ChevronUp size={15} />
          </button>
          <button
            type="button"
            className="btn ghost sm icon-only"
            onClick={() => onMove(1)}
            disabled={index === total - 1}
            title={index === total - 1 ? "Already last in the scan plan" : "Move later in the scan plan"}
            aria-label={`Move slot ${draft.name || index + 1} later`}
          >
            <ChevronDown size={15} />
          </button>
        </span>
        {fabric && radios.length > 0 ? (
          <span className="slot-editor-radio" title={`assigned to ${draft.radio ?? radios.find((r) => r.primary)?.name ?? "primary"}`}>
            <span className="hist-label">radio</span> <b className="mono">{draft.radio ?? radios.find((r) => r.primary)?.name ?? "—"}</b>
          </span>
        ) : null}
        <span style={{ flex: 1 }} />
        <button
          type="button"
          className="btn ghost sm icon-only"
          onClick={onRemove}
          disabled={!canRemove}
          title={canRemove ? "Remove this slot" : "Keep at least one slot"}
          aria-label={`Remove slot ${draft.name || index + 1}`}
        >
          <Trash2 size={15} />
        </button>
      </div>

      <div className="slot-identities">
        <span className="hist-label">identity</span>
        {/* Always a select: the create entry is in it, so a slot with no
            offered identity still has a way to make one rather than a chip
            that dead-ends. */}
        <select
          className="input sm"
          value={carriedOffered ? carried : ""}
          onChange={(e) => {
            if (e.target.value === CREATE_IDENTITY) {
              onCreateIdentity();
              return;
            }
            onPickIdentity(e.target.value);
          }}
          title={`The identity assigned to this ${draft.protocol === "meshcore" ? "MeshCore" : "Meshtastic"} slot — choosing another replaces it`}
        >
          {/* The prompt, not a "none" value: the field stays blank until a
              choice is made (operator ask, 2026-12-20 night — a slot's
              identity is required in practice, and "none" read as a
              pre-selected answer). A carried id this airframe does not offer
              shows this prompt too; the draft keeps the value until the next
              pick replaces it. */}
          <option value="">Select identity…</option>
          {offered.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
          <option value={CREATE_IDENTITY}>Create identity…</option>
        </select>
        {assigned.length > 1 ? (
          <span
            className="badge amber"
            title="A slot has one assigned identity — choosing another replaces it"
          >
            {assigned.length} identities assigned: {assigned.join(", ")}
          </span>
        ) : null}
      </div>

      <div className="fgrid fgrid-2">
        <label className="field">
          Name
          <input
            className="input"
            type="text"
            value={draft.name}
            onChange={(e) => onChange({ name: e.target.value })}
            placeholder="longfast"
            autoComplete="off"
          />
        </label>
        <label className="field">
          Protocol
          <select
            className="input"
            value={draft.protocol}
            onChange={(e) => {
              const protocol = e.target.value;
              // A slot carries ONE identity: drop the carried one when the
              // new protocol cannot offer it — foreign or unknown alike,
              // because the picker shows the prompt for it and keeping a
              // value this slot could never carry would make the next Apply
              // a refusal about something the page already hid.
              const carriedNow = (draft.identities ?? [])[0];
              const offers =
                carriedNow !== undefined &&
                identityOptions.some((x) => x.value === carriedNow && x.protocol === protocol);
              onChange(carriedNow !== undefined && !offers ? { protocol, identities: [] } : { protocol });
            }}
          >
            <option value="meshtastic">Meshtastic</option>
            <option value="meshcore">MeshCore</option>
          </select>
        </label>
      </div>

      {presets ? (
        <div className="preset-row">
          <label className="field">
            Region
            <select
              className="input"
              value={regionKey}
              onChange={(e) => setPickedRegion(e.target.value)}
              title="Filter presets by region — Meshtastic regions come from firmware; MeshCore regions come from the community picker."
            >
              <option value="all">All regions — {presetsFor(presets).length} presets</option>
              {(["meshtastic", "meshcore"] as const).map((proto) => {
                const rows = regionMenu(presets).filter((r) => r.proto === proto);
                if (rows.length === 0) return null;
                return (
                  <optgroup key={proto} label={proto === "meshtastic" ? "Meshtastic" : "MeshCore"}>
                    {rows.map((r) => (
                      <option key={r.key} value={r.key}>
                        {r.region.label} · {r.region.count}
                        {r.region.verified ? " · heard here" : ""}
                      </option>
                    ))}
                  </optgroup>
                );
              })}
            </select>
          </label>
          <label className="field">
            Preset
            <select
              className="input"
              value={matched && matchedVisible ? matched.id : "custom"}
              onChange={(e) => {
                const hit = visible.find((p) => p.id === e.target.value);
                if (hit) onChange(presetPatch(hit));
              }}
              title="Sets frequency, bandwidth, spreading factor (SF), and coding rate (CR) only — preamble, sync word, LDRO, and RX dwell are derived."
            >
              <option value="custom">
                {matched
                  ? matchedVisible
                    ? matched.label
                    : `${matched.label} — outside the selected region`
                  : "Custom — no preset matches"}
              </option>
              {(["meshtastic", "meshcore"] as const).map((proto) => {
                const rows = visible.filter((p) => p.protocol === proto);
                if (rows.length === 0) return null;
                return (
                  <optgroup key={proto} label={proto === "meshtastic" ? "Meshtastic" : "MeshCore"}>
                    {rows.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.verified ? `${p.label} · heard here` : p.label}
                      </option>
                    ))}
                  </optgroup>
                );
              })}
            </select>
          </label>
          <div className="preset-side">
            {regionPick ? (
              <p className="preset-note">{regionLine(regionPick.proto, regionPick.region)}</p>
            ) : null}
            <p className="preset-note">
              {matched
                ? matched.verified
                  ? matched.note
                  : `${matched.note} This radio has not received this preset — these values are cited, not measured here.`
                : "Custom values. A preset sets frequency, bandwidth, spreading factor (SF), and coding rate (CR); the other radio settings are derived."}
            </p>
            {caveat ? (
              <details className="adv preset-caveat">
                <summary>What this menu leaves out</summary>
                <p className="preset-note">{caveat}</p>
              </details>
            ) : null}
          </div>
        </div>
      ) : null}

      <div className="fgrid fgrid-4">
        <label className="field">
          Frequency (Hz)
          <input
            className="input mono"
            type="number"
            min={1}
            step={1}
            value={draft.freq_hz || ""}
            onChange={(e) => setNum("freq_hz", e.target.value)}
            title={draft.freq_hz ? `= ${freqMHz(draft.freq_hz)} MHz` : "required"}
          />
        </label>
        <label className="field">
          Bandwidth (kHz)
          <input className="input mono" type="number" min={10} max={900} step={1} value={draft.bw_khz || ""} onChange={(e) => setNum("bw_khz", e.target.value)} />
        </label>
        <label className="field">
          Spreading factor (SF)
          <input className="input mono" type="number" min={5} max={12} step={1} value={draft.sf || ""} onChange={(e) => setNum("sf", e.target.value)} />
        </label>
        <label className="field">
          Coding rate (CR)
          <input className="input mono" type="number" min={5} max={8} step={1} value={draft.cr || ""} onChange={(e) => setNum("cr", e.target.value)} />
        </label>
      </div>

      {draft.protocol === "meshcore" ? (
        // The relay switch lives on the slot (operator ask, 2026-12-20): the
        // air it repeats on decides, not the plan-wide table. The menu is
        // on/off only (operator ask, 2026-12-20: "it should only be off or on")
        // — it shows the state this slot resolves to (its own key when it names
        // one, else the plan-wide default) and picking writes the key
        // explicitly. A draft never picked stays keyless in the file and keeps
        // inheriting; the file's tri-state itself stays hand-edit territory.
        <div className="fgrid fgrid-2" style={{ marginTop: 12 }}>
          <label className="field">
            MeshCore relay
            <select
              className="input"
              value={draft.relay === undefined ? (mcRelayDefault ? "on" : "off") : draft.relay ? "on" : "off"}
              onChange={(e) => onChange({ relay: e.target.value === "on" })}
              title="Frames heard on this air are forwarded. Picking writes this slot's relay key; until then the slot follows the plan-wide default."
            >
              <option value="on">on — forward what this slot hears</option>
              <option value="off">off — hear and count, never repeat</option>
            </select>
            <span className="muted-note">
              {draft.relay === undefined
                ? `Following the plan-wide switch (${mcRelayDefault ? "on" : "off"}) until you pick.`
                : draft.relay
                  ? "This slot forwards, whatever the plan-wide switch says."
                  : "This slot stays receive-only, whatever the plan-wide switch says."}
            </span>
          </label>
        </div>
      ) : null}

      <details className="adv">
        <summary>Advanced — leave empty to derive automatically</summary>
        <div className="fgrid fgrid-4" style={{ marginTop: 12 }}>
          <label className="field">
            Preamble
            <input className="input mono" type="number" min={8} step={1} value={draft.preamble ?? ""} onChange={(e) => setNum("preamble", e.target.value)} title="derived when empty" />
          </label>
          <label className="field">
            Sync word
            <input className="input mono" type="number" min={0} max={65535} step={1} value={draft.sync_word ?? ""} onChange={(e) => setNum("sync_word", e.target.value)} title={`decimal, e.g. 5156 = 0x1424`} />
          </label>
          <label className="field">
            LDRO
            <select
              className="input"
              value={draft.ldro ?? ""}
              onChange={(e) => onChange({ ldro: e.target.value ? e.target.value : undefined })}
            >
              <option value="">automatic (derived)</option>
              <option value="auto">automatic</option>
              <option value="on">on</option>
              <option value="off">off</option>
            </select>
          </label>
          <label className="field">
            RX dwell (ms)
            <input className="input mono" type="number" min={50} step={50} value={draft.dwell_ms ?? ""} onChange={(e) => setNum("dwell_ms", e.target.value)} title="derived when empty" />
          </label>
        </div>
        <div className="fgrid fgrid-2" style={{ marginTop: 12 }}>
          <label className="field">
            Duty cycle budget (%)
            <input className="input mono" type="number" min={1} max={100} step={1} value={draft.duty_pct ?? ""} onChange={(e) => setNum("duty_pct", e.target.value)} title="derived from the global budget when empty" />
          </label>
          {draft.protocol === "meshcore" ? (
            // MeshCore has no device roles: its forward delay is its own grid
            // (`[mc_relay]`), so offering a Meshtastic role here would be a
            // control that does nothing. A `role` the file carries on such a
            // slot is named rather than hidden — the daemon warns about it too,
            // and it stays in the file untouched.
            <label className="field">Rebroadcast role
              <span className="muted-note">
                MeshCore has no device roles — its forwarding delay is controlled by `[mc_relay]`.
                {draft.role ? ` This slot still has role = ${draft.role}; the daemon ignores it and leaves it in the file.` : ""}
              </span>
            </label>
          ) : (
            (() => {
              // A file may spell a role any way `Role::parse` accepts — `Router-Late`
              // is a real config on disk. The select's values are the daemon's own
              // canonical names, so the current value is matched through the same
              // spelling rule `Role::parse` uses (trim, lowercase, ignore `-`/`_`)
              // rather than against the raw text: a picker that fell back to "plan
              // default" here would hide the operator's own key and the next apply
              // would erase it. A POST writes the canonical spelling, so one
              // normalising diff line is what an odd spelling actually buys.
              const key = (s: string) => s.trim().toLowerCase().replace(/[-_]/g, "");
              const raw = draft.role ?? "";
              const current =
                roleChoices.find((c) => key(c.name) === key(raw))?.name ?? raw;
              return (
                <label className="field">
                  Rebroadcast role
                  <select
                    className="input"
                    value={current}
                    onChange={(e) => onChange({ role: e.target.value ? e.target.value : undefined })}
                    title={
                      roleChoices.find((c) => c.name === current)?.note ??
                      "blank uses the plan's default [relay] role"
                    }
                  >
                    <option value="">
                      {planRole ? `default role — ${planRole.replace(/_/g, " ")}` : "default role ([relay] role)"}
                    </option>
                    {roleChoices.map((c) => (
                      <option key={c.name} value={c.name}>
                        {c.name.replace(/_/g, " ")}
                      </option>
                    ))}
                    {current && !roleChoices.some((c) => c.name === current) ? (
                      // Either a spelling the daemon refuses (the POST answers 400 and
                      // names it) or a GET that never returned the choice list. Either
                      // way the file's own text stays visible: a control that dropped it
                      // would edit the operator's config behind their back.
                      <option value={current}>{current} — as saved in the configuration file</option>
                    ) : null}
                  </select>
                </label>
              );
            })()
          )}
          {/* The radio picker only when there is a choice to make: a fabric with
              more than one radio. The single-radio case draws no field — a note
              restating what the page already implies carried no decision and went
              stale the moment a second radio appeared (operator ask, 2026-12-23). */}
          {fabric && radios.length > 1 ? (
            <label className="field">
              Radio
              <select
                className="input"
                value={draft.radio ?? ""}
                onChange={(e) => onChange({ radio: e.target.value ? e.target.value : undefined })}
              >
                <option value="">primary radio (automatic)</option>
                {radios.map((r) => <option key={r.name} value={r.name}>{r.name}</option>)}
              </select>
            </label>
          ) : null}
        </div>
      </details>

      {fileSlot ? (
        <div className="slot-derived">
          <span className="hist-label">saved configuration</span>
          <span className="mono">preamble {fileSlot.effective.preamble ?? `automatic (derived: ${fileSlot.effective.derived_preamble})`}</span>
          <span className="mono">sync word {fileSlot.effective.sync_word ?? `automatic (derived: ${fileSlot.effective.derived_sync_word})`}</span>
          <span className="mono">LDRO {fileSlot.effective.ldro ?? `automatic (derived: ${fileSlot.effective.derived_ldro})`}</span>
          <span className="mono">RX dwell {fileSlot.effective.dwell_ms} ms</span>
          {fileSlot.protocol !== "meshcore" ? (
            // `· plan` is this row taking `[relay] role` because the slot names
            // none; naming one here is what makes it differ from its siblings.
            // A MeshCore row answers no role at all, so nothing is printed.
            <span className="mono">
              role {(fileSlot.role ?? "unknown").replace(/_/g, " ")}
              {fileSlot.role_source === "relay" ? " · default" : ""}
            </span>
          ) : null}
          <span className="mono">{fileSlot.effective.coverage_pct}% coverage</span>
          {fileSlot.effective.blind ? <span className="badge amber">no usable RX window</span> : null}
        </div>
      ) : null}
    </div>
  );
}

/* ── diff ─────────────────────────────────────────────────────────────── */

function Diff({ lines }: { lines: Array<{ text: string; kind: string }> }) {
  return (
    <pre className="diff" aria-label="proposed diff">
      {lines.map((l, i) => (
        <span key={i} className={`diff-${l.kind}`}>{l.text}{"\n"}</span>
      ))}
    </pre>
  );
}

function PerSlotDerived({ slots }: { slots: SlotView[] }) {
  if (!slots.length) return null;
  return (
    <div className="table-wrap" style={{ marginTop: 12 }}>
      <table className="data">
        <thead>
          <tr><th>Slot</th><th>Protocol</th><th>Preamble</th><th>Sync word</th><th>RX dwell</th><th>RX window</th><th>Coverage</th><th>Role</th></tr>
        </thead>
        <tbody>
          {slots.map((s) => (
            <tr key={`${s.index}-${s.name}`}>
              <td className="mono">{s.name}</td>
              <td className="mono">{freqMHz(s.freq_hz)} MHz · SF{s.sf} · {s.bw_khz} kHz</td>
              <td className="mono">{s.effective.derived_preamble}</td>
              <td className="mono">{s.effective.derived_sync_word}</td>
              <td className="mono">{s.effective.dwell_ms} ms</td>
              <td className="mono">{s.effective.rx_window_ms} ms</td>
              <td className="mono">
                {s.effective.blind ? <span className="badge amber" style={{ fontSize: 9.5 }}>no usable RX window</span> : `${s.effective.coverage_pct}%`}
              </td>
              <td className="mono">
                {s.role ? (
                  <>
                    {s.role.replace(/_/g, " ")}
                    {s.role_source === "relay" ? " · default" : ""}
                  </>
                ) : (
                  // MeshCore answers no role, so the row says which protocol that is
                  // rather than leaving a blank to be read as a missing value.
                  <span className="hist-label">no device role · MeshCore</span>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
