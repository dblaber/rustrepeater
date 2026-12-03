import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Plus, Trash2, RefreshCw, ShieldCheck, Save, AlertTriangle, CheckCircle2,
  AlertCircle, Eraser, Layers, FileWarning, ChevronUp, ChevronDown, Power,
} from "lucide-react";
import {
  ApiError, getSlots, postSlots, getPresets, getConfigState, postRestart,
  getGroups, postGroups,
  type SlotDraft, type SlotView, type SlotsData, type SlotsPreview, type SlotsErrorBody,
  type PresetsData, type RadioPreset, type RadioRegion,
  type GroupsData, type GroupWrite, type GroupAction,
} from "../api";
import { useToken } from "../context/TokenContext";
import { PageTitle } from "./PageTitle";
import { freqMHz } from "../format";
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

function uniqueName(drafts: SlotDraft[]): string {
  const used = new Set(drafts.map((d) => d.name));
  for (let i = 1; ; i++) {
    const candidate = `slot-${i}`;
    if (!used.has(candidate)) return candidate;
  }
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

const LIMIT_NOTE = "Nothing is written until you apply — the diff shows the exact file change, and the apply writes it and asks the daemon to restart.";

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
    return `${r.label} · MeshCore publishes no band or duty limit — these numbers are the net's own settings.`;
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

export function SlotsPage() {
  const { token } = useToken();

  const [data, setData] = useState<SlotsData | null>(null);
  const [presets, setPresets] = useState<PresetsData | null>(null);
  const [loadError, setLoadError] = useState<Error | null>(null);
  const [drafts, setDrafts] = useState<SlotDraft[]>([]);
  const [fileDrafts, setFileDrafts] = useState<SlotDraft[]>([]);
  const [draftOrigin, setDraftOrigin] = useState<"storage" | "file" | "loading">("loading");
  const [preview, setPreview] = useState<SlotsPreview | null>(null);
  const [refused, setRefused] = useState<{ message: string; detail: SlotsErrorBody | null } | null>(null);
  const [applyMsg, setApplyMsg] = useState<{ kind: "ok" | "err"; msg: string; warnings?: string[] } | null>(null);
  const [busy, setBusy] = useState<"preview" | "apply" | null>(null);
  // Stored plans (`[[slot_groups]]`): the switch, the capture and the bookkeeping
  // are one endpoint with five actions, so the page keeps one `groups` view and
  // one pending-action string instead of five flags.
  const [groups, setGroups] = useState<GroupsData | null>(null);
  const [groupBusy, setGroupBusy] = useState<string | null>(null);
  const [groupMsg, setGroupMsg] = useState<{ kind: "ok" | "err"; msg: string } | null>(null);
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
      const d = await getSlots(token);
      setData(d);
      setLoadError(null);
      return d;
    } catch (e) {
      setLoadError(e as Error);
      return null;
    }
  }, [token]);

  useEffect(() => {
    let alive = true;
    void (async () => {
      const d = await refresh();
      if (!alive || !d) return;
      const fromFile = d.slots.map((s) => ({ ...s.draft }));
      setFileDrafts(fromFile);
      const stored = loadStoredDrafts();
      if (stored && stored.length > 0) {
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
    void getGroups(token)
      .then((g) => { if (alive) setGroups(g); })
      .catch(() => { if (alive) setGroups(null); });
    void getPresets(token)
      .then((p) => { if (alive) setPresets(p); })
      .catch(() => { if (alive) setPresets(null); });
    // Unmount orphans an in-flight restart wait: a poll resolving after the
    // page is gone must not update it.
    return () => { alive = false; restartSeq.current += 1; };
  }, [refresh, token]);

  const updateSlot = useCallback((i: number, patch: Partial<SlotDraft>) => {
    setDrafts((prev) => {
      const next = prev.map((d, j) => (j === i ? { ...d, ...patch } : d));
      persistDrafts(next);
      return next;
    });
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
  const source = data?.source ?? null;
  const isPendingRestart = matchesRunning === false;

  const fileSnapshotCurrent = useMemo(() => {
    return drafts.length === fileDrafts.length && drafts.every((d, i) => sameDraft(d, fileDrafts[i]));
  }, [drafts, fileDrafts]);

  const runPreview = useCallback(async () => {
    setBusy("preview");
    setRefused(null);
    setApplyMsg(null);
    try {
      const res = await postSlots(drafts, token);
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
  }, [drafts, token]);

  const runApply = useCallback(async () => {
    if (!preview) return;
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
      const res = await postSlots(drafts, token);
      setApplyMsg({
        kind: "ok",
        msg: `written to ${res.written ?? "the file"}${res.backup ? ` · backup: ${res.backup}` : ""} — restart to arm it`,
        warnings: res.warnings,
      });
      // The file now holds the draft: drop the stored copy and re-read the plan.
      try { window.localStorage.removeItem(DRAFT_KEY); } catch { /* ignore */ }
      setPreview(null);
      setRefused(null);
      setDraftOrigin("file");
      const d = await refresh();
      if (d) setFileDrafts(d.slots.map((s) => ({ ...s.draft })));
    } catch (e) {
      setApplyMsg({ kind: "err", msg: e instanceof ApiError ? e.message : (e as Error).message });
    } finally {
      setBusy(null);
    }
  }, [drafts, preview, token, refresh]);

  /** Every group action is one POST; the view is re-read after it, because the
   * answer's `groups` is only the names and the numbers (cycle, coverage) are
   * what the operator is choosing between. A group write does not touch this
   * page's drafts unless the action was `activate` — that is the one action that
   * changes the file's plan, and the drafts then load the plan the file holds. */
  const runGroup = useCallback(
    async (action: GroupAction, name: string, extra: { new_name?: string; slots?: SlotDraft[] } = {}) => {
      const key = `${action}:${name}`;
      setGroupBusy(key);
      setGroupMsg(null);
      try {
        const res: GroupWrite = await postGroups(action, name, token, extra);
        setGroupMsg({ kind: "ok", msg: res.note });
        // Re-read both views: the group list and the file's live plan.
        const g = await getGroups(token);
        setGroups(g);
        if (action === "activate") {
          // The file's plan is now the group's, so the editor's own drafts load
          // it — otherwise the page would keep editing a plan the file no longer
          // holds.
          const d = await refresh();
          if (d) {
            const next = d.slots.map((s) => ({ ...s.draft }));
            setFileDrafts(next);
            setDrafts(next);
            setDraftOrigin("file");
            try { window.localStorage.removeItem(DRAFT_KEY); } catch { /* ignore */ }
            invalidate();
          }
        }
      } catch (e) {
        setGroupMsg({ kind: "err", msg: e instanceof ApiError ? e.message : (e as Error).message });
      } finally {
        setGroupBusy(null);
      }
    },
    [invalidate, refresh, token],
  );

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
        await postRestart(token);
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
          const state = await getConfigState(token);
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
  }, [token, refresh]);

  // Derived views for the current drafts come from a fresh preview (or the
  // refusal, which carries the same data). The file's own view is shown only
  // while the drafts are unchanged — an edit never keeps stale numbers on
  // screen.
  const refusedSlots = refused?.detail?.slots ?? null;
  const diffLines = preview ? renderedDiffLines(preview.diff) : refused?.detail?.diff ? renderedDiffLines(refused.detail.diff) : [];
  const showDiff = preview ? preview.changed && diffLines.length > 0 : false;

  const applyEnabled = !busy && rewritable && !!preview && preview.changed;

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
        help="Nothing is written until you apply — the diff shows exactly what would change."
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
            Draft from this browser (localStorage) — it is not applied yet. Use <b>Preview</b> to see the diff, or{" "}
            <button type="button" className="btn ghost sm" style={{ padding: "2px 8px", verticalAlign: "middle" }} onClick={discardDraft}>
              <Eraser size={12} /> Discard draft
            </button>{" "}
            to drop it and reload the file.
          </span>
        </div>
      ) : null}

      {/* Stored plans: switch, capture the current plan, save what is drafted,
          rename, remove. All five go through the one endpoint; the bar is a form
          because a group is addressed by name and a switch is a decision. */}
      <GroupsBar
        groups={groups}
        busy={groupBusy}
        message={groupMsg}
        rewritable={rewritable}
        disabled={rewritable === false || groupBusy !== null}
        draftCount={drafts.length}
        draftDiffers={!fileSnapshotCurrent}
        onCapture={(name) => void runGroup("capture", name)}
        onSave={async (name, slots) => { await runGroup("save", name, { slots }); }}
        onActivate={(name) => void runGroup("activate", name)}
        onRename={(from, to) => void runGroup("rename", from, { new_name: to })}
        onRemove={(name) => void runGroup("remove", name)}
        drafts={drafts}
        fileDrafts={fileDrafts}
      />

      {radios.length > 0 ? (
        <div className="chips" aria-label="radios in this config">
          {radios.map((r) => (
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
            <p>Edit a slot, then press <b>Preview changes</b> to see the exact file change.</p>
            <p className="n">{LIMIT_NOTE}</p>
          </div>
        </section>
      )}

      {applyMsg ? (
        <div className={`notice ${applyMsg.kind === "ok" ? (restartPhase === "failed" ? "warn" : "ok") : "err"}`}>
          {applyMsg.kind === "ok" && restartPhase !== "failed" ? (
            <CheckCircle2 size={16} />
          ) : (
            <AlertTriangle size={16} />
          )}
          <span>
            {applyMsg.kind === "ok" && restartPhase === "done" ? (
              <><b>Restarted</b> — running the file on disk</>
            ) : (
              <>
                <b>{applyMsg.kind === "ok" ? "Written" : "Not applied"}</b> — {applyMsg.msg}
                {restartPhase === "failed" && restartMsg ? (
                  <div style={{ marginTop: 4, fontSize: 12.5 }}>· {restartMsg}</div>
                ) : null}
              </>
            )}
            {applyMsg.warnings?.map((w, i) => <div key={i} style={{ marginTop: 4, fontSize: 12.5 }}>· {w}</div>)}
          </span>
          {applyMsg.kind === "ok" && restartPhase !== "done" ? (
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
        </div>
      ) : null}

      <div className="sticky-bar">
        <div className="sticky-status">
          {applyMsg ? (
            restartPhase === "done" ? "restarted — running the file on disk"
            : restartBusy ? "restarting the daemon…"
            : restartPhase === "failed" ? "written — restart did not confirm"
            : applyMsg.kind === "ok" ? "written — restart to apply" : "apply refused"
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
        <button type="button" className="btn ghost sm" onClick={reloadFromFile} title="drop the draft and reload the file">
          <RefreshCw size={13} /> Reload
        </button>
        <button type="button" className="btn" onClick={() => void runPreview()} disabled={!rewritable || busy !== null}>
          <ShieldCheck size={14} /> {busy === "preview" ? "Previewing…" : "Preview changes"}
        </button>
        <button type="button" className="btn primary" onClick={() => void runApply()} disabled={!applyEnabled} title={!preview ? "Preview first" : !preview.changed ? "Nothing to apply" : !rewritable ? "No config file to apply" : undefined}>
          <Save size={14} /> {busy === "apply" ? "Applying…" : "Apply"}
        </button>
      </div>

      <footer className="page-foot">
        <Layers size={13} />
        <span>{source ?? "no config file"} · slots are the only keys this page rewrites — other tables stay untouched</span>
      </footer>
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
  onChange: (patch: Partial<SlotDraft>) => void;
  onRemove: () => void;
  onMove: (delta: number) => void;
}) {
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
            <option value="meshtastic">meshtastic</option>
            <option value="meshcore">meshcore</option>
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
              title="Filters the preset menu to one region, as the official clients do. Meshtastic's regions are firmware's; MeshCore's are the community picker's."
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
              title="A preset fills frequency, bandwidth, SF and CR only; the preamble, sync word, LDRO and dwell re-derive from the protocol and SF"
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
                  : `${matched.note} This bench has not received this air — those numbers are cited, not measured here.`
                : "Custom values. A preset fills frequency, bandwidth, SF and CR only — the preamble, sync word and LDRO follow the protocol and the SF, so choosing one cannot leave a MeshCore slot on Meshtastic’s sync word."}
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
                {draft.role ? ` This slot still carries role = ${draft.role}; the daemon ignores it and this page leaves it in the file.` : ""}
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
          <tr><th>Slot</th><th>Air</th><th>Preamble</th><th>Sync</th><th>Dwell</th><th>Window</th><th>Coverage</th><th>Role</th></tr>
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
                  // MeshCore answers no role, so the row says which air that is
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

/* ── stored plans ───────────────────────────────────────────────────────── */

/** One bar for every group action, because they are one endpoint and one
 * authority: `save` is the only add, `capture` copies the file's live plan,
 * `activate` replaces the live plan, `rename` moves the name, `remove` drops
 * the entry. The active row is the one whose slots are the file's plan; the
 * page never guesses, it reads `matches_file` back from the daemon. */
function GroupsBar({
  groups,
  busy,
  message,
  rewritable,
  disabled,
  draftCount,
  draftDiffers,
  drafts,
  fileDrafts,
  onCapture,
  onSave,
  onActivate,
  onRename,
  onRemove,
}: {
  groups: GroupsData | null;
  busy: string | null;
  message: { kind: "ok" | "err"; msg: string } | null;
  rewritable: boolean;
  disabled: boolean;
  draftCount: number;
  draftDiffers: boolean;
  drafts: SlotDraft[];
  fileDrafts: SlotDraft[];
  onCapture: (name: string) => void;
  onSave: (name: string, slots: SlotDraft[]) => Promise<void>;
  onActivate: (name: string) => void;
  onRename: (from: string, to: string) => void;
  onRemove: (name: string) => void;
}) {
  // A name the operator types to store/capture under, and the rename pair.
  const [captureName, setCaptureName] = useState("");
  const [renaming, setRenaming] = useState<{ name: string; to: string } | null>(null);
  const [confirmRemove, setConfirmRemove] = useState<string | null>(null);

  if (!groups) {
    return (
      <section className="card pad" aria-label="stored plans">
        <div className="section-title"><h2>Stored plans</h2><span className="rule" /></div>
        <p className="n" style={{ marginTop: 8 }}>
          This daemon does not answer the group endpoint, so plans cannot be stored or switched here.
          The slot editor above is unaffected.
        </p>
      </section>
    );
  }

  const name = captureName.trim();
  const canSave = rewritable && name.length > 0 && draftDiffers && !disabled;

  return (
    <section className="card pad" aria-label="stored plans">
      <div className="section-title">
        <h2>Stored plans</h2>
        <span className="rule" />
        <span className="chip"><b>{groups.groups.length}</b> stored</span>
      </div>
      <p className="n" style={{ marginTop: 6 }}>
        A stored plan is a whole scan plan under a name. <b>Activate</b> replaces the
        file&rsquo;s <code>[slot]</code>/<code>[[slots]]</code> region with it — the whole plan,
        never a merge — and answers <b>restart required</b>; nothing here retunes a running radio.
        <b>Capture</b> stores the plan the file runs now.
      </p>
      {groups.hint ? <p className="n" style={{ marginTop: 6 }}>{groups.hint}</p> : null}

      {message ? (
        <div className={`notice ${message.kind === "ok" ? "ok" : "err"}`} style={{ marginTop: 10 }}>
          {message.kind === "ok" ? <CheckCircle2 size={16} /> : <AlertCircle size={16} />}
          <span>{message.msg}</span>
        </div>
      ) : null}

      {groups.groups.length > 0 ? (
        <ul className="group-list">
          {groups.groups.map((g) => {
            const active = g.matches_file;
            const running = g.matches_running;
            return (
              <li key={g.name} className={`group-row${active ? " active" : ""}`}>
                <div className="group-head">
                  <b className="mono">{g.name}</b>
                  <span className="chip"><b>{g.slots.length}</b> slot(s)</span>
                  <span className="chip">cycle <b>{g.cycle_ms}</b> ms</span>
                  {active ? <span className="badge teal">in the file</span> : null}
                  {running ? <span className="badge dim">armed</span> : null}
                </div>
                <div className="group-slots">
                  {g.slots.map((s, i) => (
                    <span key={i} className="chip">
                      <b>{s.name}</b> {s.protocol === "meshtastic" ? "MT" : "MC"} {freqMHz(s.freq_hz)} · SF{s.sf}
                    </span>
                  ))}
                </div>
                <div className="group-actions">
                  {active ? (
                    // A plan the file already runs has nothing to activate; a
                    // disabled button here reads as "one click away" and would
                    // sit under a badge that says it is already in the file.
                    <span className="chip"><CheckCircle2 size={12} /> this is the file&rsquo;s plan</span>
                  ) : (
                    <button
                      type="button"
                      className="btn primary sm"
                      disabled={disabled}
                      title="replace the file's scan plan with this one"
                      onClick={() => onActivate(g.name)}
                    >
                      <Power size={13} /> {busy === `activate:${g.name}` ? "Activating…" : "Activate"}
                    </button>
                  )}
                  {renaming?.name === g.name ? (
                    <>
                      <input
                        className="input sm"
                        value={renaming.to}
                        autoFocus
                        onChange={(e) => setRenaming({ name: g.name, to: e.target.value })}
                        aria-label={`new name for ${g.name}`}
                      />
                      <button
                        type="button"
                        className="btn ghost sm"
                        disabled={disabled || renaming.to.trim() === "" || renaming.to.trim() === g.name}
                        onClick={() => { onRename(g.name, renaming.to.trim()); setRenaming(null); }}
                      >
                        <CheckCircle2 size={13} /> Rename
                      </button>
                      <button type="button" className="btn ghost sm" onClick={() => setRenaming(null)}>Cancel</button>
                    </>
                  ) : (
                    <button
                      type="button"
                      className="btn ghost sm"
                      disabled={disabled}
                      onClick={() => setRenaming({ name: g.name, to: g.name })}
                    >
                      Rename…
                    </button>
                  )}
                  {confirmRemove === g.name ? (
                    <>
                      <span className="n">drop <b>{g.name}</b> from the file?</span>
                      <button
                        type="button"
                        className="btn ghost sm"
                        disabled={disabled}
                        onClick={() => { onRemove(g.name); setConfirmRemove(null); }}
                      >
                        Remove it
                      </button>
                      <button type="button" className="btn ghost sm" onClick={() => setConfirmRemove(null)}>Keep</button>
                    </>
                  ) : (
                    <button type="button" className="btn ghost sm" disabled={disabled} onClick={() => setConfirmRemove(g.name)}>
                      <Trash2 size={13} /> Remove
                    </button>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      ) : (
        <div className="empty" style={{ marginTop: 10 }}>
          <p>No stored plans yet. Capture the plan the file runs now, then edit a copy of it into a second plan.</p>
        </div>
      )}

      {/* Store under a name: one field, and the two actions differ only in what
          they store — the current draft, or the file's own plan. */}
      <div className="group-foot">
        <label className="n" htmlFor="group-name">Store as</label>
        <input
          id="group-name"
          className="input sm"
          placeholder={groups.groups.length === 0 ? "evening" : "name"}
          value={captureName}
          onChange={(e) => setCaptureName(e.target.value)}
          disabled={disabled}
        />
        <button
          type="button"
          className="btn"
          disabled={disabled || !rewritable || draftCount === 0}
          title="store the plan the file runs right now"
          onClick={() => { onCapture(name || `plan-${groups.groups.length + 1}`); setCaptureName(""); }}
        >
          <ShieldCheck size={13} /> Capture file&rsquo;s plan
        </button>
        <button
          type="button"
          className="btn primary"
          disabled={!canSave}
          title={
            !rewritable ? "this run has no config file to write"
            : name === "" ? "type a name for the plan"
            : !draftDiffers ? "the drafts are the file's own plan — nothing to store"
            : undefined
          }
          onClick={() => {
            // Drafts hold the same shape the group stores, so they are what is
            // saved when the operator wants a snapshot of the edited plan.
            void onSave(name, drafts.map((d) => ({ ...d })));
            setCaptureName("");
          }}
        >
          <Save size={13} /> {busy === `save:${name}` ? "Saving…" : "Save draft plan"}
        </button>
      </div>
      {fileDrafts.length > 0 && draftDiffers ? (
        <p className="n" style={{ marginTop: 6 }}>
          Saving stores the <b>drafts above</b> ({draftCount} slot(s)), not the file — capture the file&rsquo;s
          own plan with the other button.
        </p>
      ) : null}
    </section>
  );
}
