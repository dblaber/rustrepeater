/** Tiny formatting helpers — the dashboard's numbers must read the same way everywhere. */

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

export function snrDba(snr4: number): string {
  return `${(snr4 / 4).toFixed(1)} dB`;
}

export function rssiDba(rssi: number): string {
  return `${rssi} dBm`;
}

export function latLon(deg: number | null): string {
  if (deg === null) return "—";
  return (deg / 1e6).toFixed(5);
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
