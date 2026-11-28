/** Typed client for the daemon's HTTP API. */

export class ApiError extends Error {
  status: number;
  code: string | undefined;
  constructor(status: number, message: string, code?: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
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
    throw new ApiError(res.status || 400, env.error ?? "request refused", env.code);
  }
  if (!res.ok) {
    throw new ApiError(res.status, env?.error ?? `HTTP ${res.status}`);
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
