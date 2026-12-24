/** Tiny formatting helpers — the dashboard's numbers must read the same way everywhere. */

/** Display the two mesh protocols with their product names, never their API slugs. */
export function protocolLabel(protocol: string | null | undefined): string {
  if (protocol === "meshtastic") return "Meshtastic";
  if (protocol === "meshcore") return "MeshCore";
  return protocol ?? "unknown";
}

/** The UI keeps commit IDs readable without discarding the full API value. */
export function shortHash(hash: string | null | undefined): string | null {
  const value = hash?.trim();
  return value ? value.slice(0, 7) : null;
}

/**
 * One line naming a daemon's build: the release tag when the built commit is
 * tagged, the package version otherwise, and a seven-character commit hash
 * whenever the build recorded one. The library stamp (`libs`, the rustmesh
 * family the binary links) rides at the end with its **tag when it has one,
 * its version otherwise**, so the line always says `rustmesh 0.1.0` (or
 * `rustmesh v0.1.0` for a tagged release) even when a full hash is
 * unavailable. A workspace library keeps the compact line free of a hash that
 * would only repeat the daemon's; the About dialog carries the full values.
 * Nulls are dropped, never printed — an empty clause would read as a fact
 * ("undefined · a181fee") this codebase does not have.
 */
export function buildLine(b: {
  version?: string | null;
  tag?: string | null;
  commit?: string | null;
  libs?: {
    name?: string | null;
    version?: string | null;
    source?: string | null;
    tag?: string | null;
    commit?: string | null;
  } | null;
}): string {
  const head = b.tag || b.version || "";
  const commit = shortHash(b.commit);
  const daemon = [head, commit ? `(${commit})` : null].filter(Boolean).join(" ");
  if (!b.libs) return daemon;

  const libCommit = b.libs.source === "workspace" ? null : shortHash(b.libs.commit);
  const lib = [
    b.libs.name || "rustmesh",
    b.libs.tag || b.libs.version,
    libCommit ? `(${libCommit})` : null,
  ]
    .filter(Boolean)
    .join(" ");
  return [daemon, lib].filter(Boolean).join(" · ");
}

/** A build stamp as a UTC date/time. The epoch is the daemon's, never the
 * browser's clock; null is unknown and stays unknown. */
export function utcDateTime(epoch?: number | null): string | null {
  if (!epoch || epoch <= 0) return null;
  const d = new Date(epoch * 1000);
  if (Number.isNaN(d.getTime())) return null;
  return `${d.toISOString().slice(0, 19).replace("T", " ")} UTC`;
}

export function freqMHz(hz: number): string {
  return (hz / 1e6).toFixed(3);
}

export function ms(n: number): string {
  if (n < 1000) return `${n} ms`;
  if (n < 60_000) return `${(n / 1000).toFixed(2)} s`;
  return `${(n / 60_000).toFixed(1)} min`;
}

export function dutyPct(used: number, budget: number): string {
  if (budget <= 0) return "—";
  return `${((used / budget) * 100).toFixed(1)}%`;
}

