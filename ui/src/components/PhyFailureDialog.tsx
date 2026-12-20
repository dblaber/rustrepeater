import { useEffect, useRef, useState } from "react";
import { AlertTriangle, RefreshCw, X } from "lucide-react";
import {
  getPhyFailures,
  type PhyFailureRow,
  type PhyFailuresData,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { clock, protocolLabel, relative } from "../format";
import { useNow } from "../hooks/useNow";
import "../styles/packet.css";
import "../styles/phy.css";

type Kind = "all" | "crc" | "header";

interface Props {
  open: boolean;
  onClose: () => void;
}

/** A recent LoRa PHY-failure list and one failure's captured bytes.
 * The daemon does the parsing; this component only renders what it answered. */
export function PhyFailureDialog({ open, onClose }: Props) {
  const credential = useAuth().version();
  const now = useNow(1);
  const [kind, setKind] = useState<Kind>("all");
  const [revision, setRevision] = useState(0);
  const [data, setData] = useState<PhyFailuresData | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [selected, setSelected] = useState<number | null>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    let live = true;
    setData(null);
    setProblem(null);
    getPhyFailures(100, kind === "all" ? undefined : kind)
      .then((answer) => {
        if (live) setData(answer);
      })
      .catch((error: unknown) => {
        if (live) setProblem(error instanceof Error ? error.message : String(error));
      });
    return () => {
      live = false;
    };
  }, [open, credential, kind, revision]);

  useEffect(() => {
    if (!open) return;
    setSelected(null);
  }, [open, kind]);

  // Same modal contract as the packet viewer: Escape, a focus trap, and no
  // scrolling behind the dialog. The close button is the first focus target.
  useEffect(() => {
    if (!open) return;
    const FOCUSABLE =
      'button:not([disabled]), summary, a[href], [tabindex]:not([tabindex="-1"])';
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        onClose();
        return;
      }
      if (event.key !== "Tab") return;
      const card = cardRef.current;
      if (!card) return;
      const focusable = card.querySelectorAll<HTMLElement>(FOCUSABLE);
      if (focusable.length === 0) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement;
      if (event.shiftKey) {
        if (active === first || !card.contains(active)) {
          event.preventDefault();
          last.focus();
        }
      } else if (active === last || !card.contains(active)) {
        event.preventDefault();
        first.focus();
      }
    };
    const previous = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    window.addEventListener("keydown", onKey);
    closeRef.current?.focus();
    return () => {
      document.body.style.overflow = previous;
      window.removeEventListener("keydown", onKey);
    };
  }, [open, onClose]);

  if (!open) return null;

  const rows = data?.events ?? [];
  const row = rows.find((candidate) => candidate.seq === selected) ?? rows[0] ?? null;

  return (
    <div
      className="pv-gate"
      role="dialog"
      aria-modal="true"
      aria-label="LoRa PHY failure viewer"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="pv-card card phy-card" ref={cardRef}>
        <header className="pv-head">
          <div>
            <h2>LoRa PHY failures</h2>
            <p className="n">
              {data
                ? `${data.heard.toLocaleString()} this run · ${data.retained.toLocaleString()} retained`
                : "recent CRC and header failures"}
            </p>
          </div>
          <button ref={closeRef} className="btn icon-only" onClick={onClose} aria-label="Close">
            <X size={16} />
          </button>
        </header>

        <div className="phy-toolbar">
          <div className="window-pick" role="group" aria-label="failure kind">
            {(["all", "crc", "header"] as Kind[]).map((value) => (
              <button
                key={value}
                type="button"
                className={`btn sm ghost${kind === value ? " on" : ""}`}
                aria-pressed={kind === value}
                onClick={() => setKind(value)}
              >
                {value === "all" ? "All" : value === "crc" ? "CRC" : "Header"}
              </button>
            ))}
          </div>
          <button
            type="button"
            className="btn sm ghost"
            onClick={() => setRevision((value) => value + 1)}
            disabled={!data && !problem}
          >
            <RefreshCw size={14} />
            Refresh
          </button>
        </div>

        {data && ((data.sources?.length ?? 0) > 0 || (data.unsourced ?? 0) > 0) ? (
          <SourceTally data={data} kind={kind} />
        ) : null}

        {problem ? (
          <div className="notice warn">
            <AlertTriangle size={15} />
            <div>
              <strong>Could not read PHY failures</strong>
              <p className="n">{problem}</p>
            </div>
          </div>
        ) : null}

        {!problem && !data ? <div className="pv-reading">Reading PHY failures…</div> : null}

        {data && rows.length === 0 ? (
          <div className="phy-empty">
            <b>No {kind === "all" ? "CRC or header" : kind} failures retained</b>
            <p className="n">This run has not recorded one in the current window.</p>
          </div>
        ) : null}

        {data && rows.length > 0 ? (
          <div className="phy-layout">
            <div className="phy-list" aria-label="Recent PHY failures">
              {rows.map((item) => (
                <button
                  key={item.seq}
                  type="button"
                  className={`phy-row${row?.seq === item.seq ? " on" : ""}`}
                  aria-pressed={row?.seq === item.seq}
                  onClick={() => setSelected(item.seq)}
                >
                  <span className="phy-row-head">
                    <span className={`phy-kind ${item.kind === "header" ? "header" : "crc"}`}>
                      {item.kind === "header" ? "Header" : "CRC"}
                    </span>
                    <span className="mono">{item.slot}</span>
                    {row?.seq === item.seq ? <span className="phy-viewing">viewing</span> : null}
                  </span>
                  <span className="phy-row-address">
                    {rowAddress(item)}
                  </span>
                  <span className="phy-row-meta">
                    {formatTime(item.ts, now)} · {byteCount(item.raw_hex)} B captured
                  </span>
                </button>
              ))}
            </div>

            {row ? <FailureDetail row={row} now={now} /> : null}
          </div>
        ) : null}

      </div>
    </div>
  );
}

