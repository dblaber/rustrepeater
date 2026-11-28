/** Typed client for the daemon's HTTP API. */

export class ApiError extends Error {
  status: number;
  code: string | undefined;
  /** The parsed refusal body, when the daemon answered one — lets a caller
   * read a rejected plan's diff, per-slot views or warnings without a second
   * request. Never carries secrets: endpoints that do not serve secrets do
   * not produce any. */
  detail: unknown;
  constructor(status: number, message: string, code?: string, detail?: unknown) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.detail = detail ?? null;
  }
}

export interface Envelope {
  ok: boolean;
  data?: unknown;
  error?: string;
  code?: string;
  warnings?: string[];
}

async function raw(path: string, init: RequestInit, token: string | null): Promise<unknown> {
  const headers = new Headers(init.headers);
  headers.set("Accept", "application/json");
  if (token) headers.set("Authorization", `Bearer ${token}`);
  if (init.body != null && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  const res = await fetch(path, { ...init, headers });
  const text = await res.text();
  let json: unknown = null;
  try { json = JSON.parse(text); } catch { /* HTML body or plain text */ }
  if (res.status === 401) {
    // Any page can be the one that finds out. The shell listens and offers the
    // gate instead of a silent empty screen.
    window.dispatchEvent(new CustomEvent("rr:unauthorized"));
    throw new ApiError(401, "unauthorized");
  }
  const env = (json as Envelope | null) ?? null;
  if (env && env.ok === false) {
    throw new ApiError(res.status || 400, env.error ?? "request refused", env.code, json);
  }
  if (!res.ok) {
    throw new ApiError(res.status, env?.error ?? `HTTP ${res.status}`, undefined, json);
  }
  return json;
}

export async function get<T = unknown>(path: string, token: string | null): Promise<T> {
  const body = await raw(path, { method: "GET" }, token);
  return unwrap(body) as T;
}

export async function post<T = unknown>(path: string, body: unknown, token: string | null): Promise<T> {
  // A string body is always raw config (TOML); the daemon accepts either the
  // TOML itself or {"text": "..."}. Wrapping it here keeps one call shape.
  const text = typeof body === "string" ? JSON.stringify({ text: body }) : JSON.stringify(body ?? {});
  const init: RequestInit = {
    method: "POST",
    body: text,
    headers: { "Content-Type": "application/json" },
  };
  const parsed = await raw(path, init, token);
  return unwrap(parsed) as T;
}

/** The daemon wraps most replies as {ok, data}; unwrap that layer. */
function unwrap<T>(body: unknown): T {
  if (typeof body === "object" && body !== null && "data" in (body as Record<string, unknown>)) {
    return (body as Record<string, unknown>).data as T;
  }
  return body as T;
}


/* ── Views ─────────────────────────────────────────────────────────────── */

export interface SignalView {
  samples: number;
  rssi_last: number | null;
  rssi_min: number | null;
  rssi_max: number | null;
  snr_last: number | null;
  snr_min: number | null;
  snr_max: number | null;
  rssi_hist: number[];
}

export interface SlotRow {
  name: string;
  protocol: string;
  freq_hz: number;
  sf: number;
  bw_khz: number;
  cr: number;
  ldro: string;
  sync_word: number;
  preamble: number;
  dwell_ms: number;
  rx: number;
  tx: number;
  tx_ms: number;
  active: boolean;
  duty_used_ms: number;
  duty_budget_ms: number;
  signal: SignalView;
}

export interface Effective {
  fabric: boolean;
}

export interface Stats {
  rx: number;
  mc_raw: number;
  mc_dup: number;
  mc_fwd: number;
  dup: number;
  skip: number;
  relayed: number;
  tx_err: number;
  crc_err: number;
  budget_drops: number;
  slot_switches: number;
  neighbours: number;
  bridge_offer?: number;
  bridge_tx?: number;
  bridge_drop?: number;
}

export interface Status {
  version: string;
  radio: string;
  monitor: boolean;
  started: number;
  events: number;
  stats: Stats;
  slots: SlotRow[];
  duty: { used_ms: number; budget_ms: number };
}

export interface LogEvent {
  seq: number;
  ts: number;
  kind: string;
  line: string;
}

export interface Neighbour {
  id: string;
  proto: string;
  name: string | null;
  kind: string | null;
  heard: number;
  last_seen: number;
  rssi: number | null;
  snr4: number | null;
  lat: number | null;
  lon: number | null;
}

export interface PacketsPage {
  events: LogEvent[];
  cursor: number;
  truncated?: boolean;
}

export function wsUrl(token: string | null, since: number, n: number): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const params = new URLSearchParams();
  if (since > 0) params.set("since", String(since));
  params.set("n", String(n));
  if (token) params.set("token", token);
  return `${proto}//${window.location.host}/api/events?${params.toString()}`;
}


/* ── Slots (the scan plan as editable drafts) ─────────────────────────────── */

/** One slot as the editor holds it. Optional keys are absent when unset —
 * that is how a derived default (a sync word following the protocol, a dwell
 * derived from the airtime) survives an edit. */
export interface SlotDraft {
  name: string;
  protocol: string;
  freq_hz: number;
  bw_khz: number;
  sf: number;
  cr: number;
  preamble?: number;
  sync_word?: number;
  ldro?: string;
  dwell_ms?: number;
  radio?: string;
  duty_pct?: number;
}

/** The derived values a file cannot state: what the slot would arm with. */
export interface SlotEffective {
  preamble: string | null;
  derived_preamble: number;
  sync_word: string | null;
  derived_sync_word: string;
  ldro: string | null;
  derived_ldro: string;
  dwell_ms: number;
  airtime_128b_ms: number;
  airtime_preamble_ms: number;
  rx_window_ms: number;
  coverage_pct: number;
  blind: boolean;
}

export interface SlotView {
  index: number;
  primary: boolean;
  name: string;
  protocol: string;
  freq_hz: number;
  sf: number;
  bw_khz: number;
  cr: number;
  radio: string | null;
  duty_pct: number | null;
  draft: SlotDraft;
  effective: SlotEffective;
}

export interface SlotRadio { name: string; primary: boolean }

export interface SlotsData {
  source: string | null;
  rewritable: boolean;
  matches_running: boolean | null;
  is_fabric: boolean;
  note: string | null;
  radios: SlotRadio[];
  frame_bytes: number;
  cycle_ms: number;
  slots: SlotView[];
  /** Present on GET/POST; deliberately not re-typed — the /config page owns it. */
  effective?: unknown;
}

export interface SlotsPreview {
  changed: boolean;
  restart_required: boolean;
  matches_running: boolean | null;
  warnings: string[];
  new_toml: string;
  diff: string;
  slots: SlotView[];
  effective: unknown;
  note: string;
}

/** 400 cases carry the drafts' derived views and the diff in the refusal —
 * the same shape callers read on a successful preview. */
export interface SlotsErrorBody {
  ok?: boolean;
  error?: string;
  changed?: boolean;
  matches_running?: boolean | null;
  new_toml?: string;
  diff?: string;
  slots?: SlotView[];
}

export async function getSlots(token: string | null): Promise<SlotsData> {
  const body = await raw("/api/config/slots", { method: "GET" }, token);
  return unwrap(body) as SlotsData;
}

export async function postSlots(slots: SlotDraft[], token: string | null): Promise<SlotsPreview> {
  const body = await raw(
    "/api/config/slots",
    { method: "POST", body: JSON.stringify({ slots }) },
    token,
  );
  return unwrap(body) as SlotsPreview;
}
