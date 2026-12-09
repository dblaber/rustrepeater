import { useEffect, useRef, useState } from "react";
import { AlertTriangle, Check, Copy, X } from "lucide-react";
import { ApiError, getPacket, type PacketDetail } from "../api";
import { useAuth } from "../context/AuthContext";
import { clock, relative, snrDba } from "../format";
import { useNow } from "../hooks/useNow";
import "../styles/packet.css";

/**
 * One heard frame, read all the way down: the row the feed showed, the bytes
 * behind it and the daemon's own interpretation of them.
 *
 * The rule the dialog is built around is the one the feed already keeps — **the
 * page may only claim what the daemon told it**. Every line here comes out of
 * `GET /api/snoop/packet/<seq>`; nothing is re-decoded in the browser, and the
 * interpretation section is the daemon's `view` object printed, not a decoder of
 * our own. A frame no armed channel opened gets the daemon's reason, not a blank
 * panel that reads like a bug in the reader's config, and a cursor the ring has
 * evicted gets the daemon's `aged_out` note rather than an empty dialog.
 *
 * The bytes are rendered **last, collapsibly and in this order on purpose**:
 * the API serialises a flat object, so the key order in the JSON is arbitrary
 * and only this component decides what the operator reads first — and the raw
 * hex is the least-read part, held behind a disclosure the reader opens on
 * purpose.
 */

/** What to open: a snoop cursor, or `latest` with the filters the caller's own
 * feed is using so the newest row is one that feed could have shown. */
export interface ViewerTarget {
  seq: number | "latest";
  /** How the caller describes this target in the dialog's title. */
  label: string;
  filters?: Record<string, string | number | boolean>;
}

interface Props {
  target: ViewerTarget | null;
  onClose: () => void;
}

