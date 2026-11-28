/** Passive RSSI histogram: 16 buckets from −124 dBm in 4 dB steps. */

export function SignalHistogram({ hist }: { hist: number[] }) {
  const max = Math.max(1, ...hist);
  return (
    <div className="hist" role="img" aria-label="RSSI histogram">
      {hist.map((n, i) => (
        <div key={i} className={`bar${n === 0 ? " empty" : ""}`} style={{ height: `${Math.max(6, (n / max) * 100)}%` }} title={`${-124 + i * 4} dBm: ${n}`} />
      ))}
    </div>
  );
}
