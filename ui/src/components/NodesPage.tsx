import { useEffect, useMemo, useState } from "react";
import { MapPin } from "lucide-react";
import { usePoll } from "../hooks/usePoll";
import { get, type Neighbour } from "../api";
import { useToken } from "../context/TokenContext";
import { latLon, relative, snrDba } from "../format";
import { useNow } from "../hooks/useNow";
import "../styles/nodes.css";

interface NodesData {
  count: number;
  nodes: Neighbour[];
}

type SortKey = "last_seen" | "direct_seen" | "snr" | "rssi" | "heard" | "name";

interface Sort {
  key: SortKey;
  /** Whether direct neighbours are pulled above everything else. */
  directFirst: boolean;
}

const SORT_KEY = "rustrepeater.nodes.sort";
const DIRECT_KEY = "rustrepeater.nodes.direct";
const NO_NAME = "￿"; // sorts after every real name in the name order

/** Label, plus the order and tie-break the page then prints in its subtitle —
 *  a table whose order is invisible reads as arbitrary. */
const SORTS: Array<{ key: SortKey; label: string; order: string }> = [
  { key: "last_seen", label: "Recently heard", order: "newest last-seen first, best SNR breaks a tie" },
  { key: "direct_seen", label: "Recently direct", order: "newest direct hear first, never-direct last" },
  { key: "snr", label: "Best SNR", order: "best measured SNR first" },
  { key: "rssi", label: "Strongest signal", order: "strongest last-heard RSSI first" },
  { key: "heard", label: "Most heard", order: "most frames first" },
  { key: "name", label: "Name", order: "A–Z, nameless Meshtastic ids last" },
];

/** The row's latest hop count: `Some(0)` is our own antenna hearing the node
 *  itself. `null` is not "direct" — it is a row we have no hop information for,
 *  and it sorts with the relayed rows rather than claiming a hear it did not get. */
const isDirect = (n: Neighbour) => n.hops === 0;

function sortRows(rows: Neighbour[], sort: Sort): Neighbour[] {
  const cmp: Record<SortKey, (a: Neighbour, b: Neighbour) => number> = {
    last_seen: (a, b) => b.last_seen - a.last_seen || (b.snr4 ?? -9999) - (a.snr4 ?? -9999),
    direct_seen: (a, b) => (b.direct_seen ?? 0) - (a.direct_seen ?? 0) || b.last_seen - a.last_seen,
    snr: (a, b) => (b.snr4 ?? -9999) - (a.snr4 ?? -9999) || b.last_seen - a.last_seen,
    rssi: (a, b) => (b.rssi ?? -999) - (a.rssi ?? -999) || b.last_seen - a.last_seen,
    heard: (a, b) => b.heard - a.heard || b.last_seen - a.last_seen,
    name: (a, b) => (a.name ?? NO_NAME).localeCompare(b.name ?? NO_NAME) || b.last_seen - a.last_seen,
  };
  const fn = cmp[sort.key];
  return [...rows].sort((a, b) => {
    if (sort.directFirst) {
      const d = Number(isDirect(b)) - Number(isDirect(a));
      if (d !== 0) return d;
    }
    return fn(a, b);
  });
}

function readStored(): Sort {
  let key: SortKey = "last_seen";
  let directFirst = true;
  try {
    const raw = localStorage.getItem(SORT_KEY);
    if (raw && SORTS.some((s) => s.key === raw)) key = raw as SortKey;
    // Direct-first is the default: the question an operator asks this table is
    // "which of these can I actually reach", and the daemon's own order (newest
    // first) buries that among the repeaters' copies of distant nodes.
    directFirst = localStorage.getItem(DIRECT_KEY) !== "0";
  } catch {
    /* private mode: keep the defaults */
  }
  return { key, directFirst };
}