export function clock(unix: number): string {
  const d = new Date(unix * 1000);
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

export function relative(unix: number, now: number): string {
  if (!unix) return "—";
  const s = Math.max(0, now - unix);
  if (s < 5) return "just now";
  if (s < 60) return `${s} s ago`;
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return `${Math.floor(s / 86400)} d ago`;
}

export function uptime(started: number, now: number): string {
  const s = Math.max(0, now - started);
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min ${s % 60} s`;
  const h = Math.floor(s / 3600);
  return `${h} h ${Math.floor((s % 3600) / 60)} min`;
}

/**
 * How long until an absolute Unix deadline, or null when there is no deadline.
 * A deadline already past reads `due now` rather than a negative countdown: the
 * schedule is due and the run has not put it on air yet, which is a different
 * fact from "in −4 s" and the one an operator acts on.
 */
export function countdown(target: number | null | undefined, now: number): string | null {
  if (target === null || target === undefined) return null;
  const s = target - now;
  if (s <= 0) return "due now";
  if (s < 60) return `in ${s} s`;
  if (s < 3600) return `in ${Math.floor(s / 60)} min`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return m ? `in ${h} h ${m} min` : `in ${h} h`;
}

/** A schedule's period, in the unit a human reads it in. Both identity schedules
 * are hours long by the server's own floor, so minutes is already the fine unit. */
export function period(seconds: number): string {
  if (seconds < 120) return `${seconds} s`;
  if (seconds < 5400) return `${Math.round(seconds / 60)} min`;
  if (seconds < 172_800) return `${trim(seconds / 3600)} h`;
  return `${trim(seconds / 86_400)} days`;
}

/** 1.5 h, not 1.5000000000000002 h — a period is a rounded thing. */
function trim(n: number): string {
  return String(Math.round(n * 10) / 10);
}

/** A millisecond figure the daemon computed as a float (a CAD preamble is
 * 131.1000010351562 ms in the JSON and 131.1 ms on the page). Same rounding as
 * `trim`: a duration is a rounded thing, and a raw float reads as a bug. */
export function msTrim(n: number | null | undefined): string | null {
  return n == null ? null : String(Math.round(n * 10) / 10);
}

/**
 * One channel-utilization figure, in one shape everywhere it is printed.
 *
 * The daemon's `channel_util_pct` / `tx_util_pct` are a **floor** only when
 * `lower_bound` is true: measured CAD rows, or a dwell row with more than the
 * edge tolerance unaccounted for. A floor is printed as one, because a percentage
 * without it is a claim the run did not make.
 * A floor keeps its marker even at zero: `≥ 0.0 %` says the observed airtime
 * was zero, while unobserved air may still have been busy.
 *
 * `null` is unmeasured — this run has no airtime for that slot yet — and it is an
 * em dash, never 0 %. `lowerBound: false` only suppresses the marker within the
 * daemon's edge tolerance; it is not a claim of complete coverage. An undefined
 * flag from an older daemon is unknown, not false.
 */
export function utilPct(
  pct: number | null | undefined,
  lowerBound?: boolean | null,
): string {
  if (typeof pct !== "number" || !Number.isFinite(pct)) return "—";
  return lowerBound === true ? `≥ ${pct.toFixed(1)} %` : `${pct.toFixed(1)} %`;
}

/** Why a utilization figure is (or is not) a floor, in the shape the daemon
 * answered. Shared by every surface that prints one (NoisePanel, the Overview's
 * slot cards, the Metrics slots table) so the sentence cannot drift between
 * them. `null` is unmeasured, not a complete window. A measured CAD row is a
 * floor; a dwell row is one only beyond the daemon's edge tolerance. */
export function utilWhy(cad: boolean, lower: boolean | null | undefined): string {
  if (lower === undefined) return "heard + TX airtime over the window; floor status unknown";
  if (lower === null) return "heard + TX airtime over the window; unmeasured";
  if (cad) return "heard + TX airtime over the window; a floor, because CAD samples the air";
  return lower
    ? "heard + TX airtime over the window; a floor — the plan did not hold it"
    : "heard + TX airtime over the window; no floor marker after the edge tolerance";
}

export function snrDba(snr4: number): string {
  return `${(snr4 / 4).toFixed(1)} dB`;
}

export function rssiDba(rssi: number): string {
  return `${rssi} dBm`;
}

/**
 * Format one coordinate the daemon answered in **degrees**, to the resolution of
 * the `lat_e6` pair the state file carries (1e-6° ≈ 0.11 m). `null` is "this node
 * has never published a position", and it is shown as an em dash, never as 0.
 *
 * The daemon does the unit conversion — Meshtastic's `latitude_i` is deg×1e-7, a
 * MeshCore advert's `lat` is deg×1e-6 — so no page divides anything here.
 */
export function latLon(deg: number | null | undefined): string {
  if (deg === null || deg === undefined) return "—";
  return deg.toFixed(5);
}

/** Parse the daemon's "t=000000.123s" log-line prefix into (ts, rest). */
export function splitEventLine(line: string): { t: string; rest: string } {
  const m = /^t=(\d+\.\d+)s(.*)$/.exec(line);
  if (m) return { t: m[1], rest: m[2] };
  return { t: "", rest: line };
}

export function formatNumber(n: number): string {
  return n.toLocaleString("en-US");
}
