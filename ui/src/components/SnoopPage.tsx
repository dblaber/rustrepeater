import { useCallback, useRef, useState } from "react";
import {
  RefreshCw,
  Eraser,
  KeyRound,
  AlertTriangle,
  Radio,
  ArrowDownToLine,
  ChevronRight,
} from "lucide-react";
import { useSnoop, RETENTION_CHOICES, RETENTION_UNLIMITED } from "../hooks/useSnoop";
import { useFollowScroll, countUnseen } from "../hooks/useFollowScroll";
import { PacketViewerDialog, type ViewerTarget } from "./PacketViewerDialog";
import { relative } from "../format";
import { useNow } from "../hooks/useNow";
import type { SnoopEntry } from "../api";
import "../styles/snoop.css";

/** Rows mounted at a time: with `keep = all the daemon holds` the list can be
 * thousands of rows, and the newest are the ones being read. */
const RENDER_STEP = 150;

const PROTOCOLS: Array<[string, string]> = [
  ["", "any airframe"],
  ["meshtastic", "Meshtastic"],
  ["meshcore", "MeshCore"],
];

const KINDS: Array<[string, string]> = [
  ["", "anything"],
  ["text", "text"],
  ["advert", "advert"],
  ["frame", "other frame"],
];

function clock(ts: number): string {
  return new Date(ts * 1000).toLocaleTimeString([], { hour12: false });
}

function hashHex(b: number): string {
  return `0x${b.toString(16).padStart(2, "0")}`;
}

/**
 * Why a row has no plaintext, in the daemon's own terms. A row that is not
 * `decoded` is the record of hearing something this daemon cannot open, which
 * is a different fact from hearing nothing (AGENTS fact 21) — so the view names
 * which of the reasons it is rather than dropping the row.
 */
/** Why a row has no text. The two airframes answer this differently, and the
 * sentence has to be the one this airframe can honestly say: a Meshtastic frame
 * names its channel by a hash no key alone predicts, a MeshCore group text says
 * which channel it is on in its own payload.
 *
 * `tried_default` is the difference between "no key here" and "not the public
 * channel": the published default of this airframe was tried and did not open it
 * either. It is only ever true when that key is armed. */
function whyNotText(e: SnoopEntry): string {
  const also = e.tried_default ? ", and the published default key does not open it either" : "";
  if (e.protocol === "meshcore" && e.kind === "advert") {
    return "advert — the identity is claimed by the sender, this daemon does not verify the signature";
  }
  if (e.protocol === "meshcore" && e.kind === "text") {
    if (e.channel) return `channel ${e.channel} matched but the MAC check failed`;
    return e.channel_hash === undefined
      ? "group text with no channel hash byte"
      : `group text on channel ${hashHex(e.channel_hash)} — no armed MeshCore channel opens it${also}`;
  }
  if (e.channel_hash === undefined) {
    return "no header we could parse — a PHY frame, not a packet";
  }
  return `encrypted on channel ${hashHex(e.channel_hash)} — no armed key opens it${also}`;
}

/**
 * The origin *inside* the source. Slot and channel answer where it arrived;
 * this answers who sent it, and says plainly when the airframe does not carry
 * a sender (a MeshCore group text has no identity — AGENTS fact 19).
 */
function origin(e: SnoopEntry): string {
  if (e.protocol === "meshtastic") {
    if (!e.from) return "no sender address";
    // `hop_limit` counts *down*, so a bare number reads as a distance travelled
    // and is neither. Print it the way the daemon's own log lines do — `hop=2/3`
    // — left-of-start: what the header carries, not what we derived.
    const hop =
      e.hops === undefined
        ? ""
        : e.hop_start === undefined
          ? ` · hop ${e.hops} left`
          : ` · hop ${e.hops}/${e.hop_start}`;
    return `${e.from} → ${e.to ?? "?"}${hop}`;
  }
  if (e.kind === "advert") {
    const name = e.name ? ` “${e.name}”` : "";
    return `node ${e.id ?? "?"}${name} · identity claimed`;
  }
  const path = e.path ? `path ${e.path}` : "no flood path";
  // MeshCore's count really is relays-that-carried-it (a flood-path entry each),
  // so unlike Meshtastic's it needs no start to be read — but 0 means the origin
  // itself transmitted, which is the useful thing to say, and an absent count is
  // not a zero.
  const relays =
    e.hops === undefined
      ? "relays unknown"
      : e.hops === 0
        ? "no relays yet"
        : `${e.hops} relay${e.hops === 1 ? "" : "s"}`;
  return `group traffic · ${e.route ?? "flood"} · ${path} · ${relays}`;
}