/** The ring-wide tally the daemon answers in `sources`: which header
 * addresses fail most, under the same claim rules as the rows. The kind
 * filter scopes it server-side, so the breakdown shows only for "All". */
function SourceTally({ data, kind }: { data: PhyFailuresData; kind: Kind }) {
  const sources = data.sources ?? [];
  const unsourced = data.unsourced ?? 0;
  return (
    <section className="phy-sources" aria-label="Most failed sources">
      <div className="phy-sources-head">
        <b>Most failed sources</b>
        <span className="n">retained ring · unverified header reads</span>
      </div>
      {sources.length > 0 ? (
        <ul className="phy-sources-list">
          {sources.slice(0, 5).map((s) => (
            <li key={s.from}>
              <span className="phy-src-who">
                <span className="mono">{s.from}</span>
                {s.name ? <span> · {s.name}</span> : null}
                {s.known ? <span className="n"> · known neighbour</span> : null}
              </span>
              <span className="phy-src-count mono">
                {s.count}
                {kind === "all" ? (
                  <span className="n">
                    {" "}
                    ({s.crc} CRC · {s.header} header)
                  </span>
                ) : null}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
      {unsourced > 0 ? (
        <p className="n">{unsourced} of the retained failures carry no readable sender.</p>
      ) : null}
      {data.sources_note ? <p className="n phy-sources-note">{data.sources_note}</p> : null}
    </section>
  );
}

function address(
  id: string | undefined,
  name: string | undefined,
  known: boolean,
  target = false,
): string {
  if (!id) return "not readable";
  const upper = id.toUpperCase();
  if (target && upper === "FFFFFFFF") return "broadcast";
  if (upper === "00000000" || upper === "FFFFFFFF") return "invalid address";
  if (name) return `${id} · ${name}${known ? " (known neighbour)" : ""}`;
  return known ? `${id} · known neighbour` : id;
}

function hashByte(value: number | undefined): string {
  return value == null ? "?" : `0x${value.toString(16).padStart(2, "0")}`;
}

function rowAddress(row: PhyFailureRow): string {
  if (row.from || row.to) {
    return `${address(row.from, row.from_name, row.from_known)} → ${address(
      row.to,
      row.to_name,
      row.to_known,
      true,
    )}`;
  }
  if (row.protocol === "meshcore") {
    if (row.mc_src_hash != null || row.mc_dest_hash != null) {
      return `src ${hashByte(row.mc_src_hash)} → dest ${hashByte(row.mc_dest_hash)} (hashes)`;
    }
    return row.packet ? `${row.packet} · no sender identity` : "no sender identity";
  }
  return "not readable";
}

function byteCount(hex: string | undefined): number {
  return hex ? Math.floor(hex.length / 2) : 0;
}

function formatTime(ts: number, now: number): string {
  if (!Number.isFinite(ts) || ts <= 0) return "time unknown";
  return `${clock(ts)} · ${relative(ts, now)}`;
}

function hexLines(hex: string): string {
  const bytes = hex.match(/.{1,2}/g) ?? [];
  const rows: string[] = [];
  for (let i = 0; i < bytes.length; i += 16) {
    rows.push(`${i.toString(16).padStart(4, "0")}  ${bytes.slice(i, i + 16).join(" ")}`);
  }
  return rows.join("\n");
}

function FailureDetail({ row, now }: { row: PhyFailureRow; now: number }) {
  const signal =
    row.rssi == null
      ? "not measured"
      : `${row.rssi} dBm${row.snr == null ? "" : ` · SNR ${row.snr.toFixed(2)} dB`}`;
  const captured = byteCount(row.raw_hex);
  const reported = Number.isFinite(row.len) ? `${row.len} B reported` : "length unknown";
  const from = row.from
    ? address(row.from, row.from_name, row.from_known)
    : row.mc_src_hash != null
      ? `source hash ${hashByte(row.mc_src_hash)} (not a node id)`
      : row.protocol === "meshcore"
        ? "no sender identity"
        : "not readable";
  const target = row.to
    ? address(row.to, row.to_name, row.to_known, true)
    : row.mc_dest_hash != null
      ? `destination hash ${hashByte(row.mc_dest_hash)} (not a node id)`
      : row.protocol === "meshcore"
        ? "no target identity"
        : "not readable";
  const facts: Array<[string, string, boolean?]> = [
    ["Protocol", protocolLabel(row.protocol)],
    ["Failure", row.kind === "header" ? "Header error" : "CRC error"],
    ["Slot", row.slot],
    ["IRQ", Number.isFinite(row.irq) ? `0x${row.irq.toString(16).toUpperCase().padStart(4, "0")}` : "unknown"],
    ["FIFO", `${reported} · ${captured} B captured`],
    ["Signal", signal],
    ["From", from],
    ["Target", target],
    ["Received", formatTime(row.ts, now)],
  ];
  if (row.id) facts.push(["Message id", row.id, true]);
  if (row.hop_limit != null || row.hop_start != null) {
    facts.push([
      "Hop limit / start",
      `${row.hop_limit ?? "?"} / ${row.hop_start ?? "?"}`,
      true,
    ]);
  }
  if (row.channel_hash != null) {
    facts.push(["Channel hash", `0x${row.channel_hash.toString(16).padStart(2, "0")}`, true]);
  }
  if (row.packet) facts.push(["MeshCore type", row.packet, true]);
  if (row.path) facts.push(["Relay path", row.path, true]);
  if (row.mc_dest_hash != null || row.mc_src_hash != null) {
    facts.push([
      "Unicast hashes",
      `${hashByte(row.mc_dest_hash)} ← ${hashByte(row.mc_src_hash)}`,
      true,
    ]);
  }

  return (
    <section className="phy-detail" aria-label="Selected PHY failure">
      <p className="pv-summary">{row.summary}</p>
      <dl className="pv-facts">
        {facts.map(([label, value, mono]) => (
          <div className="pv-f" key={label}>
            <dt className="pv-k">{label}</dt>
            <dd className={mono ? "pv-v mono" : "pv-v"}>{value}</dd>
          </div>
        ))}
      </dl>

      {(row.caveats?.length ?? 0) > 0 ? (
        <ul className="pv-caveats">
          {(row.caveats ?? []).map((caveat, index) => (
            <li key={`${index}:${caveat}`}>
              <AlertTriangle size={14} />
              <span>{caveat}</span>
            </li>
          ))}
        </ul>
      ) : null}

      <details className="pv-bytes-details phy-bytes-details">
        <summary className="pv-bytes-summary">
          FIFO bytes
          <span className="n">{captured} captured · {reported}</span>
        </summary>
        <div className="phy-bytes-body">
          {row.raw_hex ? (
            <>
              <p className="pv-bytes-label">Raw FIFO dump — unverified bytes, not plaintext</p>
              <pre className="pv-bytes">{hexLines(row.raw_hex)}</pre>
            </>
          ) : (
            <p className="n">No FIFO bytes were captured.</p>
          )}
          {row.header_hex ? (
            <>
              <p className="pv-bytes-label">Protocol header bytes ({byteCount(row.header_hex)} B)</p>
              <pre className="pv-bytes">{hexLines(row.header_hex)}</pre>
            </>
          ) : null}
          {row.payload_hex ? (
            <>
              <p className="pv-bytes-label">Bytes after the header ({byteCount(row.payload_hex)} B) — not decrypted</p>
              <pre className="pv-bytes">{hexLines(row.payload_hex)}</pre>
            </>
          ) : null}
        </div>
      </details>
    </section>
  );
}
