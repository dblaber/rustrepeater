/** Typed client for the daemon's HTTP API. */

import { auth, noteUnauthorized } from "./authStore";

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

async function raw(path: string, init: RequestInit): Promise<unknown> {
  const headers = new Headers(init.headers);
  headers.set("Accept", "application/json");
  // The credential is the admin password the auth store holds, and nothing
  // else: one reader, so a request can never present something other than what
  // this browser signed in with — which is also what makes a refusal comparable
  // against `offered` below.
  const offered = auth.header();
  if (offered) headers.set("Authorization", offered);
  if (init.body != null && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  const res = await fetch(path, { ...init, headers });
  const text = await res.text();
  let json: unknown = null;
  try { json = JSON.parse(text); } catch { /* HTML body or plain text */ }
  if (res.status === 401) {
    // Any page can be the one that finds out. The store records the refusal
    // **against the credential this request carried**, and the shell renders the
    // gate from that fact: a 401 for a credential the store has since replaced
    // (a poll still in flight when the operator corrects a password) is a dead
    // request, not a reason to lock the page again.
    noteUnauthorized(offered);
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

export async function get<T = unknown>(path: string): Promise<T> {
  const body = await raw(path, { method: "GET" });
  return unwrap(body) as T;
}

export async function post<T = unknown>(path: string, body: unknown): Promise<T> {
  // A string body is always raw config (TOML); the daemon accepts either the
  // TOML itself or {"text": "..."}. Wrapping it here keeps one call shape.
  const text = typeof body === "string" ? JSON.stringify({ text: body }) : JSON.stringify(body ?? {});
  const init: RequestInit = {
    method: "POST",
    body: text,
    headers: { "Content-Type": "application/json" },
  };
  const parsed = await raw(path, init);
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
  /** The Meshtastic rebroadcast role this air plays: the slot's own `role` key
   * when it names one, else `[relay] role`. `null` for a MeshCore slot — MeshCore
   * has no device roles, so the daemon prints none there rather than a Meshtastic
   * default it would ignore. */
  role: string | null;
  /** Where `role` came from: this slot, or `[relay] role`. Null with `role`. */
  role_source: "slot" | "relay" | null;
  signal: SignalView;
}

/**
 * `GET /api/config/effective` — the whole armed plan: every default the daemon
 * derived, not just the keys the file wrote. The dashboard used to read only
 * `fabric` from it, which wasted the only endpoint that answers "what is this
 * run actually doing" (dwell, role, LBT, relay policy, channel hashes).
 */
/** `mqtt.format` — `"firmware"` puts Meshtastic-shaped binary protobuf on
 * `<root>/2/e/…` (the official-client shape); `"json"` is this daemon's own
 * one-document-per-line JSON rows. */
export type BusFormat = "firmware" | "json";

/** Frames the shape in use could not put on the bus, by reason — `meshcore`,
 * `no_gateway_id`, `no_channel_name`, `no_ciphertext`, `not_decrypted`,
 * `ring_wrap`. **Sparse**: a reason that has not happened is absent, not zero,
 * because `meshcore: 0` would read as a claim that no MeshCore air was scanned. */
export type BusSkips = Record<string, number>;

/** Every key the **file** writes, verbatim. `null`/absent means the file does
 * not state the key and the build's default is what the run gets, so the page
 * shows the derived value from [`BusNow`] beside whether the file says it.
 *
 * A read side with no secret: `url` is the parsed `mqtt://host:port` (or
 * `{unparseable: true}`, which is a refusal waiting at startup), never the
 * file's text, and `password` is only ever a presence and a length.
 *
 * The bus is per airframe, so the two slices are nested objects with the same
 * shape the write body takes: the broker keys (`url`, `username`, `password`,
 * `password_env`) and `topic_root`/`client_id` for both, plus Meshtastic's own
 * `encryption` and `gateway_id`. */
export interface MqttAirSlice {
  topic_root?: string;
  client_id?: string;
  /** This protocol's broker — the one the page writes. Absent means the airframe
   * inherits the shared `[mqtt] url`, which a one-broker file still holds. */
  url?: string | { unparseable: boolean };
  username?: string;
  /** Presence and length, never the value; `null` when the slice stores none. */
  password?: { set: boolean; len: number } | null;
  password_env?: string;
  /** This protocol's connection tunables. Absent means the slice inherits
   * `[mqtt]`'s; `mqtt_effective` answers what the session will actually use. */
  qos?: number;
  keepalive_s?: number;
  status_interval_s?: number;
  metrics_interval_s?: number;
  /** Meshtastic only. */
  encryption?: boolean;
  /** Meshtastic only — the node id the `2/e/` topics end with. */
  gateway_id?: string;
  /** MeshCore only — the `[mqtt.meshcore.corescope]` sub-table as the file
   * states it. Absent when the file has no sub-table. */
  corescope?: CoreScopeFile;
}

/** The file's `[mqtt.meshcore.corescope]` sub-table, as `mqtt_view` answers
 * it: only what the file states, never the resolved fallbacks. */
export interface CoreScopeFile {
  enabled?: boolean;
  region?: string;
  observer_id?: string;
  origin?: string;
  status_interval_s?: number;
  client_id?: string;
}

/** The file's `[mqtt]` table.
 *
 * **A broker is per protocol.** `meshtastic` and `meshcore` are the two places a
 * page sets one: each carries its own `url`, credential and connection
 * tunables. The top-level `url`/`username`/`password`/`qos`/… below are what an
 * existing file holds and both sessions still inherit when their slice says
 * nothing — read-only here, because `POST /api/config/mqtt` no longer writes
 * them. */
export interface MqttFile {
  enabled?: boolean;
  /** The shared default only: what a protocol with no `url` of its own dials. */
  url?: string | { unparseable: boolean };
  host?: string;
  port?: number;
  username?: string;
  password?: { set: boolean; len: number } | null;
  password_env?: string;
  qos?: number;
  keepalive_s?: number;
  status_interval_s?: number;
  metrics_interval_s?: number;
  /** MeshCore rows only: decoded text in the JSON rows. */
  plaintext?: boolean;
  meshtastic?: MqttAirSlice;
  meshcore?: MqttAirSlice;
}


/** Both airframes' file slices, the order the daemon serves them. */
export type MqttFileAir = { meshtastic: MqttAirSlice; meshcore: MqttAirSlice };

/** A row about the bus. `/api/status`'s `mqtt` describes the **run**; the two
 * previews from `POST /api/config/mqtt` describe **the file**, where
 * `configured` means "the file asks for a bus" and `connected` is false because
 * a file has no socket — and whose `note` says exactly that.
 *
 * `configured` and `connected` are two fields and not one badge, because a file
 * with no `[mqtt]` and a broker that refuses a CONNACK both publish nothing and
 * only the first is finished. */
export interface BusNow {
  configured: boolean;
  connected: boolean;
  note?: string;
  /** `host:port`. */
  broker?: string;
  client_id?: string;
  /** Includes the per-radio level a `[[radios]]` fabric inserts, so this is the
   * root rows actually go to, not the one in the file. */
  topic_root?: string;
  qos?: number;
  keepalive_s?: number;
  status_interval_s?: number;
  metrics_interval_s?: number;
  /** Whether decoded message text goes on the bus — the one field that changes
   * what leaves the building, so it is stated rather than implied. */
  plaintext?: boolean;
  /** The bus shape: `"firmware"` is a binary `ServiceEnvelope` per heard
   * Meshtastic frame on `<root>/2/e/…`, `"json"` is this daemon's own rows. */
  format?: BusFormat;
  /** Firmware's `encryption_enabled`: on puts frames up as the ciphertext they
   * arrived with, off publishes only a frame this daemon could open. */
  encryption?: boolean;
  /** The node id the uplink topics end with. Absent is a real answer with a
   * consequence: a firmware-shaped run with no gateway publishes no frames. */
  gateway?: string | null;
  /** Unix seconds of the current connection; absent while nothing is up. */
  since_epoch?: number;
  /** PUBLISHes written to the broker's socket — not a rate, not what the broker
   * forwarded, and not acknowledged unless `[mqtt] qos = 1`. */
  publishes?: number;
  /** Why nothing is publishing, including the reconnect delay being slept. */
  last_error?: string;
  /** Frames this run holds that the shape in use cannot carry, by reason.
   * **Sparse**: a reason that has not happened is absent, not zero. */
  skipped?: BusSkips;
  /** A preview only: one topic this shape would publish. */
  example_topic?: string | null;
  /** A preview only, and a sentence rather than a count, because `publishes` is
   * a number on `/api/status` and one name with two types is how a dashboard
   * starts printing `NaN`. */
  publishes_note?: string;
  /** Where the credential comes from: `[mqtt] password`, an env var's **name**,
   * or nowhere. Never the value. */
  password_source?: string;
}

/** The `[mqtt]` values the page sends. Every key is optional: a field that is
 * absent keeps the file's value, which is how a password already in the file
 * stays alone. `password: ""` removes it.
 *
 * **A broker is per protocol**, so the body has exactly two places a broker key
 * goes: `meshtastic` and `meshcore`. The top level carries the two switches that
 * really are one decision for the whole bus — `enabled` and `plaintext`. A body
 * that names `url`, `password`, `qos` or the rest at the top is refused with the
 * per-protocol key it moved to. */
export interface MqttWrite {
  enabled?: boolean;
  /** MeshCore rows only: decoded text in the JSON rows. */
  plaintext?: boolean;
  meshtastic?: MqttAirWrite;
  meshcore?: MqttAirWrite;
}

/** One broker: the address it dials, the credential it dials with, the tree it
 * writes and that connection's four tunables. */
export interface MqttAirWrite {
  topic_root?: string;
  client_id?: string;
  /** This protocol's broker. `""` removes it and the protocol inherits the
   * shared `[mqtt] url` a one-broker file holds. */
  url?: string;
  username?: string;
  /** Write-only. `""` removes it. */
  password?: string;
  password_env?: string;
  /** 0 or 1, for this session's publishes only. */
  qos?: number;
  keepalive_s?: number;
  status_interval_s?: number;
  metrics_interval_s?: number;
  /** Meshtastic only. */
  encryption?: boolean;
  /** Meshtastic only; `""` removes the override. */
  gateway_id?: string;
  /** MeshCore only — the `[mqtt.meshcore.corescope]` sub-table. */
  corescope?: CoreScopeWrite;
}

/** A CoreScope write. Every key is optional: absent keeps the file's
 * value; `""` removes `observer_id` / `origin` / `client_id` so the
 * daemon's fallback answers again. */
export interface CoreScopeWrite {
  enabled?: boolean;
  region?: string;
  observer_id?: string;
  origin?: string;
  status_interval_s?: number;
  client_id?: string;
}

/** What every config write answers about the daemon's **own** reload, beside
 *  `changed` / `restart_required` / `matches_running`.
 *
 *  A write that moved the file parks the same cooperative restart
 *  `POST /api/restart` parks: the scan loop leaves through its normal exit (state
 *  flush, MQTT good-bye) and the process re-execs on the file it just got. So the
 *  write and the reload are one action, and `restarting` is the daemon saying it
 *  is doing it rather than telling the operator to ask again.
 *
 *  `false` is three different facts — nothing changed, the caller asked to stage
 *  (`"restart": false`), or a `[[radios]]` fabric refuses to re-exec a process
 *  that serves every radio — and it is the case where a page keeps its own
 *  restart control. Absent means the daemon predates the field; treat it as
 *  `false`. */
export interface ReloadAnswer {
  restarting?: boolean;
}

/** What `POST /api/config/mqtt` did. */
export interface MqttWriteResult extends ReloadAnswer {
  /** The path the route wrote, or null when it wrote nothing (a no-op, or a run
   *  started from no file). It is a path, not a boolean — the field used to be
   *  typed as one, which the chips ignored and the prose repeated. */
  written: string | null;
  backup?: string;
  changed: boolean;
  restart_required: boolean;
  matches_running: boolean;
  diff?: string;
  new_toml?: string;
  warnings?: string[];
  /** The route's one-line caveat when it has one — a gateway id it could not
   * resolve, a file that differs from the run. Absent when there is nothing to
   * add to what the other fields already say. */
  note?: string;
  /** The run's two rows — unchanged, because the write does not touch them. */
  bus_now?: { meshtastic: BusNow; meshcore: BusNow };
  mqtt_file: MqttFile;
  /** What the file will arm once a restart picks it up, per airframe. */
  effective: { meshtastic: BusNow; meshcore: BusNow };
}

/** `effective.position` — the file's `[position]` table, with the values the
 * daemon derives from it. Coordinates are degrees, which is a unit, not text
 * the page formats itself. */
export interface PositionFileView {
  enabled: boolean;
  lat: number | null;
  lon: number | null;
  alt_m: number | null;
  interval_s: number;
  /** The interval actually on air: max(configured, 21960 s). */
  effective_interval_s: number;
  interval_floor_s: number;
  /** What the picker may offer (3 h) and what the route accepts (1 s), which are
   * different numbers, and neither is `interval_floor_s`: a value under the floor
   * is writable and is lifted to it on air. Optional on an older daemon. */
  interval_min_s?: number;
  interval_route_min_s?: number;
  interval_max_s?: number;
  interval_default_s?: number;
  precision_bits: number;
  slot: string | null;
  slot_resolved: string | null;
  fixed: boolean;
  meshcore_note: string;
}

/** One **named identity entity** a slot can carry. The config can declare many
 * (`[[identities]]`); legacy `[mc_advertise]`/`[nodeinfo]`/`[position]` tables
 * merge in as the implicit ids `"mc_advertise"`/`"nodeinfo"`/`"position"`. A
 * slot references one by `id`; `slot` here is the resolved carrier, read-only. */
export interface IdentityEntity {
  id: string;
  kind: "mc_advertise" | "nodeinfo" | "position";
  enabled: boolean;
  // mc_advertise
  name?: string | null;
  /** MeshCore advert type (`repeater`|`chat`); served as `type` on the wire. */
  adv_type?: string;
  // nodeinfo
  long_name?: string | null;
  short_name?: string | null;
  name_from_device?: boolean;
  // position (singleton)
  lat?: number | null;
  lon?: number | null;
  alt_m?: number | null;
  precision_bits?: number;
  effective_interval_s?: number;
  interval_floor_s?: number;
  // shared
  key: string | null;
  interval_s: number;
  interval_min_s?: number;
  interval_route_min_s?: number;
  interval_max_s?: number;
  interval_default_s?: number;
  slot?: string | null;
  /** The key file's node id (`!xxxxxxxx` for Meshtastic, three bytes' hex for
   * MeshCore), read-only and served **only when the key file exists** — null
   * (or absent) means no usable key yet, never "no identity". A GET never
   * creates a key; `POST /api/config/identities` with `action: "generate"` is
   * the one that makes it. */
  node_id?: string | null;
  /** The public key in hex — public bytes every peer already holds, never the
   * seed. Same null rule as `node_id`. */
  public_key?: string | null;
}

export interface Effective {
  device: { name: string; node_id: string | null };
  radios: string[];
  fabric: boolean;
  monitor_only: boolean;
  /** The daemon's authoritative run mode, when it serves the field. */
  run_mode?: RunMode;
  /** Whether this listener asks for the admin password at all — the daemon's own
   * `has_credential()`. The sign-in gate is armed from this fact, and so is the
   * first-run checklist's credential step: a loopback bench that arms no password
   * has no credential to make a chore of. */
  authenticated: boolean;
  slots: EffectiveSlot[];
  /** What the run armed; a channel write is a file write, so this is the table
   * being replaced once a key edit answers `restart_required`. */
  channels: EffectiveChannel[];
  /** The same facts read from the file on disk — what the editor must show,
   * because the key edit already wrote the file. Null with no file to read. */
  channels_file: ChannelRow[] | null;
  /** The file's `[mqtt]` table for the same reason: the bus edit writes the
   * file, so the form is the file's, not the run's. Null with no file. */
  mqtt_file?: MqttFile | null;
  scan: string;
  cad: EffectiveCad | null;
  /** The published default keys this run arms for RX, one half per airframe.
   * Beside `channels`, never inside it. */
  default_channel?: DefaultChannel;
  coverage: { cycle_ms: number; frame_bytes: number } | null;
  role: string;
  /** The picker rows for a slot's `role`: what the daemon accepts, with the
   * firmware behaviour each one buys. `role` above is the fallback a slot that
   * names none takes. */
  role_choices: Array<{ name: string; note: string }>;
  backoff_ms: number | null;
  rx_timeout_s: number;
  lbt: boolean;
  lbt_force_ms: number;
  /** Seconds. A number, not the daemon's `Duration` debug shape. */
  duty: { budget_pct: number; window_s: number };
  mc_relay: {
    /** Three-state: `null` is the key absent — relaying is **on by default**
     * (dormant until a MeshCore identity resolves the stamp), `true` arms it,
     * `false` turns it off. */
    enabled: boolean | null;
    /** Resolved: any MeshCore slot relays (its own `relay` when it names one,
     * else the plan-wide default). Optional because a daemon older than the
     * field omits it — read this, not `enabled`, or a slot opt-in reads "off". */
    active?: boolean;
    /** Resolved: egress options summed over the relaying MeshCore slots. `0`
     * with `active: true` is a relay with nowhere to leave. */
    egress?: number;
    same_slot: boolean;
    contention: boolean;
    max_hops: number;
    path_hash: string | null;
    /** Bytes per flood-path entry this node declares when it originates a
     * flood (adverts, `/tx` texts). Optional: a daemon older than the
     * field omits it, and the page keeps the row read-only. */
    path_hash_size?: number;
    /** The sizes `POST /api/config/mc_path_size` accepts, as the daemon
     * serves them. Absent on a daemon older than the field. */
    path_hash_size_choices?: Array<{ size: number; note: string }> | null;
  } | null;
  mc_advertise: McAdvertiseView | null;
  /** The Meshtastic twin of `mc_advertise`: `[nodeinfo]`, the signed `User`
   * broadcast. Optional because a daemon older than that table omits it. */
  nodeinfo?: NodeInfoView | null;
  /** `[position]`, as the file states it plus what the daemon derives: the pair
   * in degrees, the interval that actually goes on air and the slot it leaves
   * from. Optional because an older daemon omits the table entirely. */
  position?: PositionFileView | null;
  /** `[mc_advertise]` / `[nodeinfo]` / `[position]` **as the file on disk has
   * them** — what the next start will arm. The three keys above are what this run
   * armed, and an identity write only moves the file, so every editable field
   * (the cadence, `enabled`, the names) is read from this half; the armed half is
   * only ever shown as "running now". Null with no file, or one that no longer
   * parses — which the page says, rather than filling in the armed values and
   * implying they were just written. Same convention as `channels_file`. */
  mc_advertise_file?: McAdvertiseView | null;
  nodeinfo_file?: NodeInfoView | null;
  position_file?: PositionFileView | null;
  /** The named identity entities the file declares (legacy tables included as
   * their implicit ids). This is what the editor reads; the three singleton
   * keys above stay for older clients. */
  identities?: IdentityEntity[] | null;
  bridge: {
    enabled: boolean;
    mt_shift: boolean;
    mc_shift: boolean;
    mt_require_channel: boolean;
  } | null;
  server_port: number;
  web_listen: string | null;
  state_path: string;
}

/** One entry of `GET /api/config/effective`'s `slots`: the armed values, with
 * the derived ones (dwell, preamble, sync word, and the coverage model's
 * airtime/window) resolved to numbers rather than left as "unset". */
export interface EffectiveSlot {
  name: string;
  protocol: string;
  freq_hz: number;
  bw_khz: number;
  sf: number;
  cr: number;
  ldro: string;
  preamble: number;
  /** Hex text, as the radio programs register 0x0740. */
  sync_word: string;
  dwell_ms: number;
  duty_pct: number;
  /** Per-slot Meshtastic role, as `/api/status` names it; null for MeshCore. */
  role: string | null;
  role_source: "slot" | "relay" | null;
  /** Resolved MeshCore forwarding: the slot's own `relay` key when it names
   * one, else `[mc_relay] enabled`. Null for a Meshtastic slot — their
   * forwarding is `[relay] role`'s business. */
  relay: boolean | null;
  relay_source: "slot" | "mc_relay" | null;
  airtime_128b_ms: number;
  /** `dwell − airtime`: 0 means this slot cannot receive the modelled frame. */
  window_ms: number;
  coverage_pct: number;
}

/** The two airframes a channel belongs to. */
export type ChannelProtocol = "meshtastic" | "meshcore";

/** Everything the API reveals about a channel key: whether it decodes, the
 * decoder's own words if it does not, and how long it is. Never the value —
 * no endpoint serves a key in any encoding, including the one that writes it. */
export interface ChannelKey {
  ok: boolean;
  error: string | null;
  /** 16 or 32; null when the key does not decode. */
  bytes: number | null;
  /** Meshtastic only: the file holds a **one-byte short PSK**, which is
   * firmware's published key #n (`AQ==` is #1) rather than a secret this daemon
   * holds — the bytes are public and the index is the whole configuration. */
  psk_index?: number | null;
  /** MeshCore only: `hashtag-sha256` when the row holds **no key** because a
   * `#hashtag` channel's key is derived from its name. Anyone who can guess the
   * name can read it, so the row says what a missing key here actually means. */
  derived?: string | null;
  /** Meshtastic built-in row only: the key ships in firmware (PSK #1) rather
   * than in the config file, so there is no file value behind it. */
  builtin?: boolean;
  /** What was done to the key to make it usable. The on-air hash is computed
   * over the result, which is not the hash of the bytes that were typed, so this
   * sentence has to be shown rather than summarised away. */
  note?: string | null;
}

/** One half of `Effective.default_channel`: a channel key that ships in the
 * firmware, so arming it for RX is a receiver's decision and not a break-in.
 * `bytes` is a length and `hash` is what every frame header already carries —
 * no endpoint serves either key. */
export interface BuiltinChannel {
  armed: boolean;
  /** `false` when the file's own row *is* this key: the operator named it, so
   * their row is the label and this object says it is not a second row. */
  builtin: boolean;
  name: string;
  /** The hash this key produces where the channel is unnamed: `02` (Meshtastic)
   * and `11` (MeshCore). A *named* Meshtastic channel that kept PSK #1 stamps a
   * different hash — the public `LongFast` channel is `08`. */
  hash: string;
  /** Meshtastic only: the published short-PSK index, 1. */
  psk_index?: number;
  bytes: number;
  source: string;
  /** Always `false`: this daemon does not stamp air with a key nobody chose. */
  is_tx_default: boolean;
  note: string;
}

/** The published default keys of each airframe, armed for RX and served
 * **beside** `Effective.channels` rather than inside it. The unnamed defaults
 * stay RX-only; Meshtastic's explicit TX row is the separate built-in
 * `LongFast` row in `channels`. Both are switched by `[relay] default_channel`,
 * not by a channel write. */
export interface DefaultChannel {
  armed: boolean;
  meshtastic?: BuiltinChannel;
  meshcore?: BuiltinChannel;
}

/** One armed channel, as `GET /api/config/effective` answers it. `hash` is the
 * two hex digits every frame header carries — public air, not key material —
 * and is null exactly when the key will not decode. */
export interface ChannelRow {
  protocol: ChannelProtocol;
  name: string;
  /** Position in its table: `[channel]` is always 0, `[[mc_channels]]` is file
   * order. `-1` for a built-in row, which has no file position. Paired with
   * `protocol` it addresses the row for a write. */
  index: number;
  hash: string | null;
  key: ChannelKey;
  /** The row a send signs with: Meshtastic's configured `[channel]`, or
   * MeshCore's `mc_channels[0]`. A fact about file order, not a setting. */
  is_tx_default: boolean;
  /** True when this row ships in firmware rather than the config file: the
   * explicit Meshtastic `LongFast` public egress (hash `08`). No editor can
   * write it, and it only appears while `[relay] default_channel` arms it. */
  builtin?: boolean;
  /** Gap 10: a Meshtastic channel is AES-CCM rather than AES-CTR. It changes
   * both the hash the row answers (`^0xAE`) and the cipher, so the editor must
   * show it instead of inferring it. Absent on a MeshCore row (no AEAD). */
  use_aead?: boolean;
}

/** The name this type had before `hash` became nullable and `key`/`index`/
 * `is_tx_default` arrived. Same object; kept so existing readers stay honest. */
export type EffectiveChannel = ChannelRow;

export interface EffectiveCad {
  symbols: number[];
  cycle_ms: number;
  shortest_preamble_ms: number;
  fits: boolean;
  report: string;
}

export interface Stats {
  rx: number;
  mc_raw: number;
  mc_dup: number;
  mc_fwd: number;
  dup: number;
  skip: number;
  /** Relays this run queued and then withdrew because another node put the
   * packet on air first (`role = client`). `relayed + relay_cancelled` is every
   * relay decision this run made, so the TX card's numbers reconcile with what
   * was heard; `dup` alone does not, because a duplicate takes a queued transmit
   * away rather than only failing to add one. Absent from a daemon older than it,
   * which counted the hearing but not the withdrawal. */
  relay_cancelled?: number;
  relayed: number;
  tx_err: number;
  crc_err: number;
  /** Header-only subset of `crc_err`; absent on an older daemon. */
  hdr_err?: number;
  budget_drops: number;
  slot_switches: number;
  neighbours: number;
  bridge_offer?: number;
  bridge_tx?: number;
  bridge_drop?: number;
}

/**
 * What this run's MQTT publisher has told the daemon about **its own
 * connection** — the mirror of `server::BusView`.
 *
 * `configured` and `connected` are two fields and not one badge, because
 * "the file has no `[mqtt]`" and "the broker is refusing us" both publish
 * nothing and only the first is finished. They are pushed by the publisher
 * thread itself (CONNACK, failed connect, clean disconnect), so this is what
 * the thread knew, not what the config asked for.
 *
 * `publishes` counts PUBLISH frames whose write to the broker's socket
 * succeeded since this run started — **not** frames the broker acknowledged
 * (the default `[mqtt] qos` is 0, which acknowledges nothing). `last_error`
 * survives a reconnect on purpose: the question after a green badge is still
 * *what was wrong*. Nothing here can carry a credential — `[mqtt]`'s only
 * secret is the name of an environment variable, and no web credential appears
 * in this shape at all.
 */
export interface BusView {
  configured: boolean;
  connected: boolean;
  /** `host:port`, absent when no connection has reported one. */
  broker?: string;
  client_id?: string;
  /** Includes the per-radio level a `[[radios]]` fabric inserts, so this is the
   * root the rows actually went to — not the one in the file. */
  topic_root?: string;
  qos: number;
  /** Whether decoded message text is on the bus. The one field here that
   * changes what leaves the host, so the page says it rather than leaving it
   * implicit. */
  plaintext: boolean;
  /** Unix second the **current** connection began; absent while nothing is
   * connected, and reset by a reconnect, because an uptime over two sockets is
   * not an uptime. */
  since_epoch?: number;
  publishes: number;
  /** Why nothing is publishing, in the daemon's own words, including the
   * reconnect delay it is actually sleeping. Absent while it is publishing. */
  note?: string;
  /** The last connect or CONNACK failure. Kept **through** a successful
   * reconnect on purpose: after a green badge the question is still what was
   * wrong. */
  last_error?: string;
  /** The payload shape on the wire: `"firmware"` is a Meshtastic client's
   * binary `ServiceEnvelope` under `<root>/2/e/…`, `"json"` is this daemon's
   * own documents. Optional because a daemon older than it answers nothing. */
  format?: BusFormat;
  /** Whether an encrypted Meshtastic frame goes up as the ciphertext it was
   * heard with — firmware's `encryption_enabled` switch. */
  encryption?: boolean;
  /** The gateway id the envelope rows carry, which is also the node id in
   * their topic. Absent means a run that cannot name itself and therefore
   * publishes nothing on `2/e/`. */
  gateway?: string;
  /** Frames this daemon holds that the shape in use cannot carry, by reason.
   * **Sparse**: a reason that has not happened is absent, not zero. */
  skipped?: BusSkips;
}

/** The two airframes the bus carries one session each. Named here so the pages
 * that render per-airframe rows cannot disagree about the pair. */
export const BUS_AIRS = ["meshtastic", "meshcore"] as const;
export type BusAirName = (typeof BUS_AIRS)[number];

/** What this process is running, in the daemon's own words. The sidebar keys on
 * this one field: `monitor`/`survey` two lines down are the older pair and can
 * disagree with themselves while a scan is closing its window. */
export type RunMode = "run" | "monitor" | "survey" | "spectrum";

/** The rustmesh family this binary links (operator ask, 2026-12-20: the
 * library's version/hash beside the daemon's; the 2026-12-21 follow-up keeps
 * the version visible and puts full hashes in an About dialog). Null facts
 * inside are unknown, the same contract as `BuildInfo.commit`/`tag`. */
export interface LibsView {
  name: string;
  /** The resolved rustmesh package version, e.g. `0.1.0`. */
  version?: string | null;
  /** `git` for the published dependency, `workspace` for this repository's
   * path dependencies, `registry` for a crates.io row. */
  source?: "git" | "workspace" | "registry" | "other" | null;
  tag?: string | null;
  commit?: string | null;
  commit_full?: string | null;
}

/** The build facts `/api/status`, `GET /` and both websocket handshakes carry.
 * Nulls are unknown, never "no value"; absent fields mean a daemon older than
 * the field. */
export interface BuildInfo {
  version?: string;
  /** Short hash of the commit this binary was built from, stamped at build
   * time. `null` — and absent on a daemon older than the field — is
   * **unknown, never "no commit"**: the build could not record one (a
   * container context with no git and no build arg), it is not a statement
   * that the binary has no commit. */
  commit?: string | null;
  /** The full recorded commit hash, when the build knew one. */
  commit_full?: string | null;
  /** The release tag, present only when the built commit is *tagged*; `null`
   * means this build is not a tagged release, whatever `version` says.
   * Absent on a daemon older than the field. */
  tag?: string | null;
  /** Unix time the build script ran. A page must not substitute its own clock. */
  built_epoch?: number | null;
  /** The rustmesh tree this binary links. `null` — and absent on a daemon
   * older than the field — means the build recorded no rustmesh package. */
  libs?: LibsView | null;
}

export interface Status extends BuildInfo {
  version: string;
  radio: string;
  /** Absent from a daemon older than it — a page must not read a missing mode
   * as `run`. */
  mode?: RunMode;
  monitor: boolean;
  survey?: boolean;
  spectrum?: boolean;
  started: number;
  /** The event cursor, including every line a restored `[state]` tail carried
   * in from earlier runs. A "this run" number must read `events_this_run`. */
  events: number;
  /** Events this process has pushed — the number a "this run" caption wants.
   * Absent from a daemon older than it, which only answered the cursor. */
  events_this_run?: number;
  stats: Stats;
  slots: SlotRow[];
  /** The two scheduled identity frames this run puts on air. Optional because a
   * daemon older than the block omits it; absent is not "both are off". */
  identity?: IdentityView;
  /** What the transport (USB adapter / sim board) last said about itself,
   * pushed by the scan loop at every transition it observes. A daemon whose
   * adapter was unplugged must not look *connected*: `state` is `"up"` or
   * `"lost"`, `last_error` survives a successful reconnect, and `note` says
   * what the loop is doing about it. Optional because a daemon older than
   * the block omits it; absent reads as "unknown", never as "up". */
  radio_link?: RadioLink;
  /** The config file and this process. `pending: true` means an edit is written
   * to the file and this run has not loaded it yet — from a dashboard write that
   * could not reload (a `[[radios]]` fabric refuses it) or from an edit made in a
   * terminal, which no route ever saw. `null`/absent is **unknown, not no**: a
   * run started with no file has nothing to compare, and neither has a file that
   * could not be read this instant. `path` is a path, never contents. */
  config?: { path?: string | null; pending?: boolean | null };
  /** The bus publisher's self-report, **per airframe**: the bus is one table
   * but two sessions and two topic trees, so one row for "the bus" cannot
   * answer for both. Optional for the same reason `mqtt` used to be: a daemon
   * older than it answers nothing, and "no `[mqtt]`" is not something the page
   * may infer from a field that was never sent. */
  mqtt?: { meshtastic: BusView; meshcore: BusView };
  duty: { used_ms: number; budget_ms: number };
  /** Unix second the daemon stamped this answer. A countdown measured against a
   * clock the daemon never saw drifts with the browser: `identity.next_epoch`
   * and the RX-lamp comparison are both computed on the daemon's clock, so where
   * this is present it wins over `Date.now()`. */
  now?: number;
}

/** What the scan loop last observed about the **transport** — the USB
 * adapter (or simulated board) behind the radio. Pushed at every transition
 * it actually observes (up → lost → reconnected), never inferred by a
 * reader; `last_error` survives a successful reconnect, so a board that
 * flapped overnight is still visible in the morning. */
export interface RadioLink {
  state: "up" | "lost";
  /** Unix second the current state began. */
  since_epoch: number;
  /** Why the link went down, when it is down: the transport error's own
   * words. Kept through a reconnect. */
  last_error?: string;
  /** Reconnects tried and failed since the link was lost; `0` while up. */
  reconnect_attempts: number;
  /** What the loop is doing about it, in words — absent while up. */
  note?: string;
}

/** Every passive mode is receive-only, not just the literal `monitor` mode.
 * The mode field is authoritative; the boolean flags are fallbacks for an
 * older daemon that did not serve it. */
export function isReceiveOnly(status: Status | null | undefined): boolean {
  return status?.monitor === true
    || status?.mode === "survey"
    || status?.mode === "spectrum"
    || status?.survey === true
    || status?.spectrum === true;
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
  /**
   * Where this node said it is, **degrees × 1e-6** — the unit the daemon's state
   * file stores, both airframes converted into it on the way in. Nothing in the UI
   * plots these: the same row carries `lat`/`lon` in degrees (`NodeInfo`), and a
   * consumer that divided by 1e6 itself would be one unit away from a marker
   * 100 000× off the coast. They are here because the row is the daemon's row.
   */
  lat_e6?: number | null;
  lon_e6?: number | null;
  /**
   * Relays that carried the *last* frame we heard from this node: 0 is our own
   * antenna hearing the node itself (Meshtastic `hop_limit == hop_start`, a
   * MeshCore advert with no flood path), anything above is somebody else's copy.
   *
   * `null` is a third state and not a zero: no frame from that node carried a hop
   * count we could read. `undefined` is a fourth — a daemon older than these
   * fields, which simply omits them.
   */
  hops: number | null | undefined;
  /** Unix time of the last zero-relay hear; 0 = this node has never been direct. */
  direct_seen: number | undefined;
}

export interface PacketsPage {
  events: LogEvent[];
  cursor: number;
  truncated?: boolean;
}

export function wsUrl(since: number, n: number): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const params = new URLSearchParams();
  if (since > 0) params.set("since", String(since));
  params.set("n", String(n));
  return `${proto}//${window.location.host}/api/events${withCredential(params.toString())}`;
}

/**
 * A WebSocket handshake cannot set a header, so the credential rides in the
 * query — the one form the daemon accepts, and only on a request that asks to
 * upgrade. It is the admin password as the base64 Basic value the auth store
 * holds (`auth=`), appended to whatever the caller already asked for.
 */
function withCredential(query: string): string {
  const held = auth.query();
  if (!held) return query ? `?${query}` : "";
  return query ? `?${query}&${held}` : `?${held}`;
}


/* ── Snoop (every frame the receiver heard, as fields) ────────────────────── */

/**
 * One row of the snoop ring: one frame the radio heard, with the two facts that
 * answer "where did this come from" (`slot`, and `channel` or `channel_hash`)
 * kept separate from what it carried.
 *
 * Optional keys are **absent** rather than null when the frame did not carry
 * them, so `undefined` is the normal case — and `text` exists only where an
 * armed channel actually opened the frame. A row with `decoded: false` is the
 * record of hearing something nobody here can read, which is a different fact
 * from hearing nothing at all.
 */
export interface SnoopEntry {
  seq: number;
  ts: number;
  protocol: "meshtastic" | "meshcore" | string;
  slot: string;
  /** The semantic bucket the daemon filed this frame under — `text`,
   * `position`, `nodeinfo`, `telemetry`, `routing`, `traceroute`, `waypoint`,
   * `admin`, `packet` (a decoded packet no narrower bucket names), `advert` or
   * `frame` (heard, not decoded far enough to say). Only `text` means plaintext
   * was opened: a decoded position packet is `position`, not `text`. */
  kind: string;
  decoded: boolean;
  dup: boolean;
  len: number;
  channel?: string;
  channel_hash?: number;
  from?: string;
  to?: string;
  id?: string;
  portnum?: number;
  /** The protocol's own name for the frame, exactly as the daemon's decoder
   * spells it: a Meshtastic firmware port name (`TEXT_MESSAGE_APP`,
   * `POSITION_APP`, `TELEMETRY_APP`, …) or a MeshCore frame type
   * (`GRP_TXT`, `ADVERT`, …). Absent when the frame was not decoded far enough
   * to name one, so this is the fact to label a packet with — never assumed. */
  packet?: string;
  /** The daemon's one-line summary of what this frame carries, for rows whose
   * content is not `text` (a position, a telemetry sample). It is a summary,
   * not the payload: `text` is the only field that holds opened plaintext. */
  preview?: string;
  text?: string;
  name?: string;
  path?: string;
  /** MeshCore unicast only (`REQ`/`RESPONSE`/`TXT_MSG`/`PATH`): the two
   * addressing bytes the payload carries in the clear before its MAC and
   * encrypted data. They are **hashes**, each a node's public-key prefix, so
   * they name a peer only against an identity the daemon has seen; a repeat of
   * the same byte across two frames is the only claim a passive listener can
   * make. Absent for every other frame type. */
  mc_dest_hash?: number;
  mc_src_hash?: number;
  /** Airframe-specific, so it is labelled where it is read, never assumed:
   * Meshtastic — the header's remaining ttl budget (`hop_limit`); the packet
   * has travelled `hop_start - hops` relays from its origin.
   * MeshCore — the flood path's entry count, i.e. the relays that carried it
   * (0 = the origin transmitted directly). */
  hops?: number;
  /** Meshtastic header field: the ttl budget the frame was sent with
   * (`hop_start`). MeshCore frames carry no start and are absent here. */
  hop_start?: number;
  route?: string;
  /** Absent when `GetPacketStatus` failed — a failed read is not a 0 dBm sample.
   * `snr` is already decibels (the driver's quarter-dB word is divided server-side). */
  rssi?: number;
  snr?: number;
  /** The published default key of this airframe was tried and did not open it
   * either — the difference between "no key here" and "not a public channel". */
  tried_default?: boolean;
}

export interface SnoopPage {
  events: SnoopEntry[];
  cursor: number;
  count: number;
  truncated?: boolean;
  retained: number;
  capacity: number;
  /** Rows ever recorded, including the ones the ring has evicted. */
  heard: number;
}

/** The filters the ring answers. Empty string means "any", which is what a
 * `<select>` with an empty value gives, and is not sent at all. */
export interface SnoopFilters {
  protocol: string;
  kind: string;
  decodedOnly: boolean;
}

/** Query string for both the REST page and the stream, so a filter means the
 * same thing in both — the server applies it inside the scan either way. */
export function snoopQuery(f: SnoopFilters, extra: Record<string, string | number | undefined> = {}): string {
  const p = new URLSearchParams();
  if (f.protocol) p.set("protocol", f.protocol);
  if (f.kind) p.set("kind", f.kind);
  if (f.decodedOnly) p.set("decoded", "1");
  for (const [k, v] of Object.entries(extra)) {
    if (v !== undefined && v !== "") p.set(k, String(v));
  }
  const q = p.toString();
  return q ? `?${q}` : "";
}

export function snoopWsUrl(f: SnoopFilters, since: number, n: number): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const q = snoopQuery(f, { since: since > 0 ? since : undefined, n }).replace(/^\?/, "");
  return `${proto}//${window.location.host}/api/snoop/events${withCredential(q)}`;
}

/** `GET /api/snoop` — a filtered page of the ring, oldest first. */
export async function getSnoop(f: SnoopFilters, since: number, n: number): Promise<SnoopPage> {
  const q = snoopQuery(f, { since: since > 0 ? since : undefined, n });
  return get<SnoopPage>(`/api/snoop${q}`);
}


/* ── Metrics (engine counters bucketed per minute) ────────────────────────── */

/** One minute of activity. Everything except `decoded` (counted at the decrypt)
 * and `neighbours` (a gauge) is a delta of a counter `/api/status` also serves,
 * so a chart and `ctl status` cannot disagree. */
export interface MetricBucket {
  minute: number;
  frames: number;
  mt: number;
  mc: number;
  decoded: number;
  tx: number;
  relayed: number;
  dup: number;
  drop: number;
  errors: number;
  crc: number;
  /** Header-only subset of `crc`; absent on an older daemon. */
  hdr?: number;
  duty_ms: number;
  neighbours: number;
  /** Per-slot RX/TX, in plan order (`slot_order`), so a stacked chart cannot
   * shuffle. The condition columns are `null` when the daemon's condition ring
   * does not reach back that far; a missing value is not zero. */
  slots: Array<{
    name: string;
    rx: number;
    tx: number;
    noise_dbm?: number | null;
    median_gap_ms?: number | null;
    busy_pct?: number | null;
    channel_util_pct?: number | null;
    channel_util_lower_bound?: boolean | null;
    tx_util_pct?: number | null;
    cad_false_hits?: number | null;
    cad_false_pre?: number | null;
    cad_late?: number | null;
  }>;
}

export interface MetricsData {
  window: {
    minutes: number;
    from: number;
    to: number;
    /** What the ring actually holds — less than `minutes` means the run is
     * shorter than the question, which is not the same as a quiet hour. */
    retained_minutes: number;
    capacity_minutes: number;
  };
  series: MetricBucket[];
  summary: {
    frames: number;
    mt: number;
    mc: number;
    decoded: number;
    tx: number;
    relayed: number;
    dup: number;
    drop: number;
    crc: number;
    hdr?: number;
    errors: number;
    duty_ms: number;
    peak_frames_per_minute: number;
    active_minutes: number;
  };
  slots: SlotRow[];
  totals: Stats;
  duty: { used_ms: number; budget_ms: number };
  slot_order: string[];
}

export async function getMetrics(minutes: number): Promise<MetricsData> {
  return get<MetricsData>(`/api/metrics?minutes=${minutes}`);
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
  /** This air's Meshtastic rebroadcast role. Absent means `[relay] role`; the
   * daemon ignores it on a MeshCore slot, so the page does not offer it there. */
  role?: string;
  /** This air's MeshCore relay switch. Absent means the slot inherits
   * `[mc_relay] enabled`; `true`/`false` is the slot's own answer. The daemon
   * ignores it on a Meshtastic slot (their forwarding is `[relay] role`'s). */
  relay?: boolean;
  /** Identity kinds this slot carries (`mc_advertise`, `nodeinfo`, `position`).
   * Omit it to keep a legacy file's table-owned assignment; `[]` is an explicit
   * “carries none” in a file that already assigns identities on slots. */
  identities?: string[];
  /** The named identity entity id this slot carries (the new model). A slot
   * references one `[[identities]]` id; `identities` is the legacy kind list. */
  identity?: string;
}

/** One identity a slot picker may select: a named entity. `value` is the id
 * (kept so older readers still work); `kind`/`enabled` describe it. */
export interface IdentityOption {
  id: string;
  value: string;
  kind: string;
  label: string;
  protocol: string;
  enabled: boolean;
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
  /** The role the drafted plan arms for this air, and where it came from. Null
   * for a MeshCore slot, and for a Meshtastic slot that names none when there is
   * no file to read `[relay] role` from. */
  role: string | null;
  role_source: "slot" | "relay" | null;
  /** Resolved MeshCore forwarding for this slot and where it came from. Null
   * for a Meshtastic slot. */
  relay: boolean | null;
  relay_source: "slot" | "mc_relay" | null;
  /** Identity kinds this slot carries right now (explicit list, or the legacy
   * assignment it inherited). Never null; an empty array is “none”. */
  identities: string[];
  /** The entity id this slot carries (explicit `identity`, else the first
   * inherited kind). Null when the slot carries no identity. */
  identity?: string | null;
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
  /** The identity kinds a slot picker may offer, server-driven. */
  identity_options?: IdentityOption[];
  /** One-click plans resolved for **this file**: already extended with any
   * airframe the file requires, so a click cannot make an invalid plan. */
  starters?: Starter[];
  /** Why a starter was dropped, if one could not be honoured on this file. */
  starter_notes?: string[];
  /** The same summary `/api/config` answers, so the slot page can show the role
   * choices and the plan-wide default without a second request. */
  effective?: Effective;
}

export interface SlotsPreview extends ReloadAnswer {
  changed: boolean;
  restart_required: boolean;
  matches_running: boolean | null;
  /** Where the write landed; null when the run has no file to write. */
  written?: string | null;
  backup?: string | null;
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

export async function getSlots(): Promise<SlotsData> {
  const body = await raw("/api/config/slots", { method: "GET" });
  return unwrap(body) as SlotsData;
}

/** Saves the drafts as the file's plan — a **write**, not a preview of one.
 * `/api/config/slots` splices exactly the `[slot]`/`[[slots]]` region through
 * the config API's single write path and answers `restart_required`, so the
 * page does not need (and no longer uses) `POST /api/config/apply`.
 * `base_toml` is the editor's own buffer when it has one, so an edit made
 * against the file on disk is diffed against the file the operator saw.
 * `dryRun` answers the same document — diff, armed view, refusals — without
 * writing the file, the `.bak` or parking a reload: that is the page's
 * Preview, and it is what makes "nothing is written until Apply" true. */
export async function postSlots(
  slots: SlotDraft[],
  baseToml?: string | null,
  dryRun?: boolean,
): Promise<SlotsPreview> {
  const payload: Record<string, unknown> = { slots };
  if (baseToml) payload.base_toml = baseToml;
  if (dryRun) payload.dry_run = true;
  const body = await raw(
    "/api/config/slots",
    { method: "POST", body: JSON.stringify(payload) },
  );
  return unwrap(body) as SlotsPreview;
}

/* ── Radio presets (menu data for the slot editor) ────────────────────────── */

/** A curated radio preset. It carries ONLY the physical parameters: preamble,
 * sync word and LDRO are deliberately absent, because the daemon derives them
 * from the protocol and the SF — and a MeshCore slot left on Meshtastic's sync
 * word is deaf in both directions while looking exactly like a quiet net. */
export interface RadioPreset {
  id: string;
  label: string;
  protocol: string;
  freq_hz: number;
  bw_khz: number;
  sf: number;
  cr: number;
  region: string;
  note: string;
  /** Whether this bench has received this air itself. `false` means the numbers
   * are cited from firmware or upstream docs — a different kind of claim, and
   * the reason a picker must not present the two identically. */
  verified: boolean;
}

/** One region of a preset table — the menu a picker filters by, derived from the
 * rows so a region with no presets is never offered. The Meshtastic menu also
 * answers the legal envelope firmware publishes for a region (band edges, duty
 * cycle, power limit); the MeshCore menu answers none of it, because MeshCore has
 * no regulatory region table and an invented duty cycle would be a legal claim
 * with no source. */
export interface RadioRegion {
  /** The value a preset's `region` carries: a firmware region code (`US`,
   * `EU_N_868`) or a MeshCore region name (`US/CA`). */
  code: string;
  label: string;
  count: number;
  verified: boolean;
  band_start_mhz?: number;
  band_end_mhz?: number;
  duty_percent?: number;
  power_dbm?: number;
  default_preset?: string;
  default_id?: string | null;
}

export interface PresetsData {
  meshtastic: RadioPreset[];
  meshcore: RadioPreset[];
  applies: string[];
  note: string;
  /** Per airframe: what that table does not cover, and why guessing is not
   * free (a wrong frequency reads as silence, not as an error). */
  caveats: Partial<Record<"meshtastic" | "meshcore", string>>;
  /** The region menu per airframe. Optional because a daemon older than the
   * endpoint answers the two tables without it; the picker then shows every
   * preset, which is what it did before there was a filter. */
  regions?: Partial<Record<"meshtastic" | "meshcore", RadioRegion[]>>;
}

/** A starter resolved by `GET /api/config/slots` for the file that answered it.
 * `slots` is what a click fills, already extended with any airframe the file
 * requires (`[mc_advertise]` ⇒ a MeshCore slot), so a click can never produce a
 * plan the daemon's validator refuses. */
export interface Starter {
  id: string;
  label: string;
  /** Shown under the button: usually states what it keeps and why. */
  note: string;
  protocol: "meshtastic" | "meshcore" | "mixed";
  slots: SlotDraft[];
  /** What was added beyond the button's own list, in the operator's words. */
  added?: string[];
  fits?: boolean;
}

export async function getPresets(): Promise<PresetsData> {
  const body = await raw("/api/config/presets", { method: "GET" });
  return unwrap(body) as PresetsData;
}

/* ── Channel keys (write-only) ────────────────────────────────────────────── */

/** What a `POST /api/config/channels` may do. The server defaults it to `set`. */
export type ChannelAction = "set" | "rename" | "remove";

/**
 * The body of `POST /api/config/channels`, discriminated by `action` so a caller
 * cannot build a body that the daemon would refuse:
 *
 * * `set` — **an upsert**: `name` + exactly one of `secret_b64` / `generate`,
 *   and it creates the entry when the name is absent. That is the only "add".
 *   `bytes` belongs to `generate` alone.
 * * `rename` — `name` + `new_name`, key untouched. For Meshtastic the channel
 *   hash moves with it (hash = name ⊕ key); for MeshCore it does not.
 * * `remove` — `name`, deletes the entry.
 *
 * `secret_b64` is the one value in this client that must never be persisted,
 * echoed, or routed: it is not stored in `localStorage`, never appears in a URL,
 * and no endpoint serves it back. `rename` and `remove` carry no secret at all,
 * which is why neither can leak one by being logged, cached or re-rendered.
 */
export type ChannelWrite =
  | (ChannelTarget & { action: "set"; secret_b64: string; generate?: never; bytes?: never; use_aead?: boolean })
  | (ChannelTarget & { action: "set"; generate: true; secret_b64?: never; bytes?: 16 | 32; use_aead?: boolean })
  | (ChannelTarget & { action: "rename"; new_name: string; secret_b64?: never; generate?: never; bytes?: never })
  | (ChannelTarget & { action: "remove"; secret_b64?: never; generate?: never; bytes?: never });

interface ChannelTarget {
  protocol: ChannelProtocol;
  /** The entry the action is addressed to. For `set`, the entry to create when
   * the file does not name it yet. */
  name: string;
}

/** The entry a `remove` deleted, echoed so the page can say what it did. */
export interface RemovedChannel {
  protocol: ChannelProtocol;
  name: string;
  index: number;
}

/**
 * The answer to a channel write, for any action. It states the *facts* about
 * what changed — the row as written, the entry removed, whether the send's
 * default moved, `restart_required` — and never a key.
 *
 * `new_toml` and `diff` are the file text. `/channels` deliberately does not
 * render them: a page whose rule is "never put a key in the DOM" does not paint
 * server-supplied document text into itself on the assumption that the key line
 * is masked. Read them with `curl` if you need the text.
 */
export interface ChannelWriteResult extends ReloadAnswer {
  /** Echoed back: which of the three actions this answer is for. */
  action?: ChannelAction | null;
  written: string | null;
  backup: string | null;
  restart_required: boolean;
  changed: boolean;
  /** The row as written — `null` for a `remove`. */
  channel: ChannelRow | null;
  /** The entry a `remove` deleted; `null` for every other action. */
  removed: RemovedChannel | null;
  /** The row a send signs with moved (a MeshCore `mc_channels[0]` was renamed
   * away or removed, or the Meshtastic `[channel]` went away). Stated in words
   * by the page — an operator must not have to infer it from a table. */
  tx_default_changed: boolean;
  /** The length of the key just written. The length, never the key. Null for
   * rename and remove, which touch no key. */
  bytes: number | null;
  generated: boolean;
  new_toml?: string;
  diff?: string;
  matches_running: boolean | null;
  warnings: string[];
  note: string | null;
}

/** `GET /api/config/effective` — the whole armed plan, channels included. */
export async function getEffective(): Promise<Effective> {
  return get<Effective>("/api/config/effective");
}

/** The two facts `/channels` reads from `GET /api/config`: which file backs this
 * run, and whether that file still says what the run armed (`false` = a restart
 * is pending). Narrow on purpose — this page has no use for the redacted
 * document itself, and asking for less is the cheaper promise to keep. */
export interface ConfigFileState {
  source: string | null;
  matches_running: boolean | null;
  redacted: string[];
}

export async function getConfigState(): Promise<ConfigFileState> {
  return get<ConfigFileState>("/api/config");
}

/**
 * One channel write — add, set, generate, rename or remove. JSON only: the
 * daemon takes `secret_b64` in the body and never in a query string, so the value
 * cannot end up in a URL, a history entry or an access log.
 */
export async function postChannel(body: ChannelWrite): Promise<ChannelWriteResult> {
  const parsed = await raw(
    "/api/config/channels",
    { method: "POST", body: JSON.stringify(body) },
  );
  return unwrap(parsed) as ChannelWriteResult;
}

/* ── Scheduled identity (MeshCore adverts, Meshtastic nodeinfo) ───────────── */

/**
 * The two tables that put a **signed frame identifying this radio** on air on a
 * timer. Both are file writes with the same three actions and the same answer,
 * and both take a key **path** rather than a key — which is why these routes may
 * serve their whole answer back while no endpoint serves a PSK.
 */
export type IdentityTable = "mc_advertise" | "nodeinfo";

/** `enable`/`disable` write `enabled` and nothing else; `set` (the default when
 * `action` is omitted) writes whichever fields the body named. */
export type IdentityAction = "enable" | "disable" | "set";

/** `effective.mc_advertise` — `[mc_advertise]` as the run armed it. */
export interface McAdvertiseView {
  enabled: boolean;
  /** The advertised node name. MeshCore drops a nameless advert, so an enabled
   * table without one is refused at startup, not silently renamed. */
  name: string | null;
  /** MeshCore's advert **type** (`repeater`, `chat`) — not a Meshtastic role. */
  type: string;
  interval_s: number;
  /** The picker's range and the route's floor, served with the table so an editor
   * never hard-codes either: `interval_min_s` is the fastest cadence the dashboard
   * offers (3 h), `interval_route_min_s` what the route accepts (60 s), and a file
   * between the two is a working file the menu would not offer. Optional: a daemon
   * older than the picker omits them and the card shows no picker. */
  interval_min_s?: number;
  interval_route_min_s?: number;
  interval_max_s?: number;
  interval_default_s?: number;
  slot: string | null;
  /** Path to the ed25519 seed file. A path, never the seed. */
  key: string | null;
}

/** `effective.nodeinfo` — `[nodeinfo]`, with the values the daemon derives from
 * it so the page never shows a name the air will not see. */
export interface NodeInfoView {
  enabled: boolean;
  long_name: string;
  short_name: string;
  /** True when `long_name` is `[device] name` standing in, not a name this block
   * authored. It has to be said: presenting an inherited value as an authored one
   * is a claim the config never made. */
  name_from_device: boolean;
  interval_s: number;
  /** The fastest cadence the picker offers (3 h). */
  interval_min_s: number;
  /** The floor the route refuses anything under (3600 s). */
  interval_route_min_s?: number;
  /** `interval_max_s` / `interval_default_s` join it on a daemon new enough to
   * serve the picker; see `McAdvertiseView` for why they are optional. */
  interval_max_s?: number;
  interval_default_s?: number;
  slot: string | null;
  /** The slot it actually leaves from, when `slot` names none. */
  slot_resolved: string | null;
  key: string | null;
  role: string;
  role_number: number;
  /** The channel the frame carries, and the hash its header will hold. Null with
   * no `[channel]` row; `hash` null when that row's key does not decode. */
  channel: { name: string; hash: string | null } | null;
}

/**
 * One airframe's identity as the engine reports it (`GET /api/status`'s
 * `identity`). Every field is nullable because a table that is off, or a derived
 * per-radio config with no slot on this air, has no node id and no timer — and a
 * blank that means "not configured" must not look like one that means "unknown".
 */
export interface IdentitySide {
  /** The `[[identities]]` entity id this row describes. */
  id?: string | null;
  /** `mc_advertise` | `nodeinfo` | `position`, when known. */
  kind?: string | null;
  enabled: boolean;
  /** `false` with `enabled` true means this run cannot transmit it: a monitor
   * run, or a fabric radio whose slot belongs to another board. That distinction
   * is the answer to "why is nothing going out", so it is never collapsed into
   * `enabled`. */
  armed: boolean;
  node_id: string | null;
  name: string | null;
  /** MeshCore adverts have no short name; the field stays absent rather than
   * holding a truncation the protocol never sends. */
  short_name: string | null;
  interval_s: number;
  /** Broadcasts put on air, counted across restarts. */
  sent: number;
  /** Unix second the last one went out; null before the first (and after a
   * restart, because the schedule — not a wall-clock stamp — is what persisted). */
  last_epoch: number | null;
  /** Unix second the next is due; null when nothing is scheduled. */
  next_epoch: number | null;
  slot: string | null;
  /** The `DeviceConfig.Role` number the published `User` carries. MeshCore
   * adverts have no roles, so its side leaves this null. */
  role: number | null;
  /** `"slot"` when the table names `slot`, `"plan"` when it takes the plan's own
   * egress for this airframe. Note the vocabulary: the slot views spell the same
   * idea `relay` in `role_source`. */
  slot_source: string | null;
  channel: string | null;
  /** A number, not hex text: `0x78` answers `120`. */
  channel_hash: number | null;
  /** Path to the identity key file. Never its contents. */
  key: string | null;
  /** Hex Curve25519 public key, Meshtastic only: it is inside every `User` we
   * send, so serving it discloses nothing. */
  public_key: string | null;
}

export interface IdentityView {
  meshtastic: IdentitySide;
  meshcore: IdentitySide;
  /** The fixed position this run publishes, or null when `[position]` is off.
   * Null is "off", never "all zeroes" — 0,0 is a marker in the Gulf of Guinea
   * and a claim the daemon never made. */
  position?: PositionSide | null;
  /** Every armed identity entity this run knows, in declaration order. */
  items?: IdentitySide[];
}

/** `[position]` as the engine reports it: the coordinates it broadcasts, in two
 * units, the timer, and whether the frame carries a signature. */
export interface PositionSide {
  enabled: boolean;
  armed: boolean;
  /** Degrees — what a map plots. */
  lat: number | null;
  lon: number | null;
  /** Meshtastic's own units (deg × 1e7): the bytes the frame carries. */
  lat_i: number | null;
  lon_i: number | null;
  /** Metres MSL. Meshtastic only — a MeshCore advert has no altitude field. */
  alt_m: number | null;
  precision_bits: number;
  /** The interval actually on air: max(configured, 21960). */
  interval_s: number;
  sent: number | null;
  last_epoch: number | null;
  next_epoch: number | null;
  slot: string | null;
  signed: boolean;
  /** The same pair inside the MeshCore advert, in deg × 1e6 — a different
   * number from `lat_i`, deliberately served from one source. */
  meshcore: { lat_e6: number; lon_e6: number; note: string } | null;
  note: string | null;
}

/** The `set` fields of `POST /api/config/adverts`. */
interface AdvertSet {
  enabled?: boolean;
  /** 60 s … 30 days; the server refuses outside that and says what the floor is. */
  interval_s?: number;
  name?: string;
  slot?: string;
  key?: string;
}

/** The `set` fields of `POST /api/config/nodeinfo`. */
interface NodeInfoSet {
  enabled?: boolean;
  /** 3600 s … 30 days. */
  interval_s?: number;
  long_name?: string;
  short_name?: string;
  slot?: string;
  key?: string;
}

/**
 * `POST /api/config/adverts`, discriminated by `action` so a caller cannot build
 * a body the daemon would refuse: `enable`/`disable` reject every other field
 * with a 400, so only `enable` may carry `name` — and it must, when the file has
 * none, because MeshCore drops a nameless advert and the server refuses the
 * enable rather than inventing a name for the air to see.
 */
export type AdvertWrite =
  | { action: "enable"; name?: string }
  | { action: "disable" }
  | (AdvertSet & { action?: "set" });

/**
 * `POST /api/config/nodeinfo`. `enable` carries nothing: a Meshtastic nodeinfo
 * falls back to `[device] name`, so there is no name the enable cannot do without
 * (the asymmetry with `AdvertWrite` is MeshCore's rule, not a UI choice).
 */
export type NodeInfoWrite =
  | { action: "enable" }
  | { action: "disable" }
  | (NodeInfoSet & { action?: "set" });

/** The facts both answers carry. Neither route retunes a live run. */
interface IdentityWriteBase extends ReloadAnswer {
  action: IdentityAction;
  written: string | null;
  backup: string | null;
  changed: boolean;
  /** Always true on a write: the schedule arms at the next start. */
  restart_required: boolean;
  matches_running: boolean | null;
  /** The candidate text and its diff, secret-scrubbed by the server. Not rendered
   * by the dashboard — see `ChannelWriteResult` for why a page does not paint
   * server-supplied document text it cannot verify is masked. */
  new_toml: string;
  diff: string;
  warnings: string[];
  note: string | null;
}

export interface AdvertWriteResult extends IdentityWriteBase {
  table: "mc_advertise";
  /** The table as the **file** will arm it after a restart — the only view that
   * knows about a write this run has not loaded. */
  planned: McAdvertiseView | null;
}

export interface NodeInfoWriteResult extends IdentityWriteBase {
  table: "nodeinfo";
  planned: NodeInfoView | null;
}

export type IdentityWriteResult = AdvertWriteResult | NodeInfoWriteResult;

/** One adverts write. JSON only, like every other write route. */
export async function postAdvertWrite(body: AdvertWrite): Promise<AdvertWriteResult> {
  const parsed = await raw(
    "/api/config/adverts",
    { method: "POST", body: JSON.stringify(body) },
  );
  return unwrap(parsed) as AdvertWriteResult;
}

export async function postNodeInfoWrite(body: NodeInfoWrite): Promise<NodeInfoWriteResult> {
  const parsed = await raw(
    "/api/config/nodeinfo",
    { method: "POST", body: JSON.stringify(body) },
  );
  return unwrap(parsed) as NodeInfoWriteResult;
}

/** The body of `POST /api/config/identities` — the CRUD route over the named
 * identity entities a slot can carry. `action` defaults to `set`. */
export interface IdentityEntityWrite {
  action?: "add" | "generate" | "set" | "enable" | "disable" | "remove";
  id?: string;
  kind?: "mc_advertise" | "nodeinfo";
  enabled?: boolean;
  name?: string;
  adv_type?: string;
  long_name?: string;
  short_name?: string;
  key?: string;
  interval_s?: number;
  lat?: number;
  lon?: number;
  alt_m?: number;
  precision_bits?: number;
}

/** What `generate` answers beside the entity: the **public** identity the key
 * now holds. `created` says whether this call made the key file (false means
 * it adopted an existing one); `path_hash` is MeshCore's flood stamp and null
 * for a nodeinfo. No field ever carries the seed — `key_path` is a path. */
export interface GeneratedIdentity {
  node_id: string;
  public_key: string;
  path_hash?: string | null;
  key_path: string;
  created: boolean;
}

export interface IdentityEntityWriteResult extends ReloadAnswer {
  action: string;
  written: string | null;
  backup: string | null;
  changed: boolean;
  restart_required: boolean;
  matches_running: boolean | null;
  new_toml: string;
  diff: string;
  warnings: string[];
  note: string | null;
  entity?: IdentityEntity | null;
  removed?: { id: string } | null;
  /** `generate` only; null for every other action. */
  identity?: GeneratedIdentity | null;
}

/** One identity-entity write (add/generate/set/enable/disable/remove). */
export async function postIdentityWrite(
  body: IdentityEntityWrite,
): Promise<IdentityEntityWriteResult> {
  const parsed = await raw(
    "/api/config/identities",
    { method: "POST", body: JSON.stringify(body) },
  );
  return unwrap(parsed) as IdentityEntityWriteResult;
}

/**
 * One `[mqtt]` write. JSON only, and there is deliberately **no `action`**: an
 * omitted field keeps the file's value, so the only way a key moves is that the
 * operator moved it — which is also how a password the file already holds stays
 * alone. `password: ""` removes the key; `password` absent keeps it.
 *
 * Gated by `[web] key_edits` because the body can carry a broker credential: a
 * peer that is not loopback gets `403 not_loopback`. The answer is a file write —
 * `restart_required`, never a live reload — and `new_toml`/`diff` are present for
 * curl and deliberately not rendered by the dashboard, which must not paint server
 * text that contains the key line.
 */
/**
 * `POST /api/advert` — send the identity frame now instead of on its timer.
 * A parked request: the scan loop transmits between dwells, so the answer is
 * "queued", not "sent". A monitor/survey run refuses (409) and says so.
 * `local` asks for firmware's `advert.zerohop`: MeshCore-only, zero-hop.
 */
export async function postAdvert(
  protocol: "meshcore" | "meshtastic" | "both" = "both",
  local = false,
): Promise<{ queued: boolean; protocol: string; local?: boolean; note: string }> {
  const parsed = await raw("/api/advert", {
    method: "POST",
    body: JSON.stringify(local ? { protocol, local: true } : { protocol }),
  });
  return unwrap(parsed) as { queued: boolean; protocol: string; local?: boolean; note: string };
}

/** The `set` fields of `POST /api/config/position`. */
export interface PositionSet {
  enabled?: boolean;
  lat?: number;
  lon?: number;
  alt_m?: number;
  interval_s?: number;
  precision_bits?: number;
  slot?: string;
}

/** The body of `POST /api/config/position`. `lat`/`lon` go together, and a
 * `set` that moves either one carries both — the server refuses half a pair. */
export type PositionWrite = PositionSet & { action?: "set" | "enable" | "disable" };

/** `POST /api/config/position` — write the fixed position. */
export async function postPosition(
  body: PositionWrite,
): Promise<IdentityWriteResult> {
  const parsed = await raw("/api/config/position", {
    method: "POST",
    body: JSON.stringify(body),
  });
  return unwrap(parsed) as IdentityWriteResult;
}

export async function postMqtt(body: MqttWrite): Promise<MqttWriteResult> {
  const parsed = await raw(
    "/api/config/mqtt",
    { method: "POST", body: JSON.stringify(body) },
  );
  return unwrap(parsed) as MqttWriteResult;
}

/** The body of `POST /api/config/mc_relay`: one bit, because the rest of the
 * table (`same_slot`, `contention`, `max_hops`, `transport_codes`) is a file
 * edit this route deliberately does not make. */
export interface McRelayWrite {
  enabled: boolean;
}

/** What `POST /api/config/mc_relay` did. */
export interface McRelayWriteResult extends ReloadAnswer {
  /** The value the file now carries. */
  enabled: boolean;
  written: string | null;
  backup: string | null;
  changed: boolean;
  restart_required: boolean;
  matches_running: boolean | null;
  /** The `[mc_relay]` table as the file holds it after the write — the same
   * shape `GET /api/config` serves. */
  mc_relay_file: {
    enabled: boolean;
    same_slot: boolean;
    contention: boolean;
    max_hops: number;
    path_hash: string | null;
    path_hash_size?: number;
    transport_codes: string[];
  };
  warnings?: string[];
  note?: string;
  new_toml?: string;
  diff?: string;
}

/** `POST /api/config/mc_relay` — turn MeshCore relay on or off in the file.
 * Answers `restart_required`; the running scan loop arms it on its next start. */
export async function postMcRelay(
  body: McRelayWrite,
): Promise<McRelayWriteResult> {
  const parsed = await raw("/api/config/mc_relay", {
    method: "POST",
    body: JSON.stringify(body),
  });
  return unwrap(parsed) as McRelayWriteResult;
}

/** The body of `POST /api/config/relay`: the receive mechanism, in the file's
 * own strings. The rest of `[relay]` (`role`, `lbt`, `wake_slot`, …) is a file
 * edit this route deliberately does not make. */
export interface RelayScanWrite {
  scan: "cad" | "dwell";
}

/** What `POST /api/config/relay` did. */
export interface RelayScanWriteResult extends ReloadAnswer {
  /** The mechanism the file now carries. */
  scan: "cad" | "dwell";
  written: string | null;
  backup: string | null;
  changed: boolean;
  restart_required: boolean;
  matches_running: boolean | null;
  /** The CAD planner's answer for this plan — the same shape `GET /api/config`
   * serves under `cad`: symbols per slot, cycle, shortest preamble, whether the
   * cycle fits, and the banner's own report. */
  cad?: {
    symbols: number[];
    cycle_ms: number;
    shortest_preamble_ms: number;
    fits: boolean;
    report: string;
  };
  warnings?: string[];
  note?: string;
  new_toml?: string;
  diff?: string;
}

/** `POST /api/config/relay` — choose the receive mechanism in the file.
 * Answers `restart_required`; the running scan loop arms it on its next start. */
export async function postRelayScan(
  body: RelayScanWrite,
): Promise<RelayScanWriteResult> {
  const parsed = await raw("/api/config/relay", {
    method: "POST",
    body: JSON.stringify(body),
  });
  return unwrap(parsed) as RelayScanWriteResult;
}

/** The body of `POST /api/config/mc_path_size`: the flood-path hash size
 * this node declares when it originates a MeshCore flood. The rest of
 * `[mc_relay]` is a file edit this route deliberately does not make. */
export interface McPathSizeWrite {
  path_hash_size: 1 | 2 | 3;
}

/** What `POST /api/config/mc_path_size` did. */
export interface McPathSizeWriteResult extends ReloadAnswer {
  /** The size the file now carries. */
  path_hash_size: number;
  written: string | null;
  backup: string | null;
  changed: boolean;
  restart_required: boolean;
  matches_running: boolean | null;
  /** The `[mc_relay]` table as the file holds it after the write — the
   * same shape `GET /api/config` serves. */
  mc_relay?: {
    path_hash_size?: number;
    path_hash_size_choices?: Array<{ size: number; note: string }> | null;
  };
  warnings?: string[];
  note?: string;
  new_toml?: string;
  diff?: string;
}

/** `POST /api/config/mc_path_size` — choose the flood-path hash size
 * this node declares on its own originations. Answers
 * `restart_required`; the running loop arms it on its next start. */
export async function postMcPathSize(
  body: McPathSizeWrite,
): Promise<McPathSizeWriteResult> {
  const parsed = await raw("/api/config/mc_path_size", {
    method: "POST",
    body: JSON.stringify(body),
  });
  return unwrap(parsed) as McPathSizeWriteResult;
}

/** The body of `POST /api/config/radio`: the MeshToad RX LED pulse width.
 * The rest of `[radio]` is a file edit this route deliberately does not
 * make. `0` turns the blink off; the pulse exists only on the CH341
 * backend, and the daemon refuses it anywhere else. */
export interface RadioLedWrite {
  rx_led_pulse_ms: number;
}

/** What `POST /api/config/radio` did. */
export interface RadioLedWriteResult extends ReloadAnswer {
  /** The width the file now carries. */
  rx_led_pulse_ms: number;
  written: string | null;
  backup: string | null;
  changed: boolean;
  restart_required: boolean;
  matches_running: boolean | null;
  /** The `[radio]` table as the file holds it after the write. */
  radio?: {
    backend: string;
    rx_led_pulse_ms: number;
    rx_led_supported: boolean;
  };
  warnings?: string[];
  note?: string;
  new_toml?: string;
  diff?: string;
}

/** `POST /api/config/radio` — blink the green LED once per received
 * packet, or turn the blink off. Answers `restart_required`; the running
 * loop arms it on its next start. */
export async function postRadioLed(
  body: RadioLedWrite,
): Promise<RadioLedWriteResult> {
  const parsed = await raw("/api/config/radio", {
    method: "POST",
    body: JSON.stringify(body),
  });
  return unwrap(parsed) as RadioLedWriteResult;
}

/* ------------------------------------------------------------------ noise --- */

/**
 * The answer to `GET /api/noise` — how loud the **air** is per slot, beside how
 * often anything arrives and how much of the window the slot was occupied.
 *
 * This is a different question from `Status.slots[].signal`, which answers how
 * loud the **frames** were. `/api/noise` prefers a `GetRssiInst` reading of the
 * idle air and says in `source` when it has to fall back to a heard-frame
 * distribution instead. The daemon puts both on one dBm axis (16 buckets from
 * −124 dBm in 4 dB steps — the same grid as `SignalView::rssi_hist`), so they
 * may be compared on one scale; they are never merged and never labelled alike.
 *
 * Optional fields are **absent**, not null, exactly as the daemon sends them: a
 * floor that was never read has no `floor_dbm`, and a 0 there would be a lie.
 */
export interface ConditionView {
  /** Unix second the daemon stamped this answer — the clock its own `now` counts against. */
  now: number;
  /** The window the daemon actually used, which need not be the one asked for. */
  window_s: number;
  /** `"cad"` when the plan scans with CAD probes, `"dwell"` when it time-slices a dwell. */
  scan_mode: string;
  slots: ConditionSlot[];
}

/** One slot's three answers. `slot` is the slot's **name** (`ConditionSlot::slot`
 * is the string the banner and the snoop rows print, not an index). */
export interface ConditionSlot {
  slot: string;
  protocol: string;
  freq_hz: number;
  noise: NoiseRow;
  cadence: CadenceRow;
  usage: UsageRow;
}

/** One dBm bucket of a 16-bucket histogram (`server::dbm_hist`: −124 dBm, 4 dB wide). */
export interface HistBucket {
  dbm: number;
  n: number;
}

/**
 * The noise floor for one slot. `source` is the whole honesty of the block: a
 * `rssi_inst` row measures the idle air, a `heard_frames` row only bounds it
 * from below, and `unavailable` measured nothing at all. `thermal_floor_dbm` is
 * arithmetic and is never a floor to display as one.
 */
export interface NoiseRow {
  source: string;
  now_dbm?: number;
  floor_dbm?: number;
  min_dbm?: number;
  max_dbm?: number;
  samples: number;
  last_sample_epoch?: number;
  hist: HistBucket[];
  thermal_floor_dbm: number;
  margin_db?: number;
  caveats: string[];
}

/** One gap-between-frames bucket. `bucket` is the daemon's own label. */
export interface GapBucket {
  bucket: string;
  n: number;
}

/**
 * How often frames arrive on a slot. Every gap is an **upper bound** — a slot
 * only hears during its own dwell — so `caveats` is part of this data, not a
 * footnote to it.
 */
export interface CadenceRow {
  frames: number;
  last_gap_ms?: number;
  median_gap_ms?: number;
  mean_gap_ms?: number;
  max_gap_ms?: number;
  gap_hist: GapBucket[];
  caveats: string[];
}

/**
 * How much of the window the slot was busy. In `"dwell"` mode `busy_pct` is a
 * lower bound and the CAD fields are absent; `cad_probes`/`cad_busy` exist only
 * when `basis` is `"cad"`.
 *
 * The false-alarm fields grade the probes under the same `"cad"` basis:
 * `cad_false_hits` are detections whose probe window closed with no header,
 * `cad_false_pre` the subset whose `PREAMBLE_DETECTED` bit was latched, and
 * `cad_late` the CAD commands that never confirmed — not probes, and excluded
 * from both fractions' denominators. All four are **absent** (not 0) when the
 * window holds no probes to grade; a measured 0 is a fact and prints as one.
 */
export interface UsageRow {
  basis: string;
  busy_pct?: number;
  occupied_ms: number;
  /** This radio's own TX airtime on the slot in the window. Absent on a
   * daemon older than this field. */
  tx_ms?: number;
  /** Meshtastic-style window occupancy: received + transmitted airtime / the
   * window, under either scan basis. Absent when no RX watch, heard airtime, or
   * TX airtime was recorded; probes alone do not measure it. */
  channel_util_pct?: number | null;
  /** This radio's own TX airtime / the window, on the same measurement gate. */
  tx_util_pct?: number | null;
  /** True for a measured CAD row and for a dwell gap beyond the one-bucket edge
   * tolerance. False only suppresses that bookkeeping marker; null means the
   * utilization itself is unmeasured. Undefined means an older daemon omitted
   * the flag, so the UI reports it as unknown. */
  lower_bound?: boolean | null;
  listened_ms: number;
  cad_probes?: number;
  cad_busy?: number;
  cad_false_hits?: number;
  cad_false_pre?: number;
  cad_late?: number;
  /** `cad_false_hits / cad_probes * 100`; the caveat names the denominator. */
  false_pct?: number;
  caveats: string[];
}

/**
 * `GET /api/noise?window_s=`. An omitted `windowS` lets the daemon use its own
 * default window, and it clamps what it is given — the answer's `window_s` is
 * the one it used, so that is the number the page prints.
 */
export async function getNoise(windowS?: number): Promise<ConditionView> {
  const q = windowS ? `?window_s=${windowS}` : "";
  return get<ConditionView>(`/api/noise${q}`);
}

/* -------------------------------------------------------------- spectrum --- */

export type SpectrumMethod = "rssi" | "cad" | "both" | "spectral-scan";

/** Matches the daemon's experimental center-row page/retention capacity. */
export const SPECTRUM_PAGE_SIZE = 4096;

export interface SpectrumConf {
  freqs: number[];
  band: number[] | null;
  step_khz: number;
  bw_khz: number;
  sf: number;
  sync_word: number;
  samples: number;
  dwell_ms: number;
  settle_ms: number;
  method: SpectrumMethod;
  history: number;
  experimental_samples: number;
}

export interface SpectrumBin {
  freq_hz: number;
  ts_ms: number;
  rssi_dbm: number | null;
  min_dbm: number | null;
  max_dbm: number | null;
  samples: number;
  rejected: number;
  detected: boolean | null;
}

export interface SpectrumSweep {
  seq: number;
  sweep_id: number;
  ts_ms: number;
  method: string;
  freq_start_hz: number;
  freq_end_hz: number;
  step_hz: number;
  bw_khz: number;
  sf: number;
  sync_word: number;
  bins: SpectrumBin[];
  power_bins: number[] | null;
  center_freq_hz: number | null;
  note: string | null;
  /** In-progress snapshots have seq 0 and are not retained history. */
  partial: boolean;
  expected_bins: number;
}

/** Experimental cycles reuse sweep_id across centers; keep those rows distinct. */
export function spectrumSweepKey(sweep: SpectrumSweep): string {
  return `${sweep.sweep_id}:${sweep.method}:${sweep.center_freq_hz ?? ""}`;
}

export interface SpectrumView {
  /** Daemon-process identity; cursors restart when this changes. */
  instance: number;
  active: boolean;
  mode: string;
  plan: SpectrumConf;
  /** Current bin-by-bin snapshot; separate from completed history. */
  current: SpectrumSweep | null;
  sweeps: SpectrumSweep[];
  cursor: number;
  retained: number;
  capacity: number;
  truncated: boolean;
  note: string;
}

export interface SpectrumCommandResult {
  queued: boolean;
  radio: string;
  resumes: string;
  note: string;
}

export async function getSpectrum(since?: number, n = 64): Promise<SpectrumView> {
  const q = new URLSearchParams();
  if (since !== undefined) q.set("since", String(since));
  q.set("n", String(n));
  const query = q.toString();
  return get<SpectrumView>(`/api/spectrum?${query}`);
}

export async function startSpectrum(method?: SpectrumMethod): Promise<SpectrumCommandResult> {
  return post<SpectrumCommandResult>("/api/spectrum/start", method ? { method } : {});
}

export async function tryExperimentalSpectrum(): Promise<SpectrumCommandResult> {
  return startSpectrum("spectral-scan");
}

export async function stopSpectrum(): Promise<SpectrumCommandResult> {
  return post<SpectrumCommandResult>("/api/spectrum/stop", {});
}

export function spectrumWsUrl(since: number, n = 64): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const q = new URLSearchParams();
  if (since > 0) q.set("since", String(since));
  q.set("n", String(n));
  return `${proto}//${window.location.host}/api/spectrum/events${withCredential(q.toString())}`;
}

/* --------------------------------------------------------------- transmit --- */

/**
 * What `POST /api/send` answers once a frame is queued. `channel` and
 * `channel_hash` are the scan loop's own receipt for **which row it will sign
 * with**: the daemon resolves the name against the rows the loop armed and
 * refuses one it does not have. Both are JSON `null` when the loop has not
 * reported its table yet, which is not the same thing as "the default was used".
 * A refusal arrives as an `ApiError` whose `code` is `monitor`, `no_key` or
 * `no_channel`.
 */
export interface SendResult {
  queued: boolean;
  protocol: string;
  channel?: string | null;
  channel_hash?: string | null;
}

/** Queue one text on one armed channel. */
export async function postSend(
  body: { text: string; protocol: string; channel?: string },
): Promise<SendResult> {
  return post<SendResult>("/api/send", body);
}

/* ------------------------------------------------- nodes and relay bytes --- */

/**
 * A frame the neighbour table can point at. Every field is one the snoop ring
 * still holds: a cursor the ring has evicted answers `null` in the row, so a
 * link here is always a link to a dialog that will open.
 */
export interface PacketRef {
  seq: number;
  ts: number;
  protocol: string;
  kind: string;
  slot: string;
  /** Whether an armed channel opened this frame. Every row opens in the viewer
   * either way — for an unreadable one the daemon answers the bytes it recorded
   * and its own reason — so this only says whether plaintext is in the payload. */
  decoded: boolean;
}

/**
 * One named node a relay byte could be. The match is a **claim, not a proof**:
 * `matched` says which end of the id the byte matched (`Prefix` is MeshCore's
 * public-key prefix — its node id; `Suffix` is Meshtastic's `relay_node`, the
 * low byte of the forwarding id), and the daemon ranks the list by the cost the
 * relay added. Nothing here is a routing table.
 */
export interface Candidate {
  node: string;
  id: string;
  protocol: string;
  name?: string | null;
  short_name?: string | null;
  infrastructure: boolean;
  /** Relays on that node's last frame; `null` is "never measured", not zero. */
  hops?: number | null;
  rssi?: number | null;
  /** Best SNR heard from that node, dB × 4. */
  snr4?: number | null;
  last_seen: number;
  /** Which end of the id the byte matched, as the daemon spells it (lowercase). */
  matched: "prefix" | "suffix" | string;
}

/**
 * One relay byte seen in front of our frames, with the metrics of the hearings
 * that carried it. `candidates` empty is an answer, not a gap: no node we have
 * ever named matches this byte. `unnamed_matches` counts the rows that do match
 * but never announced a name, which is how a repeater that has not advertised
 * (our own bench's neighbour `0x35`, for one) is shown rather than guessed at.
 */
export interface RelayView {
  /** Two lowercase hex digits, as it reads on air. */
  byte: string;
  protocol: string;
  heard: number;
  first_seen: number;
  last_seen: number;
  /** Which flood-path positions this byte has appeared in (0 = nearest the origin). */
  hops_positions: number[];
  rssi?: number | null;
  snr4?: number | null;
  candidates: Candidate[];
  unnamed_matches: number;
}

/**
 * One node: the hearing row, flattened, plus what that node has announced.
 *
 * The name fields are claims from the sender (`name_source` names the frame the
 * claim arrived in), never a proof of identity. `hops`/`direct_seen` on the
 * flattened half describe the **last** frame and the count of zero-relay hears;
 * `direct` is the daemon's own derived verdict, so a page never re-derives it.
 */
export interface NodeInfo extends Neighbour {
  node: string;
  direct: boolean;
  infrastructure: boolean;
  short_name?: string | null;
  first_seen: number;
  name_source?: string | null;
  /** Snoop cursor of the frame the name arrived in — resolved against the ring
   * now, so `null` can also mean "that frame has aged out". */
  name_packet?: PacketRef | null;
  /** The last frame heard from this node, same resolution rule. */
  last_packet?: PacketRef | null;
  direct_heard: number;
  relayed_heard: number;
  hops_unknown_heard: number;
  hw_model?: number | null;
  mt_role?: number | null;
  /** Relay bytes this node's frames have carried, in the order first seen. */
  via: number[];
  /** SNR of the last frame, dB × 4 — `snr4` on the base row is the best ever. */
  snr_last4?: number | null;
  advert_ts?: number | null;
  /* --- position: what this node published, and how we learnt it --------------
   *
   * A coordinate is a **claim**, exactly like `name`: Meshtastic signs nothing on
   * a `POSITION_APP` packet and this daemon does not verify a MeshCore advert's
   * signature, so `pos_via` naming the message is part of the location.
   *
   * `null` means the node has never told us where it is. It is not the origin:
   * `/map` lists such nodes rather than drawing them, because firmware's
   * all-zero `Position` means "no fix" and a marker at 0°,0° sits in the Gulf of
   * Guinea. Nodes whose coordinates arrived but are out of range are refused by
   * the daemon and never reach this row at all. */
  /** Latitude in **degrees**, or null. */
  lat?: number | null;
  /** Longitude in **degrees**, or null. Both halves are set together or neither. */
  lon?: number | null;
  /** Metres above mean sea level. MeshCore adverts carry no altitude: absent. */
  alt_m?: number | null;
  /** `"meshtastic POSITION_APP"` or `"meshcore advert"`. */
  pos_via?: string | null;
  /** When **we** heard this position, unix. A silent node keeps an old one. */
  pos_ts?: number | null;
  /** The sender's own fix time when it published one; MeshCore adverts have none. */
  pos_fix_ts?: number | null;
  /** How many leading bits the sender kept: a coarse position it chose. */
  pos_precision_bits?: number | null;
  /** The frame the position arrived in, resolved like the two links above. */
  pos_packet?: PacketRef | null;
}

/** `direct_only=`: which half of the table the daemon answers. */
export type DirectRule = "all" | "direct" | "ever";

/** `protocol=`: which airframe's rows the daemon answers. */
export type AirframeRule = "all" | "meshtastic" | "meshcore";

export interface NodesData {
  count: number;
  /** Rows the rule matched, before `n`. */
  total: number;
  /** The whole table, unfiltered. */
  known: number;
  /** The daemon's own sentence for the rule it applied. */
  direct_rule: string;
  /** Which airframe the rows were filtered to. */
  airframe?: AirframeRule;
  /** The airframe filter in the daemon's words. */
  airframe_rule?: string;
  /** The WHOLE table's split by airframe — never filtered, so a page can show
   * the breakdown even when the rows below are narrowed to one protocol. */
  by_airframe?: { meshtastic: number; meshcore: number };
  truncated: boolean;
  nodes: NodeInfo[];
  relays: RelayView[];
  /** Present when `relays` is empty: why, in the daemon's words. */
  relays_note?: string;
}

export async function getNodes(
  rule: DirectRule = "all",
  n = 500,
  airframe: AirframeRule = "all",
): Promise<NodesData> {
  return get<NodesData>(
    `/api/nodes?n=${n}&direct_only=${rule}&protocol=${airframe}`,
  );
}

/* ------------------------------------------------------------ packet viewer --- */

/**
 * `GET /api/snoop/packet/<seq>`: the snoop row, its bytes, and the daemon's
 * interpretation of them.
 *
 * `view` is deliberately typed loosely: it is the daemon's reading of one
 * airframe (Meshtastic header and `PortNum`, MeshCore packet type and flood
 * path), and its shape belongs to the wire format, not to the page. The page
 * renders `summary` and `caveats` by name and prints whatever else the daemon
 * answered, so a new field appears without a UI change and a field the daemon
 * did not answer is absent rather than invented.
 */
export interface PacketDetail extends SnoopEntry {
  raw_hex?: string;
  plain_hex?: string;
  view: {
    protocol: string;
    summary: string;
    caveats?: string[];
    [key: string]: unknown;
  };
}

/**
 * One heard frame. `seq` is a snoop cursor or `"latest"`; with `latest` the same
 * filters the feed uses may be passed (`slot`, `protocol`, `kind`, `ch`, `node`,
 * `decoded`, `since`) so the newest row is one the caller's feed could have
 * shown. A cursor the ring has evicted rejects with code `aged_out`.
 */
export async function getPacket(
  seq: number | "latest",
  filters?: Record<string, string | number | boolean>,
): Promise<PacketDetail> {
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(filters ?? {})) q.set(k, String(v));
  const qs = q.toString();
  const which = String(seq);
  return get<PacketDetail>(
    `/api/snoop/packet/${encodeURIComponent(which)}${qs ? `?${qs}` : ""}`,
  );
}