/**
 * The one-line description the packet viewer shows for a row, built from this
 * row's own fields and nothing else: what arrived, which slot heard it, how the
 * frame names its channel, and who sent it when the airframe says so. A channel
 * hash is public air and may be named; a node name or a peer the row does not
 * carry may not be.
 */
function rowLabel(e: SnoopEntry): string {
  const where = e.channel
    ? `channel ${e.channel}`
    : e.channel_hash === undefined
      ? "no channel named by this frame"
      : `channel ${hashHex(e.channel_hash)}`;
  const who = e.from ? `from ${e.from}` : e.id ? `node ${e.id}` : null;
  return [`${e.protocol} ${e.kind}`, `slot ${e.slot}`, where, who, `${e.len} B`]
    .filter((part): part is string => part !== null)
    .join(" · ");
}

function Source({ e }: { e: SnoopEntry }) {
  const mc = e.protocol === "meshcore";
  return (
    <div className="srow-where">
      <span className="stime mono" title={new Date(e.ts * 1000).toLocaleString()}>
        {clock(e.ts)}
      </span>
      <span className={`badge ${mc ? "violet" : "blue"}`}>{mc ? "MC" : "MT"}</span>
      <span className="sslot" title={`the slot armed to receive this`}>
        slot <b>{e.slot}</b>
      </span>
      {e.channel ? (
        <span className="sslot" title="decrypted with this channel's key">
          channel <b>{e.channel}</b>
        </span>
      ) : e.channel_hash === undefined ? null : (
        <span className="sslot" title="the channel hash is public air — it can be named without being read">
          channel <b>{hashHex(e.channel_hash)}</b>
        </span>
      )}
      <span className={`badge mono${e.decoded ? " teal" : " dim"}`}>{e.kind}</span>
      {e.dup ? <span className="badge amber">repeat</span> : null}
    </div>
  );
}

/**
 * One row of the feed, and the whole row is the control that opens the viewer.
 *
 * It is a `div role="button"` rather than a `<button>` on purpose: the row's own
 * markup is flow content (two flex lines of chips and text), which a `<button>`'s
 * content model forbids, and a `div` keeps the decrypted text selectable the way
 * it was before the row was clickable. `useFollowScroll` is not involved either
 * way — it watches the scroller, not the rows.
 *
 * Every row opens, decoded or not: the daemon answers the bytes it recorded for
 * this cursor and, for a frame no armed channel opened, its own reason. The
 * affordance is the verb "View packet" in text, never "decode" or "read", because
 * for most rows on this air there is nothing to read.
 */
function SnoopRow({
  e,
  age,
  onOpen,
}: {
  e: SnoopEntry;
  age: number;
  onOpen: (e: SnoopEntry, from: HTMLElement) => void;
}) {
  return (
    <div
      className={`srow snoop-open${e.dup ? " dup" : ""}${e.decoded ? " open" : ""}`}
      role="button"
      tabIndex={0}
      title="Open this frame: what the daemon recorded at this cursor, and its own reading of it"
      onClick={(ev) => {
        // A reader finishing a text selection with the mouse is not asking for a
        // dialog. The selection is what they came for; let it stand.
        if (window.getSelection()?.toString()) return;
        onOpen(e, ev.currentTarget);
      }}
      onKeyDown={(ev) => {
        if (ev.key !== "Enter" && ev.key !== " ") return;
        // A `role="button"` gets no synthetic click, and Space would otherwise
        // scroll the feed out from under the reader.
        ev.preventDefault();
        if (ev.repeat) return;
        onOpen(e, ev.currentTarget);
      }}
    >
      <div className="srow-head">
        <Source e={e} />
        <span className="srow-signal mono">
          {e.rssi === undefined ? (
            <span title="GetPacketStatus failed — a failed read is not stored as 0 dBm">
              signal n/a
            </span>
          ) : (
            <span title="received signal level and signal-to-noise, measured here">
              {e.rssi} dBm · SNR {e.snr === undefined ? "n/a" : `${e.snr.toFixed(1)} dB`}
            </span>
          )}
          <b>{e.len} B</b>
          <span className="sage">{relative(e.ts, age)}</span>
        </span>
      </div>
      <div className="srow-body">
        <span className="sfrom mono">{origin(e)}</span>
        {e.portnum === undefined ? null : (
          <span className="chip" title="Meshtastic port number">
            port <b>{e.portnum}</b>
          </span>
        )}
        {e.text === undefined ? (
          <span className="stext-none">{whyNotText(e)}</span>
        ) : (
          <span className="stext">{e.text}</span>
        )}
        <span className="snoop-cta">
          <ChevronRight size={14} />
          View packet
        </span>
      </div>
    </div>
  );
}