export function PacketViewerDialog({ target, onClose }: Props) {
  const credential = useAuth().version();
  const now = useNow(1);
  const [row, setRow] = useState<PacketDetail | null>(null);
  const [problem, setProblem] = useState<{ title: string; note?: string } | null>(null);
  const [copied, setCopied] = useState(false);
  const closeRef = useRef<HTMLButtonElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);

  // One fetch per opened target. A dialog that re-fetched on a timer would
  // replace the frame under a reader who is still reading it: this is a look at
  // one row, not a live surface.
  useEffect(() => {
    if (!target) return;
    let live = true;
    setRow(null);
    setProblem(null);
    setCopied(false);
    getPacket(target.seq, target.filters)
      .then((d) => {
        if (live) setRow(d);
      })
      .catch((e: unknown) => {
        if (!live) return;
        if (e instanceof ApiError && e.code === "aged_out") {
          const note = (e.detail as { note?: string } | null)?.note;
          setProblem({
            title: "That frame is no longer in the daemon's ring",
            note: note ?? e.message,
          });
        } else if (e instanceof ApiError) {
          setProblem({ title: e.message });
        } else {
          setProblem({ title: String(e) });
        }
      });
    return () => {
      live = false;
    };
  }, [credential, target?.seq, JSON.stringify(target?.filters ?? {})]);

  // Escape closes, Tab is trapped inside the dialog, and the document behind
  // a modal stops scrolling: `/snoop` scrolls the document itself, so a wheel
  // over this dialog would otherwise move the feed the reader is no longer
  // looking at. Focus first lands on the close button, which is the one
  // control a reader of a dialog modal can reach without having seen it.
  useEffect(() => {
    if (!target) return;
    const FOCUSABLE =
      'button:not([disabled]), summary, a[href], [tabindex]:not([tabindex="-1"])';
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        onClose();
        return;
      }
      if (e.key !== "Tab") return;
      const card = cardRef.current;
      if (!card) return;
      const focusable = card.querySelectorAll<HTMLElement>(FOCUSABLE);
      if (focusable.length === 0) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement;
      if (e.shiftKey) {
        if (active === first || !card.contains(active)) {
          e.preventDefault();
          last.focus();
        }
      } else if (active === last || !card.contains(active)) {
        e.preventDefault();
        first.focus();
      }
    };
    const prev = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    window.addEventListener("keydown", onKey);
    closeRef.current?.focus();
    return () => {
      document.body.style.overflow = prev;
      window.removeEventListener("keydown", onKey);
    };
  }, [target, onClose]);

  if (!target) return null;

  return (
    <div
      className="pv-gate"
      role="dialog"
      aria-modal="true"
      aria-label="Packet viewer"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="pv-card card" ref={cardRef}>
        <header className="pv-head">
          <div>
            <h2>Packet {typeof target.seq === "number" ? `#${target.seq}` : "— newest"}</h2>
            <p className="n">{target.label}</p>
          </div>
          <button ref={closeRef} className="btn icon-only" onClick={onClose} aria-label="Close">
            <X size={16} />
          </button>
        </header>

        {problem && (
          <div className="notice warn">
            <AlertTriangle size={15} />
            <div>
              <strong>{problem.title}</strong>
              {problem.note && <p className="n">{problem.note}</p>}
            </div>
          </div>
        )}

        {!problem && !row && <div className="pv-reading">Reading that frame…</div>}

        {row && (
          <>
            <Where row={row} now={now} />
            <Interpretation row={row} />
            <Bytes
              row={row}
              copied={copied}
              onCopy={async () => {
                const text = row.plain_hex ?? row.raw_hex ?? "";
                if (!text) return;
                try {
                  await navigator.clipboard.writeText(text);
                  setCopied(true);
                } catch {
                  // A non-secure origin has no clipboard API. The hex is on the
                  // page and selectable, so the refusal is not reported as a
                  // failure the reader has to act on.
                }
              }}
            />
          </>
        )}
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------ where it came from --- */

/**
 * The row's own fields: where it arrived, who it was from, how strong it was.
 * Absent means the daemon did not measure it, so the line says `not measured`
 * instead of a number that would be a guess.
 */
function Where({ row, now }: { row: PacketDetail; now: number }) {
  const hash = row.channel_hash === undefined ? null : `0x${row.channel_hash.toString(16).padStart(2, "0")}`;
  // A MeshCore unicast's addressing bytes, formatted the way the daemon spells
  // them. They are hashes, not ids, so the word "hash" is part of the value —
  // a row that read `From: 0x4d` would be claiming an address the wire does not
  // carry.
  const hx = (v?: number) => (v === undefined ? null : `0x${v.toString(16).padStart(2, "0")}`);
  const unicast =
    row.mc_dest_hash !== undefined || row.mc_src_hash !== undefined
      ? `${hx(row.mc_dest_hash) ?? "??"} ← ${hx(row.mc_src_hash) ?? "??"}`
      : null;
  const who =
    row.protocol === "meshtastic"
      ? `${row.from ?? "no sender address"} → ${row.to ?? "?"}`
      : row.protocol === "meshcore" && row.kind === "advert"
        ? `node ${row.id ?? "??"}`
        : row.protocol === "meshcore" && unicast
          ? `unicast ${unicast} (hashes, not addresses)`
          : row.protocol === "meshcore"
            ? "MeshCore group frame — no sender identity in this frame type"
            : (row.from ?? row.id ?? "no sender address");
  // Position as the wire counts it. A Meshtastic header counts `hop_limit`
  // down from `hop_start`, so the row's `hops` is the *remaining* ttl budget
  // and the pair says "remaining of start" — the same `hop=<limit>/<start>`
  // the log prints. A MeshCore flood path carries no start or limit at all:
  // its `hops` is the path's entry count (relays that carried the frame), and
  // the label says so rather than inventing a budget.
  const hopLabel = row.protocol === "meshtastic" ? "Hop position" : "Relays";
  const hopValue =
    row.hops === undefined
      ? undefined
      : row.hop_start !== undefined
        ? `${row.hops} of ${row.hop_start}`
        : `${row.hops}`;

  // The protocol's own name for this frame, with the bucket beside it only when
  // the two disagree — the name is the specific fact, the bucket what the daemon
  // filed it as. A row the daemon could not name falls back to its bucket.
  const packet =
    row.packet === undefined || row.packet === row.kind ? row.kind : `${row.packet} · ${row.kind}`;

  return (
    <section className="pv-block">
      <h3 className="section-title">Heard</h3>
      <dl className="pv-facts">
        <Fact k="Airframe" v={row.protocol} />
        <Fact k="Packet type" v={packet} mono />
        <Fact k="Slot" v={row.slot} />
        <Fact k="Channel" v={row.channel ?? (hash ? `hash ${hash}` : "not named by this frame")} />
        <Fact k="From" v={who} />
        {row.id !== undefined && <Fact k="Message id" v={row.id} mono />}
        {hopValue !== undefined && <Fact k={hopLabel} v={hopValue} />}
        {row.path && <Fact k="Flood path" v={row.path} mono />}
        <Fact
          k="Level"
          v={
            row.rssi === undefined
              ? "not measured"
              : `${row.rssi} dBm${row.snr === undefined ? "" : ` · SNR ${row.snr.toFixed(2)} dB`}`
          }
        />
        <Fact k="Length" v={`${row.len} bytes`} />
        <Fact k="Read at" v={`${clock(row.ts)} (${relative(row.ts, now)})`} />
        <Fact
          k="Opened by a key"
          v={
            row.decoded
              ? "yes — an armed channel decrypted it"
              : hash
                ? "no — the payload is ciphertext here"
                : "no — the frame could not be read far enough to say"
          }
        />
        {!row.decoded && (
          <Fact
            k="Tried"
            v={
              row.tried_default
                ? "the published default key was tried and did not open it either"
                : "no armed channel opened this frame"
            }
          />
        )}
        {row.dup && <Fact k="Duplicate" v="already seen this frame this run" />}
      </dl>
    </section>
  );
}

/* ------------------------------------------------------------------ interpretation --- */

/**
 * The daemon's reading of the frame. `summary` and `caveats` are printed by name
 * because those two always exist; everything else in `view` is whatever this
 * airframe's interpreter answered, printed under the same names the API uses.
 *
 * The one transformation is deliberate: a `*4` field is a quarter-dB word on the
 * wire and is shown in dB, because that is the unit every other number on the
 * page is in. The field name stays visible so the reader can tie it back.
 */
function Interpretation({ row }: { row: PacketDetail }) {
  const view = row.view ?? ({} as PacketDetail["view"]);
  const rest = Object.entries(view).filter(
    ([k, v]) => k !== "protocol" && k !== "summary" && k !== "caveats" && v !== null && v !== undefined,
  );
  const caveats = Array.isArray(view.caveats) ? view.caveats.filter((c) => typeof c === "string") : [];

  return (
    <section className="pv-block">
      <h3 className="section-title">Interpretation</h3>
      <p className="pv-summary">{view.summary ?? "The daemon answered no summary for this frame."}</p>
      {caveats.length > 0 && (
        <ul className="pv-caveats">
          {caveats.map((c) => (
            <li key={c}>
              <AlertTriangle size={14} />
              <span>{c}</span>
            </li>
          ))}
        </ul>
      )}
      {rest.length > 0 ? (
        <Fields entries={rest} />
      ) : (
        <p className="n">
          The daemon answered no fields beyond the summary for this frame — it is not a frame this
          decoder interprets further, which is not the same as a frame it failed to read.
        </p>
      )}
    </section>
  );
}

/** One level of the `view` object. Keys are printed as the API spells them. */
function Fields({ entries }: { entries: Array<[string, unknown]> }) {
  return (
    <dl className="pv-facts">
      {entries.map(([k, v]) => (
        <Field key={k} k={k} v={v} />
      ))}
    </dl>
  );
}

function Field({ k, v }: { k: string; v: unknown }) {
  if (v === null || v === undefined) return null;

  if (Array.isArray(v)) {
    if (v.length === 0) return <Fact k={k} v="none" />;
    if (v.every((x) => x === null || typeof x !== "object")) {
      return <Fact k={k} v={v.map((x) => scalar(x)).join(", ")} mono={looksHexish(v)} />;
    }
    return (
      <div className="pv-f pv-f-block">
        <dt className="pv-k">{k}</dt>
        <dd className="pv-v">
          {v.map((item, i) => (
            <div key={i} className="pv-item">
              {typeof item === "object" && item !== null ? (
                <Fields entries={Object.entries(item as Record<string, unknown>)} />
              ) : (
                <span className="mono">{scalar(item)}</span>
              )}
            </div>
          ))}
        </dd>
      </div>
    );
  }

  if (typeof v === "object") {
    const inner = Object.entries(v as Record<string, unknown>).filter(
      ([, x]) => x !== null && x !== undefined,
    );
    if (inner.length === 0) return <Fact k={k} v="nothing recorded" />;
    return (
      <div className="pv-f pv-f-block">
        <dt className="pv-k">{k}</dt>
        <dd className="pv-v">
          <Fields entries={inner} />
        </dd>
      </div>
    );
  }

  // A quarter-dB word is the wire's unit, not the page's. Named, not a suffix
  // rule: a field that happens to end in 4 is not a dB reading.
  if ((k === "snr4" || k === "snr_last4" || k.endsWith("_snr4")) && typeof v === "number") {
    return <Fact k={k} v={snrDba(v)} />;
  }
  return <Fact k={k} v={scalar(v)} mono={typeof v === "string" && looksHexish([v])} />;
}

/** One line of a daemon document: the key the API uses, the value it answered. */
function Fact({ k, v, mono }: { k: string; v: string; mono?: boolean }) {
  return (
    <div className="pv-f">
      <dt className="pv-k">{k}</dt>
      <dd className={mono ? "pv-v mono" : "pv-v"}>{v}</dd>
    </div>
  );
}

function scalar(v: unknown): string {
  if (v === null || v === undefined) return "—";
  if (typeof v === "boolean") return v ? "yes" : "no";
  if (typeof v === "number") return String(v);
  if (typeof v === "string") return v.length ? v : "(empty)";
  try {
    return JSON.stringify(v);
  } catch {
    return String(v);
  }
}

/** A short hex-ish string (`7d1b09`, `0x24b4`) is an id, so it gets the mono face. */
function looksHexish(values: unknown[]): boolean {
  return values.every(
    (v) => typeof v === "string" && /^(0x)?[0-9a-fA-F]{2,16}$/.test(v.trim()),
  );
}

/* ------------------------------------------------------------------ bytes --- */

/**
 * The frame as it was heard, then the bytes a key opened it to — last, and
 * behind a disclosure, because the ciphertext is the larger of the two and the
 * plaintext is what a reader came for. An opened frame with no plaintext would
 * be a contradiction, so the section says which of the two the daemon holds
 * rather than printing an empty box.
 */
function Bytes({
  row,
  copied,
  onCopy,
}: {
  row: PacketDetail;
  copied: boolean;
  onCopy: () => void;
}) {
  return (
    <details className="pv-bytes-details">
      <summary className="pv-bytes-summary">
        Bytes
        <span className="n">
          {row.raw_hex ? `${row.raw_hex.length / 2} heard` : "nothing heard"}
          {row.plain_hex ? ` · ${row.plain_hex.length / 2} opened` : ""}
        </span>
      </summary>
      {!row.raw_hex && !row.plain_hex && (
        <p className="n">
          This run recorded no bytes for this frame. A row pushed by an older daemon, or a PHY
          hearing with nothing behind the header, is what an absent buffer looks like here.
        </p>
      )}
      {row.raw_hex && (
        <>
          <p className="pv-bytes-label">
            As the daemon recorded it ({row.raw_hex.length / 2} bytes)
            {row.protocol === "meshtastic"
              ? " — for a Meshtastic frame this is the encrypted part, after the 16-byte radio header"
              : ""}
          </p>
          <pre className="pv-bytes">{hexLines(row.raw_hex)}</pre>
        </>
      )}
      {row.plain_hex ? (
        <>
          <p className="pv-bytes-label">
            Opened by an armed channel ({row.plain_hex.length / 2} bytes)
          </p>
          <pre className="pv-bytes">{hexLines(row.plain_hex)}</pre>
        </>
      ) : (
        row.raw_hex && (
          <p className="n">
            No plaintext: this frame was not decrypted, so there is nothing to show under it.
          </p>
        )
      )}
      {(row.raw_hex || row.plain_hex) && (
        <button className="btn sm" onClick={onCopy}>
          {copied ? <Check size={14} /> : <Copy size={14} />}
          {copied ? "Copied" : "Copy hex"}
        </button>
      )}
    </details>
  );
}

function hexLines(hex: string): string {
  const bytes = hex.match(/.{1,2}/g) ?? [];
  const rows: string[] = [];
  for (let i = 0; i < bytes.length; i += 16) {
    rows.push(`${i.toString(16).padStart(4, "0")}  ${bytes.slice(i, i + 16).join(" ")}`);
  }
  return rows.join("\n");
}
