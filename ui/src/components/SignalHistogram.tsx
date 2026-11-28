/**
 * Passive RSSI histogram: 16 buckets from −124 dBm in 4 dB steps.
 *
 * An empty bucket is `.none`, never `.empty`: the app-wide `.empty` is the
 * "nothing here" placeholder *block* (44 px of padding), and as a bucket
 * modifier it gave a 3 px bar 88 px of box, so the strip drew up and over the
 * caption beside it. Heights are percentages of `.hist`'s fixed 44 px.
 */

export function SignalHistogram({ hist }: { hist: number[] }) {
  const max = Math.max(1, ...hist);
  return (
    <div className="hist" role="img" aria-label="RSSI histogram">
      {hist.map((n, i) => (
        <div key={i} className={`bar${n === 0 ? " none" : ""}`} style={{ height: `${Math.max(6, (n / max) * 100)}%` }} title={`${-124 + i * 4} dBm: ${n}`} />
      ))}
    </div>
  );
}