/* ------------------------------------------------------------ PHY failures --- */

/** One LoRa CRC/header failure, as answered by `/api/phy/failures`.
 * Optional fields are absent when the chip or framer could not supply them. */
export interface PhyFailureRow {
  seq: number;
  ts: number;
  protocol: string;
  slot: string;
  kind: "crc" | "header" | string;
  irq: number;
  len: number;
  offset: number;
  rssi?: number;
  snr?: number;
  from?: string;
  to?: string;
  id?: string;
  hop_limit?: number;
  hop_start?: number;
  channel_hash?: number;
  packet?: string;
  path?: string;
  hops?: number;
  mc_dest_hash?: number;
  mc_src_hash?: number;
  read_error?: string;
  raw_hex?: string;
  header_hex?: string;
  payload_hex?: string;
  from_known: boolean;
  to_known: boolean;
  from_name?: string;
  to_name?: string;
  summary: string;
  caveats: string[];
}

/** One header source's tally across the retained ring, as answered in
 * `sources`. `name` is a neighbour-table claim, never a verified identity. */
export interface PhySourceRow {
  from: string;
  count: number;
  crc: number;
  header: number;
  last_seq: number;
  known: boolean;
  name?: string;
}

export interface PhyFailuresData {
  events: PhyFailureRow[];
  cursor: number;
  count: number;
  retained: number;
  capacity: number;
  heard: number;
  /** Optional so an older daemon's answer degrades to no tally, never a
   * crash: the panel and the card line simply do not render. */
  sources?: PhySourceRow[];
  unsourced?: number;
  sources_note?: string;
  note: string;
}

