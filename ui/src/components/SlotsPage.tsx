import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Plus, Trash2, RefreshCw, ShieldCheck, Save, AlertTriangle, CheckCircle2,
  AlertCircle, Eraser, FileWarning, ChevronUp, ChevronDown, Power, ArrowRight,
} from "lucide-react";
import {
  ApiError, getSlots, postSlots, getPresets, getConfigState, postRestart,
  type SlotDraft, type SlotView, type SlotsData, type SlotsPreview, type SlotsErrorBody,
  type PresetsData, type RadioPreset, type RadioRegion, type Starter, type Effective,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { useRoute } from "../router";
import { PageTitle } from "./PageTitle";
import { freqMHz, period } from "../format";
import { restartLine, WriteOutcome } from "./WriteOutcome";
import "../styles/slots.css";

/** The draft lives in localStorage between visits — a page reload must never
 * throw away an in-progress slot plan. Cleared after a successful apply, when
 * the file on disk is the draft. */
const DRAFT_KEY = "rustrepeater.slots";

const DEFAULT_SLOT: SlotDraft = {
  name: "slot-1",
  protocol: "meshtastic",
  freq_hz: 906_875_000,
  bw_khz: 250,
  sf: 11,
  cr: 5,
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

function sameDraft(a: SlotDraft, b: SlotDraft): boolean {
  const keys = ["name", "protocol", "freq_hz", "bw_khz", "sf", "cr", "preamble", "sync_word", "ldro", "dwell_ms", "radio", "duty_pct", "role"] as const;
  return keys.every((k) => (a[k] ?? null) === (b[k] ?? null));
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

/** The restart button's life: idle while the notice offers it, `sending` while
 * the POST is in flight, `polling` while the re-exec'd daemon is awaited,
 * `done`/`failed` at the end. */
type RestartPhase = "idle" | "sending" | "polling" | "done" | "failed";

/** How the wait is paced: ask `/api/config` every 2 s whether the new run has
 * armed the file, and give the re-exec 60 s to answer before reporting that
 * nothing came back. */
const RESTART_POLL_MS = 2000;
const RESTART_TIMEOUT_MS = 60_000;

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
    return `${r.label} · MeshCore publishes no band/duty limits`;
  }
  const duty =
    r.duty_percent === undefined
      ? ""
      : r.duty_percent >= 100
        ? " · no duty-cycle limit"
        : ` · ${r.duty_percent}% duty cycle`;
  const power = r.power_dbm === undefined ? "" : ` · ${r.power_dbm} dBm max`;
  return `${r.label} · ${r.count} presets${duty}${power}`;
}

/* ── identity ↔ slot ───────────────────────────────────────────────────── */

/** One scheduled identity's slot association, resolved from the effective
 * view: the slot the broadcast leaves from now. `named` separates the two
 * ways it is found — the table naming a slot (a reference a rename orphans)
 * versus taking the plan's first slot of its airframe (a default that
 * follows the plan). */
interface SlotIdentity {
  /** The name the chip and the warning use. */
  label: string;
  /** The slot it leaves from, by name; null when the plan has no slot of
   * its airframe to leave from. */
  slot: string | null;
  /** True when the table named the slot itself rather than taking the
   * plan's default. */
  named: boolean;
  /** The airframe the broadcast rides. */
  protocol: "meshtastic" | "meshcore";
  enabled: boolean;
  /** The cadence the chip's tooltip spells out. */
  interval_s: number;
}

/** The three identity tables as slot associations. A null `slot` takes the
 * plan's first slot of the identity's airframe — the resolution the daemon
 * itself does (`mt_egress_slot` for nodeinfo and position, the first
 * MeshCore slot for the advert) — so the chip lands on the card the
 * broadcast actually leaves from. */
function slotIdentities(effective: Effective | null | undefined): SlotIdentity[] {
  if (!effective) return [];
  const firstOf = (protocol: string) =>
    effective.slots.find((s) => s.protocol === protocol)?.name ?? null;
  const rows: SlotIdentity[] = [];
  const mc = effective.mc_advertise;
  if (mc) {
    rows.push({
      label: "MeshCore advert",
      slot: mc.slot ?? firstOf("meshcore"),
      named: mc.slot != null,
      protocol: "meshcore",
      enabled: mc.enabled,
      interval_s: mc.interval_s,
    });
  }
  const ni = effective.nodeinfo;
  if (ni) {
    rows.push({
      label: "Meshtastic nodeinfo",
      slot: ni.slot ?? ni.slot_resolved ?? firstOf("meshtastic"),
      named: ni.slot != null,
      protocol: "meshtastic",
      enabled: ni.enabled,
      interval_s: ni.interval_s,
    });
  }
  const pos = effective.position;
  if (pos) {
    rows.push({
      label: "Position",
      slot: pos.slot ?? pos.slot_resolved ?? firstOf("meshtastic"),
      named: pos.slot != null,
      protocol: "meshtastic",
      enabled: pos.enabled,
      // The raised interval is what goes on air, so the tooltip says that.
      interval_s: pos.effective_interval_s,
    });
  }
  return rows;
}

/** The chip's tooltip: the table's state, and where a default slot came from. */
function identityState(id: SlotIdentity): string {
  const proto = id.protocol === "meshcore" ? "MeshCore" : "Meshtastic";
  return `${id.enabled ? `on, every ${period(id.interval_s)}` : "off"}${
    id.named ? "" : ` · the plan's first ${proto} slot`
  }`;
}

/** One line of the warning: what the identity used, and what the draft did
 * to it. A named slot the draft lost is a dangling reference; a default
 * that lost its slot follows the plan — to the first slot of its airframe,
 * or nowhere. */
function orphanLine(id: SlotIdentity, drafts: SlotDraft[]): string {
  if (id.named) {
    return `${id.label} names slot "${id.slot}" — this draft has no slot by that name.`;
  }
  const next = drafts.find((d) => d.protocol === id.protocol)?.name;
  if (next) {
    return `${id.label} leaves from slot "${id.slot}" — this draft moves it to "${next}".`;
  }
  const proto = id.protocol === "meshcore" ? "MeshCore" : "Meshtastic";
  return `${id.label} leaves from slot "${id.slot}" — this draft has no ${proto} slot.`;
}

export function SlotsPage() {
  const credential = useAuth().version();
  const { navigate } = useRoute();

  const [data, setData] = useState<SlotsData | null>(null);
  const [presets, setPresets] = useState<PresetsData | null>(null);
  const [loadError, setLoadError] = useState<Error | null>(null);
  const [drafts, setDrafts] = useState<SlotDraft[]>([]);
  const [fileDrafts, setFileDrafts] = useState<SlotDraft[]>([]);
  const [draftOrigin, setDraftOrigin] = useState<"storage" | "file" | "loading">("loading");
  const [preview, setPreview] = useState<SlotsPreview | null>(null);
  const [refused, setRefused] = useState<{ message: string; detail: SlotsErrorBody | null } | null>(null);
  /** The apply's answer: title, one clause, the paths as chips. The restart
   * button is *part of the answer*, so it is the box's child, not a sibling.
   * `changed` and `restartRequired` are kept because they decide the title and
   * whether a restart is worth offering at all — a plan that already matched the
   * file wrote nothing and arming it is not pending. */
  const [applyMsg, setApplyMsg] = useState<
    | {
        kind: "ok" | "err";
        line: string;
        warnings?: string[];
        wrote?: string | null;
        backup?: string | null;
        changed?: boolean;
        restartRequired?: boolean;
      }
    | null
  >(null);
  const [busy, setBusy] = useState<"preview" | "apply" | null>(null);
  // The restart the apply notice offers. `restartInFlight` stops a double
  // click from queueing two restarts; `restartSeq` is bumped on unmount so a
  // wait that outlives the page never updates a dead component.
  const [restartPhase, setRestartPhase] = useState<RestartPhase>("idle");
  const [restartMsg, setRestartMsg] = useState<string | null>(null);
  const restartSeq = useRef(0);
  const restartInFlight = useRef(false);

  const invalidate = useCallback(() => {
    setPreview(null);
    setRefused(null);
    setApplyMsg(null);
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
      const fromFile = d.slots.map((s) => ({ ...s.draft }));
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
      let next = stored && stored.length > 0 ? stored : fromFile;
      if (seeded && seeded.length > 0) {
        for (const s of seeded) next = foldIn(next, s);
        persistDrafts(next);
        setDrafts(next);
        setDraftOrigin("storage");
      } else if (stored && stored.length > 0) {
        setDrafts(stored);
        setDraftOrigin("storage");
      } else {
        setDrafts(fromFile);
        setDraftOrigin("file");
      }
    })();
    // The preset menu is optional: a daemon that predates the endpoint answers
    // 404, and the slot editor is fully usable without it, so a failure here
    // hides the picker instead of alarming the operator.
    void getPresets()
      .then((p) => { if (alive) setPresets(p); })
      .catch(() => { if (alive) setPresets(null); });
    // Unmount orphans an in-flight restart wait: a poll resolving after the
    // page is gone must not update it.
    return () => { alive = false; restartSeq.current += 1; };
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

  /** One click on a starting plan replaces the drafts with that plan's slots.
   * It is a *draft* change, not a write: the operator still sees the diff and
   * presses Apply, which is the one place a file is touched. */
  const startFrom = useCallback((starter: Starter) => {
    // `slots` came from the daemon resolved for *this file*, so it already
    // includes whatever airframe the file requires. The drafts are exactly those
    // slots — never a mix of the button and the file.
    const next = starter.slots.map((d) => ({ ...d }));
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
   * one the derived single-radio plan and `rr-cli` treat as primary — and the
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
      const next = d.slots.map((s) => ({ ...s.draft }));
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
  const isPendingRestart = matchesRunning === false;

  const fileSnapshotCurrent = useMemo(() => {
    return drafts.length === fileDrafts.length && drafts.every((d, i) => sameDraft(d, fileDrafts[i]));
  }, [drafts, fileDrafts]);

  // The identity ↔ slot associations the cards show: which scheduled
  // broadcast leaves from which slot, as the effective view states it.
  // `orphaned` is what the drafts do to them — a slot the file's plan has
  // and the drafts do not, which is how a removal or a rename reaches an
  // identity. A name that was never in the file's plan is the file's own
  // dangling reference, not this draft's doing, and stays out of the list.
  const identities = slotIdentities(data?.effective);
  const draftNames = new Set(drafts.map((d) => d.name));
  const fileNames = new Set(fileDrafts.map((d) => d.name));
  const orphaned = identities.filter(
    (id) => id.slot != null && fileNames.has(id.slot) && !draftNames.has(id.slot),
  );

  const runPreview = useCallback(async () => {
    setBusy("preview");
    setRefused(null);
    setApplyMsg(null);
    try {
      const res = await postSlots(drafts);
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
    // A fresh write replaces whatever the previous restart attempt reported.
    setRestartPhase("idle");
    setRestartMsg(null);
    try {
      // `POST /api/config/slots` is the write: it splices the slot region and
      // answers `restart_required`. The page used to take `new_toml` and hand it
      // to `/api/config/apply`, which made a switch look like two steps and left
      // the plan on screen describing a file nobody had armed yet.
      const res = await postSlots(drafts);
      setApplyMsg({
        kind: "ok",
        line: res.note ?? restartLine(res.restart_required),
        warnings: res.warnings,
        wrote: res.written ?? null,
        backup: res.backup ?? null,
        changed: res.changed,
        restartRequired: res.restart_required,
      });
      // The file now holds the draft: drop the stored copy and re-read the plan.
      try { window.localStorage.removeItem(DRAFT_KEY); } catch { /* ignore */ }
      setPreview(null);
      setRefused(null);
      setDraftOrigin("file");
      const d = await refresh();
      if (d) setFileDrafts(d.slots.map((s) => ({ ...s.draft })));
    } catch (e) {
      setApplyMsg({ kind: "err", line: e instanceof ApiError ? e.message : (e as Error).message });
    } finally {
      setBusy(null);
    }
  }, [drafts, preview, credential, refresh]);

  /** Make the written plan live. `POST /api/restart` parks the request, the
   * scan loop exits cleanly (state flush, MQTT goodbye) and the process
   * re-execs itself — so both the HTTP connection and the event websocket
   * drop while the old run leaves. Failed polls during the wait are that
   * drop, not a refusal; the deadline is what turns "still down" into words
   * the operator can act on. The draft is never touched here: the apply
   * already dropped it, and an edit made since must survive a restart that
   * arms only the file. */
  const runRestart = useCallback(async () => {
    if (restartInFlight.current) return;
    restartInFlight.current = true;
    const run = ++restartSeq.current;
    setRestartPhase("sending");
    setRestartMsg(null);
    try {
      try {
        await postRestart();
      } catch (e) {
        if (run !== restartSeq.current) return;
        if (e instanceof ApiError) {
          // The daemon answered and said no — carry its words, keep offering.
          setRestartPhase("failed");
          setRestartMsg(`restart was refused — ${e.message}`);
          return;
        }
        // No HTTP answer: the reply and the daemon's exit race, so the
        // restart may still be under way. Let the poll decide, not this throw.
      }
      if (run !== restartSeq.current) return;
      setRestartPhase("polling");
      const deadline = Date.now() + RESTART_TIMEOUT_MS;
      while (Date.now() < deadline) {
        await new Promise<void>((resolve) => window.setTimeout(resolve, RESTART_POLL_MS));
        if (run !== restartSeq.current || Date.now() >= deadline) break;
        try {
          const state = await getConfigState();
          if (run !== restartSeq.current) return;
          if (state.matches_running === true) {
            setRestartPhase("done");
            // Re-read the badges and the armed plan; drafts stay as they are.
            void refresh();
            return;
          }
        } catch {
          // The old process is leaving or the new one has not taken the port.
        }
      }
      if (run !== restartSeq.current) return;
      setRestartPhase("failed");
      setRestartMsg("no answer from the daemon after restart — check it is running");
    } finally {
      restartInFlight.current = false;
    }
  }, [credential, refresh]);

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

  const restartBusy = restartPhase === "sending" || restartPhase === "polling";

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
        summary="The scan plan, edited as drafts."
        help="Nothing is written until Apply — only slots are rewritten."
      >
        <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
          {fabric ? <span className="badge violet">fabric</span> : null}
          {isPendingRestart ? <span className="badge amber">restart pending</span> : null}
          {matchesRunning === true && !isPendingRestart ? <span className="badge dim">file in sync</span> : null}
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
            Draft from this browser — not applied yet.{" "}
            <button type="button" className="btn ghost sm" style={{ padding: "2px 8px", verticalAlign: "middle" }} onClick={discardDraft}>
              <Eraser size={12} /> Discard draft
            </button>
          </span>
        </div>
      ) : null}

      {orphaned.length > 0 ? (
        <div className="notice warn id-notice">
          <AlertTriangle size={16} />
          <span>
            <b>Identities this draft breaks</b>
            <ul>
              {orphaned.map((id) => (
                <li key={id.label}>
                  {orphanLine(id, drafts)}
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => navigate("/identities")}
                  >
                    Repoint it on Identity <ArrowRight size={13} />
                  </button>
                </li>
              ))}
            </ul>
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
                  {st.added?.length ? ` · keeps ${st.added.length} extra` : ""}
                </span>
              </button>
            ))}
          </div>
          {data!.starters!.some((st) => st.added?.length) ? (
            <p className="n" style={{ marginTop: 6 }}>These plans keep what this file needs.</p>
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
          <span className="chip"><b>{drafts.length}</b> slot(s)</span>
          {presets ? (
            // The legend for the picker's only marker: state is never carried by
            // colour alone, and a preset list mixing measured and cited numbers
            // without saying which is which is how a wrong frequency gets trusted.
            <span className="chip">presets · <b>{presetsFor(presets).length}</b> in <b>{regionMenu(presets).length}</b> regions · “heard here” = received by this bench</span>
          ) : null}
          {data ? <span className="chip">cycle <b>{data.cycle_ms}</b> ms · <b>{data.frame_bytes}</b> B frame</span> : null}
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
            identities={identities}
            onChange={(patch) => updateSlot(i, patch)}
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
                <b>{preview.warnings.length} warning(s)</b>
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
          <div className="section-title"><h2>Nothing to apply</h2><span className="rule" /></div>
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

      {applyMsg ? (
        <WriteOutcome
          kind={applyMsg.kind === "err" ? "err" : restartPhase === "failed" ? "warn" : "ok"}
          title={
            restartPhase === "done"
              ? "Restarted"
              : applyMsg.kind === "err"
                ? "Not applied"
                : applyMsg.changed === false
                  ? "Already saved"
                  : "Written"
          }
          line={
            restartPhase === "done"
              ? "running the file on disk"
              : applyMsg.line
          }
          details={
            restartPhase === "failed" && restartMsg
              ? [restartMsg]
              : restartPhase === "sending" || restartPhase === "polling"
                ? ["restarting…"]
                : []
          }
          warnings={applyMsg.warnings}
          wrote={applyMsg.wrote}
          backup={applyMsg.backup}
          className="slot-outcome"
        >
          {/* Offered only when arming it is actually pending: a plan that already
              matched the file wrote nothing, and the run is already running it. */}
          {applyMsg.kind === "ok" && restartPhase !== "done" && applyMsg.restartRequired ? (
            <button
              type="button"
              className="btn primary restart-btn"
              onClick={() => void runRestart()}
              disabled={restartBusy || busy !== null}
              title={restartBusy ? "waiting for the daemon to answer again" : "the daemon exits cleanly and starts again on the same port"}
            >
              <Power size={14} /> {restartBusy ? "Restarting…" : "Restart daemon"}
            </button>
          ) : null}
        </WriteOutcome>
      ) : null}

      <div className="sticky-bar">
        <div className="sticky-status">
          {applyMsg ? (
            restartPhase === "done" ? "restarted — running the file on disk"
            : restartBusy ? "restarting the daemon…"
            : restartPhase === "failed" ? "written — restart did not confirm"
            : applyMsg.kind === "err"
              ? "apply refused"
              : applyMsg.changed === false
                ? "the file already held this plan"
                : applyMsg.restartRequired
                  ? "written — restart to apply"
                  : "written — the run already holds it"
          ) : preview ? (
            preview.changed ? "plan differs — review the diff" : "plan unchanged — nothing to apply"
          ) : refused ? (
            "fix the plan — preview refused it"
          ) : fileSnapshotCurrent ? (
            "no edits since the file"
          ) : (
            "draft differs — preview to see the diff"
          )}
        </div>
        <span style={{ fontSize: 11, color: "var(--dim)", alignSelf: "center", whiteSpace: "nowrap" }}>
          Nothing is written until Apply.
        </span>
        <button type="button" className="btn ghost sm" onClick={reloadFromFile} title="drop the draft and reload the file">
          <RefreshCw size={13} /> Reload
        </button>
        <button type="button" className="btn" onClick={() => void runPreview()} disabled={!rewritable || busy !== null}>
          <ShieldCheck size={14} /> {busy === "preview" ? "Previewing…" : "Preview changes"}
        </button>
        <button type="button" className="btn primary" onClick={() => void runApply()} disabled={!applyEnabled} title={rewritable ? "write the plan to the config file" : "this run has no config file to write"}>
          <Save size={14} /> {busy === "apply" ? "Applying…" : "Apply"}
        </button>
      </div>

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
  identities,
  onChange,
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
  /** The page's identity ↔ slot associations; the card shows the ones that
   * name this slot. */
  identities: SlotIdentity[];
  onChange: (patch: Partial<SlotDraft>) => void;
  onRemove: () => void;
  onMove: (delta: number) => void;
}) {
  // The identities that name this slot right now. The match is by name —
  // the same key the daemon resolves a table's `slot` by — so a rename
  // breaks it, and the page's warning then names what was lost.
  const using = identities.filter((r) => r.slot === draft.name);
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
        <span className={`badge mono ${primary ? "teal" : "dim"}`} title={primary ? "slot 1 of the plan — this is the file's [slot] table" : `position ${index + 1} of the plan — written as a [[slots]] entry`}>
          {primary ? "primary · [slot]" : `[[slots]] · ${index + 1}`}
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
        {using.length === 0 ? (
          <span className="chip">no identity</span>
        ) : (
          using.map((r) => (
            <span key={r.label} className="chip" title={identityState(r)}>
              <b>{r.label}</b>
              {r.enabled ? "" : " · off"}
            </span>
          ))
        )}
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
            onChange={(e) => onChange({ protocol: e.target.value })}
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
              title="Filters presets to one region — Meshtastic's are firmware's, MeshCore's the community picker's."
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
              title="Fills freq, BW, SF and CR only — preamble, sync word, LDRO and dwell re-derive."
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
                  : `${matched.note} This bench has not received this preset — those numbers are cited.`
                : "Custom values. A preset fills frequency, bandwidth, SF and CR only — the rest is derived."}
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
          Freq (Hz)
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
          BW (kHz)
          <input className="input mono" type="number" min={10} max={900} step={1} value={draft.bw_khz || ""} onChange={(e) => setNum("bw_khz", e.target.value)} />
        </label>
        <label className="field">
          SF
          <input className="input mono" type="number" min={5} max={12} step={1} value={draft.sf || ""} onChange={(e) => setNum("sf", e.target.value)} />
        </label>
        <label className="field">
          CR
          <input className="input mono" type="number" min={5} max={8} step={1} value={draft.cr || ""} onChange={(e) => setNum("cr", e.target.value)} />
        </label>
      </div>

      <details className="adv">
        <summary>Advanced — leave empty to keep the derived default</summary>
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
              <option value="">derived (auto)</option>
              <option value="auto">auto</option>
              <option value="on">on</option>
              <option value="off">off</option>
            </select>
          </label>
          <label className="field">
            Dwell (ms)
            <input className="input mono" type="number" min={50} step={50} value={draft.dwell_ms ?? ""} onChange={(e) => setNum("dwell_ms", e.target.value)} title="derived when empty" />
          </label>
        </div>
        <div className="fgrid fgrid-2" style={{ marginTop: 12 }}>
          <label className="field">
            Duty budget %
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
                MeshCore has no device roles — its forward delay is `[mc_relay]`.
                {draft.role ? ` This slot still carries role = ${draft.role}; the daemon ignores it and the file keeps it.` : ""}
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
                      "empty takes the plan-wide [relay] role"
                    }
                  >
                    <option value="">
                      {planRole ? `plan default — ${planRole.replace(/_/g, " ")}` : "plan default ([relay] role)"}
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
                      <option value={current}>{current} — as written in the file</option>
                    ) : null}
                  </select>
                </label>
              );
            })()
          )}
          {fabric && radios.length > 1 ? (
            <label className="field">
              Radio
              <select
                className="input"
                value={draft.radio ?? ""}
                onChange={(e) => onChange({ radio: e.target.value ? e.target.value : undefined })}
              >
                <option value="">primary (derived)</option>
                {radios.map((r) => <option key={r.name} value={r.name}>{r.name}</option>)}
              </select>
            </label>
          ) : (
            <label className="field">Note
              <span className="muted-note">Single-radio config — slots belong to the primary radio.</span>
            </label>
          )}
        </div>
      </details>

      {fileSlot ? (
        <div className="slot-derived">
          <span className="hist-label">as written</span>
          <span className="mono">preamble {fileSlot.effective.preamble ?? `derived (${fileSlot.effective.derived_preamble})`}</span>
          <span className="mono">sync {fileSlot.effective.sync_word ?? `auto (${fileSlot.effective.derived_sync_word})`}</span>
          <span className="mono">ldro {fileSlot.effective.ldro ?? `auto (${fileSlot.effective.derived_ldro})`}</span>
          <span className="mono">dwell {fileSlot.effective.dwell_ms} ms</span>
          {fileSlot.protocol !== "meshcore" ? (
            // `· plan` is this row taking `[relay] role` because the slot names
            // none; naming one here is what makes it differ from its siblings.
            // A MeshCore row answers no role at all, so nothing is printed.
            <span className="mono">
              role {(fileSlot.role ?? "unknown").replace(/_/g, " ")}
              {fileSlot.role_source === "relay" ? " · plan" : ""}
            </span>
          ) : null}
          <span className="mono">{fileSlot.effective.coverage_pct}% coverage</span>
          {fileSlot.effective.blind ? <span className="badge amber">blind — window 0</span> : null}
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
          <tr><th>Slot</th><th>Protocol</th><th>Preamble</th><th>Sync</th><th>Dwell</th><th>Window</th><th>Coverage</th><th>Role</th></tr>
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
                {s.effective.blind ? <span className="badge amber" style={{ fontSize: 9.5 }}>blind</span> : `${s.effective.coverage_pct}%`}
              </td>
              <td className="mono">
                {s.role ? (
                  <>
                    {s.role.replace(/_/g, " ")}
                    {s.role_source === "relay" ? " · plan" : ""}
                  </>
                ) : (
                  // MeshCore answers no role, so the row says which protocol that is
                  // rather than leaving a blank to be read as a missing value.
                  <span className="hist-label">none · MeshCore</span>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