export function SnoopPage() {
  const snoop = useSnoop();
  const now = useNow();
  const [shown, setShown] = useState(RENDER_STEP);
  const [target, setTarget] = useState<ViewerTarget | null>(null);
  // The row the reader opened, so closing the dialog can hand focus back to it.
  const fromRef = useRef<HTMLElement | null>(null);

  const rows = snoop.entries;
  const visible = rows.slice(0, shown);
  const decoded = rows.filter((r) => r.decoded).length;
  const live = snoop.status === "live";

  // Newest-first, so rows arrive at the top edge — which is also where a reader
  // who wants them already is. A parked reader's paragraph must not slide down
  // the screen every time the air does something, so the hook holds the offset as
  // well as pinning the edge.
  const newest = rows.length ? rows[0].seq : 0;
  // The feed has no scroll box of its own, so the hook resolves the one that moves
  // it (the app shell's `.main`) from this element. Tracking the document instead
  // would read as a view permanently at the top edge: `.app` clips at 100vh, so
  // the document never scrolls and `following` could never leave true.
  const follow = useFollowScroll<HTMLDivElement>({ edge: "top", newest });
  const missed = follow.following ? 0 : countUnseen(visible, follow.seen, true);

  /**
   * Open one row. The row's `seq` *is* the address the packet endpoint takes, so
   * it goes straight through: no filter is attached, because this is a cursor we
   * already hold and not a request for "the newest row matching something" — a
   * filter here could only change which frame the reader gets for the row they
   * clicked. Nothing about the feed is touched on the way: no reload, no filter
   * change, no scroll, and `useFollowScroll` is left following whatever it was.
   */
  const openRow = useCallback((e: SnoopEntry, from: HTMLElement) => {
    fromRef.current = from;
    setTarget({ seq: e.seq, label: rowLabel(e) });
  }, []);

  /**
   * Stable so the dialog's own open/close effect does not re-run every time a
   * live row re-renders this page — that effect re-focuses the close button, and
   * a frame landing on air would keep stealing the keyboard out of a reader's
   * hands mid-dialog.
   */
  const closeViewer = useCallback(() => {
    setTarget(null);
    // `preventScroll`: the plain call scrolls the row into view, and a scroll this
    // hook did not mark reads as the reader leaving the edge. A row the keep limit
    // has since dropped is gone from the document, and focus on it does nothing.
    fromRef.current?.focus({ preventScroll: true });
    fromRef.current = null;
  }, []);

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Snoop</h1>
          <div className="sub">
            Every frame the receiver heard, on every slot, with the airframe, slot and channel it
            arrived on. It updates as frames land and holds still while you are reading — there is
            nothing to refresh. Any row opens the frame behind it — what the daemon recorded at
            that cursor and how it read it, including the rows it could not decrypt.
          </div>
        </div>
        <span className={`snoop-state${live ? " live" : ""}`} role="status">
          <span className="snoop-dot" />
          {snoop.status}
        </span>
      </div>

      <div className="card pad snoop-bar">
        <label className="field">
          <span>Airframe</span>
          <select value={snoop.filters.protocol} onChange={(ev) => snoop.setFilters({ protocol: ev.target.value })}>
            {PROTOCOLS.map(([v, l]) => (
              <option key={v} value={v}>
                {l}
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          <span>Carrying</span>
          <select value={snoop.filters.kind} onChange={(ev) => snoop.setFilters({ kind: ev.target.value })}>
            {KINDS.map(([v, l]) => (
              <option key={v} value={v}>
                {l}
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          <span>Keep</span>
          <select value={String(snoop.limit)} onChange={(ev) => snoop.setLimit(Number(ev.target.value))}>
            {RETENTION_CHOICES.map((n) => (
              <option key={n} value={n}>
                {n === RETENTION_UNLIMITED ? "all the daemon holds" : `last ${n} rows`}
              </option>
            ))}
          </select>
        </label>
        <label className="snoop-check">
          <input
            type="checkbox"
            checked={snoop.filters.decodedOnly}
            onChange={(ev) => snoop.setFilters({ decodedOnly: ev.target.checked })}
          />
          <span>Decrypted only</span>
        </label>
        <div className="snoop-actions">
          <button
            type="button"
            className={`btn sm${follow.following ? " on" : ""}`}
            aria-pressed={follow.following}
            onClick={follow.toggle}
            title={
              follow.following
                ? "The list is at the newest row. Scroll away to read a row without the list moving under you, or click to park it here."
                : missed > 0
                  ? `${missed} new row${missed === 1 ? "" : "s"} above the view — go to the newest and keep following`
                  : "Keep the list at the newest row"
            }
          >
            {follow.following ? <Radio size={14} /> : <ArrowDownToLine size={14} />}
            {follow.following ? "Following live" : "Follow live"}
            {missed > 0 ? <span className="cnt">{missed} new</span> : null}
          </button>
          <button
            type="button"
            className="btn sm ghost"
            onClick={() => void snoop.refresh()}
            title="re-read from the last row in view"
          >
            <RefreshCw size={14} />
          </button>
          <button type="button" className="btn sm ghost" onClick={snoop.clear} title="hide these rows">
            <Eraser size={14} />
          </button>
        </div>
      </div>

      <div className="notice">
        <KeyRound size={16} />
        <span>
          Text appears only where a channel this daemon has armed opened the frame — no endpoint
          serves a key, so a row this daemon cannot read stays visible and says why. A MeshCore
          group text carries no sender identity, and an advert name is claimed by its sender, not
          verified here.
        </span>
      </div>

      {snoop.status === "offline" ? (
        <div className="notice warn">
          <AlertTriangle size={16} />
          <span>
            The snoop stream is reconnecting. The list is what was last delivered and will not grow
            until it is live again; <b>Re-read</b> pulls whatever arrived meanwhile.
          </span>
        </div>
      ) : null}

      {snoop.lagged > 0 || snoop.truncated > 0 ? (
        <div className="notice err">
          <AlertTriangle size={16} />
          <span>
            The stream fell behind {snoop.lagged}× and the ring had already evicted{" "}
            {snoop.truncated}×. Rows are re-read by cursor, so a gap only exists when the daemon
            forgot the rows first.
          </span>
        </div>
      ) : null}

      <div className="section-title">
        <h2>Heard traffic</h2>
        <span className="hist-label">
          newest first · {rows.length} in view · {decoded} decrypted
          {follow.following
            ? null
            : missed
              ? ` · ${missed} new above the view`
              : " · view parked"}
        </span>
        <span className="rule" />
      </div>

      <div className="card pad">
        <div className="snoop-facts">
          <span>
            daemon ring <b>{snoop.retained}</b> of <b>{snoop.capacity}</b>
          </span>
          <span title="rows ever recorded by this run, including the ones the ring evicted">
            heard <b>{snoop.heard.toLocaleString()}</b>
          </span>
          {snoop.trimmed > 0 ? (
            <span title="the keep limit is a display setting in this browser, not a daemon setting">
              dropped by keep limit <b>{snoop.trimmed.toLocaleString()}</b>
            </span>
          ) : null}
        </div>

        {visible.length === 0 ? (
          <div className="empty">
            <div className="big">◉</div>
            {rows.length === 0 && snoop.heard === 0
              ? "Nothing heard since the daemon started."
              : "No row matches these filters."}
            <p className="n">
              The ring fills as frames arrive on any armed slot. Before concluding the air is
              silent, clear the filters — and remember silence on one side of a link is not
              evidence.
            </p>
          </div>
        ) : (
          <>
            <div className="snoop-list" ref={follow.ref}>
              {visible.map((e) => (
                <SnoopRow key={e.seq} e={e} age={now} onOpen={openRow} />
              ))}
            </div>
            {rows.length > visible.length ? (
              <button
                type="button"
                className="btn sm ghost snoop-more"
                onClick={() => setShown((n) => n + RENDER_STEP)}
              >
                Show {Math.min(RENDER_STEP, rows.length - visible.length)} more of{" "}
                {rows.length.toLocaleString()}
              </button>
            ) : null}
          </>
        )}
      </div>

      {/* The dialog reads its own row by cursor, so opening it asks the daemon
          rather than trusting what the feed is holding. It holds its own scroll,
          and the page's `overflow: hidden` is on the body, not on the scrolling
          column this list lives in, so the feed behind it does not move. */}
      <PacketViewerDialog target={target} onClose={closeViewer} />
    </>
  );
}