export async function getPhyFailures(
  n = 100,
  kind?: "crc" | "header",
): Promise<PhyFailuresData> {
  const q = new URLSearchParams({ n: String(n) });
  if (kind) q.set("kind", kind);
  return get<PhyFailuresData>(`/api/phy/failures?${q.toString()}`);
}

/* -------------------------------------------------------- daemon restart --- */

/** The answer to `POST /api/restart` — the envelope `/api/shutdown` answers:
 * the daemon parks the request, the scan loop exits cooperatively (state
 * flush, MQTT goodbye), and the process re-execs itself with the same argv. */
export interface RestartQueued {
  queued: boolean;
}

/**
 * Ask the daemon to restart itself. The HTTP connection and the `/api/events`
 * websocket drop while the old process leaves, and the new one takes over the
 * same port within a few seconds — so this reply alone proves nothing about
 * the run that follows. Poll `getConfigState` until `matches_running` is true.
 */
export async function postRestart(): Promise<RestartQueued> {
  return post<RestartQueued>("/api/restart", null);
}

/* ------------------------------------------------------------ survey scan --- */

/**
 * The airframe label the survey loop gave one visit.
 *
 * `baseline` is not an airframe: it is the **false-alarm floor** — the same
 * probe run at `quiet_hz`, a frequency the run rests on because nothing is
 * expected there. Its hit rate is what every other row's hit rate reads
 * against, which is why the page labels it instead of letting it sort in as
 * just another kind. The daemon writes a free string, so a label newer than
 * these four is possible; the page compares against these and prints any
 * other word verbatim.
 */