export function NodesPage() {
  const { token } = useToken();
  const { data, error } = usePoll<NodesData>(() => get<NodesData>("/api/nodes?n=500", token), 3000, [token]);
  const now = useNow();
  const [sort, setSort] = useState<Sort>(readStored);

  useEffect(() => {
    try {
      localStorage.setItem(SORT_KEY, sort.key);
      localStorage.setItem(DIRECT_KEY, sort.directFirst ? "1" : "0");
    } catch {
      /* nothing to persist to */
    }
  }, [sort]);

  if (error && !data) {
    return (
      <div className="card pad">
        <div className="empty">
          <div className="big">⚠</div>
          <p>Could not read the neighbour table.</p>
        </div>
      </div>
    );
  }

  const nodes = data?.nodes ?? [];
  const direct = nodes.filter(isDirect).length;
  // Three counts, not two. A row whose hop pair could not be read (a restored
  // table, a header with `hop_limit` above `hop_start`) is not "via a relay":
  // calling it that would claim the page knows something the frame did not say.
  const unknown = nodes.filter((n) => n.hops === null || n.hops === undefined).length;
  const relayed = nodes.length - direct - unknown;
  const rows = useMemo(() => sortRows(nodes, sort), [nodes, sort]);
  const chosen = SORTS.find((s) => s.key === sort.key) ?? SORTS[0];

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Neighbours</h1>
          <div className="sub">
            {data ? `${data.count} heard in the recent window` : "loading…"} · {chosen.order}
            {sort.directFirst ? " · direct first" : ""}
          </div>
        </div>
      </div>

      <div className="card pad">
        <div className="nodes-bar">
          <label className="field">
            <span>Sort by</span>
            <select value={sort.key} onChange={(e) => setSort((s) => ({ ...s, key: e.target.value as SortKey }))}>
              {SORTS.map((s) => (
                <option key={s.key} value={s.key}>
                  {s.label}
                </option>
              ))}
            </select>
          </label>
          <label className="nodes-check" title="Put nodes our own antenna heard before everything else">
            <input
              type="checkbox"
              checked={sort.directFirst}
              onChange={(e) => setSort((s) => ({ ...s, directFirst: e.target.checked }))}
            />
            <span>Direct first</span>
          </label>
          <div className="nodes-tally">
            <span className="badge teal">{direct} direct</span>
            <span className="badge dim">{relayed} via a relay</span>
            {unknown > 0 ? <span className="badge dim">{unknown} without hop info</span> : null}
          </div>
        </div>
        {sort.directFirst && direct === 0 ? (
          // The box is ticked and nothing moved, which looks broken unless the
          // page says why: the option can only order rows the radio heard itself.
          <div className="hist-label" style={{ marginTop: 8 }}>
            Direct first is on, and no node in this window has been heard direct — the order below is the sort&rsquo;s
            alone.
          </div>
        ) : null}
        <p className="n">
          <b>Direct</b> means our own antenna heard that node&rsquo;s own transmission: a Meshtastic header whose{" "}
          <code>hop_limit</code> had not moved from <code>hop_start</code>, or a MeshCore advert with an empty flood
          path. Every other row is a <em>repeater&rsquo;s copy</em> of someone else&rsquo;s frame, so its RSSI describes
          the repeater, not that node. Both columns are the <em>latest</em> sighting — the Direct column is the last
          time we heard it ourselves, which is how a node that has moved out of range reads differently from one we have
          never reached.
        </p>
      </div>

      <div className="card">
        {rows.length === 0 ? (
          <div className="empty">
            <div className="big">◉</div>
            Nothing heard yet — the table fills in as frames arrive.
          </div>
        ) : (
          <table className="data">
            <thead>
              <tr>
                <th>ID</th>
                <th>Proto</th>
                <th>Name</th>
                <th>Kind</th>
                <th>Heard</th>
                <th>Last seen</th>
                <th>Direct</th>
                <th>RSSI / SNR</th>
                <th>Position</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((n) => (
                <tr key={n.id} className={isDirect(n) ? "direct" : undefined}>
                  <td className="mono">{n.id}</td>
                  <td>
                    <span className={`badge ${n.proto === "meshcore" ? "violet" : "blue"}`}>
                      {n.proto === "meshcore" ? "MC" : "MT"}
                    </span>
                  </td>
                  <td>{n.name ?? "—"}</td>
                  <td>{n.kind ?? "—"}</td>
                  <td className="mono">{n.heard}</td>
                  <td className="mono">
                    {relative(n.last_seen, now)}
                    <br />
                    <span className="hist-label">
                      {n.hops === 0
                        ? "heard direct"
                        : n.hops
                          ? `via ${n.hops} relay${n.hops > 1 ? "s" : ""}`
                          : "hops unknown"}
                    </span>
                  </td>
                  <td className="mono">
                    {n.direct_seen ? relative(n.direct_seen, now) : <span className="hist-label">never direct</span>}
                  </td>
                  <td className="mono">
                    {n.rssi !== null ? `${n.rssi} dBm` : "—"}
                    <br />
                    <span className="hist-label">{n.snr4 !== null ? snrDba(n.snr4) : "no SNR"}</span>
                  </td>
                  <td className="mono">
                    {n.lat !== null && n.lon !== null ? (
                      <span title={`${n.lat}, ${n.lon}`}>
                        <MapPin size={12} style={{ verticalAlign: "-2px", marginRight: 5 }} />
                        {latLon(n.lat)}, {latLon(n.lon)}
                      </span>
                    ) : (
                      "—"
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      <p className="n" style={{ padding: "0 4px" }}>
        Meshtastic rows come from cleartext headers, MeshCore ones from signed adverts — a group text carries no identity
        to record. <code>hops</code> and <code>direct_seen</code> describe the last frame heard, not the best one ever.
        Rows older than <code>[neighbours] ttl_s</code> are dropped, and the order is the page&rsquo;s: the daemon
        answers newest-first.
      </p>
    </>
  );
}
