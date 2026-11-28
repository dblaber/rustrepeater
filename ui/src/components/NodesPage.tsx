import { MapPin } from "lucide-react";
import { usePoll } from "../hooks/usePoll";
import { get, type Neighbour } from "../api";
import { useToken } from "../context/TokenContext";
import { latLon, relative, snrDba } from "../format";
import { useNow } from "../hooks/useNow";

interface NodesData { count: number; nodes: Neighbour[] }

export function NodesPage() {
  const { token } = useToken();
  const { data, error } = usePoll<NodesData>(() => get<NodesData>("/api/nodes?n=100", token), 3000, [token]);
  const now = useNow();

  if (error && !data) {
    return (
      <div className="card pad">
        <div className="empty"><div className="big">⚠</div><p>Could not read the neighbour table.</p></div>
      </div>
    );
  }

  const nodes = data?.nodes ?? [];

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Neighbours</h1>
          <div className="sub">
            {data ? `${data.count} heard in the recent window` : "loading…"} — strongest link first
          </div>
        </div>
      </div>

      <div className="card">
        {nodes.length === 0 ? (
          <div className="empty">
            <div className="big">◉</div>
            Nothing heard yet — the table fills in as frames arrive.
          </div>
        ) : (
          <table className="data">
            <thead>
              <tr><th>ID</th><th>Proto</th><th>Name</th><th>Kind</th><th>Heard</th><th>Last seen</th><th>RSSI / SNR</th><th>Position</th></tr>
            </thead>
            <tbody>
              {nodes.map((n) => (
                <tr key={n.id}>
                  <td className="mono">{n.id}</td>
                  <td><span className={`badge ${n.proto === "meshcore" ? "violet" : "blue"}`}>{n.proto === "meshcore" ? "MC" : "MT"}</span></td>
                  <td>{n.name ?? "—"}</td>
                  <td>{n.kind ?? "—"}</td>
                  <td className="mono">{n.heard}</td>
                  <td className="mono">{relative(n.last_seen, now)}</td>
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
                    ) : "—"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </>
  );
}