export type SurveyKind = "meshtastic" | "meshcore" | "lorawan" | "baseline";

/** `idle` before the loop starts the survey, `scanning` after. */
export type SurveyPhase = "idle" | "scanning";

/**
 * One (frequency, SF, bandwidth, airframe) combination the survey loop has
 * visited, with what it heard there.
 *
 * `visits` counts every cycle the loop sampled the combination hit or not —
 * the denominator `SurveyView.note` needs, because detection is probabilistic
 * (one visit per cycle). A hit that failed its CRC is still a hit, so `hits`
 * is not a subset of `decoded`; the decode attempt's verdict is spread over
 * `decoded`/`crc_err`/`hdr_err`/`timeouts`. `last_rssi_dbm` is `null` when the
 * newest hit carried no measurement — never 0.
 */
export interface SurveyRow {
  /** Hz, not MHz. */
  freq_hz: number;
  sf: number;
  /** kHz; 62 means 62.5, like the config file. */
  bw_khz: number;
  kind: SurveyKind;
  visits: number;
  hits: number;
  decoded: number;
  crc_err: number;
  hdr_err: number;
  timeouts: number;
  /** Epoch-ms of the first / newest detection; `null` until this row has hit. */
  first_hit: number | null;
  last_hit: number | null;
  last_rssi_dbm: number | null;
}

/** One firmware/MeshCore preset, joined to this run's survey rows.
 *
 * The join is by protocol + SF + bandwidth inside a ±bw/2 skirt rather than
 * equality: a coarse grid point detects an air it cannot demodulate (fact 44),
 * so an exact-centre test would hide the airs the page exists to find. */
export interface SurveyPreset {
  protocol: "meshtastic" | "meshcore" | string;
  id: string;
  label: string;
  freq_hz: number;
  bw_khz: number;
  sf: number;
  cr: number;
  region: string;
  /** This bench received that air itself; `false` means cited from firmware. */
  verified: boolean;
  verdict: "heard" | "detected" | "quiet" | "unsampled";
  decoded: number;
  hits: number;
  visits: number;
  /** Epoch-ms of the newest joined detection, null until one hit. */
  last_hit: number | null;
  /** The newest hit's level; null when it carried no measurement — never 0. */
  last_rssi_dbm: number | null;
  /** This run's own CAD false-arm rate at this SF and bandwidth, measured on the
   * survey's baseline frequency — percent, or null until a baseline cycle at this
   * shape has completed. A measured 0 is an observation, not the absence of a
   * floor: a `detected` row at or under it is noise, not an air. */
  floor_pct?: number | null;
  /** How many baseline visits that floor was measured over; null when it has not
   * been measured, so a thin floor can be read as thin. */
  floor_visits?: number | null;
  /** Whether this row's hit *count* clears the floor's upper bound by 3σ — a thin
   * row cannot, however good its percentage looks. Null when the floor is
   * unknown, which is a different answer from "no" and must not render as one. */
  above_floor?: boolean | null;
}

/**
 * The whole `GET /api/scan` answer: the table the survey loop has built.
 *
 * `note` is the honesty caveat and it travels in **every** answer, so the page
 * carries the daemon's sentence instead of keeping its own copy of the rule.
 */
export interface SurveyView {
  /** Unix seconds the survey began; `null` until the loop reports it. */
  started: number | null;
  phase: SurveyPhase;
  /** How many (frequency, SF, bandwidth) combinations this run cycles through. */
  targets: number;
  /** Hz: the baseline frequency the run rests on between targets. */
  quiet_hz: number;
  rows: SurveyRow[];
  note: string;
  /**
   * What the process is actually running. The daemon states it — the page must
   * not infer a mode from which fields happen to be set, because a survey that
   * has heard nothing and an idle run answer with almost the same table.
   */
  mode: "run" | "monitor" | "survey";
  /** Whether a scan can start from this run as it stands: the grid lives in the
   * config file, so a run started from a file with no `[survey]` answers false
   * until one is written — and starting a scan writes the default grid. */
  can_start: boolean;
  /** For a scan run: the mode it returns to when the window closes. */
  resumes: string | null;
  /** For a scan run given a window: the Unix second it ends; `null` when the
   * run was started by hand with no `--seconds`. */
  until: number | null;
  /** Every preset the two protocol crates publish, joined to `rows`. Optional
   * because a daemon older than the field omits it; absence is not "no airs". */
  presets?: SurveyPreset[];
  /** The join rule and the quiet/unsampled caveat, quoted by the page. */
  presets_note?: string;
}

/** What `POST /api/scan/start` and `/api/scan/stop` answer: the parked mode
 * switch, plus (start only) the config write that made it possible. */
export interface ScanSwitch {
  queued: boolean;
  radio: string;
  /** The window the scan will actually run — the request's minutes, bounded. */
  minutes?: number;
  /** The mode that comes back when the window closes. */
  resumes: string;
  note: string;
  /** `start` only: `/api/scan` keeps answering the OLD mode for the rest of the
   * dwell the loop takes to leave, so the page holds this until it changes. */
  switching?: boolean;
  can_start?: boolean;
  /** The config file, when the `[survey]` grid had to be written into it. */
  written?: string | null;
  backup?: string | null;
  diff?: string;
  /** Which `[survey]` keys actually moved. */
  moved?: string[];
  warnings?: string[];
}

/**
 * `GET /api/scan` — the survey table as the loop reports it. Nothing samples on
 * demand: the loop owns the radio, so a combination the operator wants
 * re-checked is answered by the loop's next cycle, not by this request.
 */
export async function fetchScan(): Promise<SurveyView> {
  return get<SurveyView>("/api/scan");
}

/**
 * `POST /api/scan/start` — stop the repeater and walk the survey grid for a
 * bounded window. A mode switch, not a radio command: the loop exits
 * cooperatively (state flush, MQTT good-bye) and the process re-execs as a
 * survey run, so the repeater is genuinely off until the window closes and
 * `resumes` brings it back. If the file has no `[survey]` grid, this writes the
 * default one and says so in `written`/`moved`.
 */
export async function startScan(minutes: number): Promise<ScanSwitch> {
  return post<ScanSwitch>("/api/scan/start", { minutes });
}

/** `POST /api/scan/stop` — close the scan window early; relaying resumes now. */
export async function stopScan(): Promise<ScanSwitch> {
  return post<ScanSwitch>("/api/scan/stop", {});
}

/** What `POST /api/config/password` answers. Every field is the daemon's fact;
 * none of them can carry the password or its hash. */
export interface PasswordResult {
  /** The file written, or null when nothing moved (or this run has no file). */
  written: string | null;
  backup: string | null;
  changed: boolean;
  matches_running: boolean | null;
  /** Secret-scrubbed by the server (`[redacted]` on the hash line) and not
   * rendered by the dashboard — see `ChannelWriteResult` for why. */
  new_toml: string;
  diff: string;
  warnings: string[];
  note: string | null;
  /** True once the listener checks the new password — which for this route is
   * the same response, because it swaps the verifier instead of waiting for a
   * restart. `false` means the daemon could not re-key itself and the sentence
   * in `note` is the one about restarting. */
  now_enforced: boolean;
  /** True when a credential is armed after this call, including when the file
   * already said it and nothing was written. */
  password_set: boolean;
}

/**
 * `POST /api/config/password` — set or change the admin password.
 *
 * `current` is the password the daemon uses **now**, and it is required exactly
 * when one is set: the header gate proves someone with the credential opened a
 * page, not that the person typing is the one replacing it. Passing `null` when
 * nothing is armed is the honest shape — the route refuses a `current` there
 * (`no_current_needed`) rather than ignoring it.
 *
 * The value goes out in the request body and comes back as nothing: no echo, no
 * hash, and `new_toml`/`diff` carry `[redacted]` on the hash line.
 */
export async function postPassword(
  current: string | null,
  password: string,
): Promise<PasswordResult> {
  return post<PasswordResult>("/api/config/password", { current, password });
}
