import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, Info, Radio, ScrollText, X } from "lucide-react";
import { usePoll } from "../hooks/usePoll";
import {
  getNodes,
  type Candidate,
  type AirframeRule,
  type DirectRule,
  type NodeInfo,
  type PacketRef,
  type RelayView,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { clock, formatNumber, latLon, relative, rssiDba, snrDba } from "../format";
import { useNow } from "../hooks/useNow";
import { PacketViewerDialog, type ViewerTarget } from "./PacketViewerDialog";
import { PageTitle } from "./PageTitle";
import "../styles/nodes.css";

/**
 * The node table, what the daemon knows about each node, and the relay bytes it
 * has seen on the air.
 *
 * Three rules the whole page is written against:
 *
 * 1. **The daemon decided; the page reports.** `direct` is its verdict about the
 *    last frame, `direct_rule` is its sentence for the rule that produced these
 *    rows, `count`/`total`/`known`/`truncated` are the window it answered. The
 *    page re-derives none of that. The only numbers computed here are counts of
 *    the rows on screen, and they are labelled as that.
 * 2. **A `null` is an answer, never a zero.** Every field that can be absent
 *    prints words instead of a number, and a real `0` prints as `0`
 *    (`direct_heard = 0`, `advert_ts = 0`).
 * 3. **A name is a claim.** It is what a sender said about itself, in a frame the
 *    daemon can name, and it is never printed as something verified.
 *
 * `direct_seen` is a **timestamp** — the last zero-relay hear, `0` = never — which
 * is a different fact from the `direct` verdict on the last frame and from the
 * `direct_heard` count. Counts print as counts, times print as times, and the
 * three are kept in separate sentences everywhere on this page.
 */

/* ------------------------------------------------------------------ stored state --- */

const SORT_KEY = "rustrepeater.nodes.sort";
const DIRECT_KEY = "rustrepeater.nodes.direct";
const RULE_KEY = "rustrepeater.nodes.rule";
const AIRFRAME_KEY = "rustrepeater.nodes.airframe";
const NO_NAME = "￿"; // sorts after every real name in the name order

/** The `n=` we ask for; `truncated` in the answer says whether that cut. */
const NODE_LIMIT = 500;

/** The airframe axis beside the directness rule — the same shape: the daemon
 *  applies it (`?protocol=`) and answers `airframe_rule` with the sentence it
 *  used, so the page never filters rows itself. */
const AIRFRAMES: Array<{ key: AirframeRule; label: string }> = [
  { key: "all", label: "Both" },
  { key: "meshtastic", label: "Meshtastic" },
  { key: "meshcore", label: "MeshCore" },
];

/* ------------------------------------------------------------------ wording --- */

/** The two airframe words the daemon writes into `proto` and `protocol`. Named,
 *  because a dozen comparisons against a bare string is where a typo goes to
 *  hide — and a wrong word here silently means "some other protocol". */
const PROTO_MC = "meshcore";
const PROTO_MT = "meshtastic";

/** The protocol's own word for the addressing an unnamed id came from. */
const addrWord = (proto: string): string => (proto === PROTO_MC ? "node id" : "node number");

const protoWord = (proto: string): string =>
  proto === PROTO_MC ? "MeshCore" : proto === PROTO_MT ? "Meshtastic" : proto;

/**
 * How the daemon says it knows this name, in words that name the frame the claim
 * arrived in — "named" without that is not a fact an operator can check. The
 * store has used both spellings of each source (a row restored from a state file
 * carries `mt-nodeinfo`, a live one `meshtastic-nodeinfo`), so both are read, and
 * an unrecognised one is quoted rather than rounded into these.
 */
function nameSourceText(source: string | null | undefined, node: string | undefined): string {
  const who = node ? ` ${node}` : "";
  switch ((source ?? "").toLowerCase().replace(/[-_]/g, "")) {
    case "mtnodeinfo":
    case "meshtasticnodeinfo":
      return `A Meshtastic NodeInfo packet on air named it${who}.`;
    case "mcadvert":
    case "meshcoreadvert":
      return `A MeshCore advert on air named it${who} — a claim that arrived with a signature we did not check.`;
    case "":
      return "No packet we have decoded has named this id.";
    default:
      return `The daemon named the source of this name “${source}”.`;
  }
}

/**
 * The same fact in the room a table row has. The row says *how* the id was
 * named; the dialog says it in a sentence, with the caveat the sentence needs.
 */
function nameSourceShort(source: string | null | undefined): string {
  switch ((source ?? "").toLowerCase().replace(/[-_]/g, "")) {
    case "mtnodeinfo":
    case "meshtasticnodeinfo":
      return "named by a Meshtastic NodeInfo packet";
    case "mcadvert":
    case "meshcoreadvert":
      return "named by a MeshCore advert";
    case "":
      return "";
    default:
      return `named by “${source}”`;
  }
}

/**
 * `User.role` spelled out by the same table the daemon's own reader uses
 * (`rr_meshtastic::nodeinfo::role_name`, cited there to `config.pb.h`). An
 * unknown number says `role-<n>` rather than falling back to CLIENT: a firmware
 * newer than this tree can add a role, and a page that quietly relabelled it
 * would have invented an answer.
 */
const MT_ROLE_NAMES: Record<number, string> = {
  0: "CLIENT",
  1: "CLIENT_MUTE",
  2: "ROUTER",
  3: "ROUTER_CLIENT",
  4: "REPEATER",
  5: "TRACKER",
  6: "SENSOR",
  7: "TAK",
  8: "CLIENT_HIDDEN",
  9: "LOST_AND_FOUND",
  10: "TAK_TRACKER",
  11: "ROUTER_LATE",
  12: "CLIENT_BASE",
};

const mtRoleText = (role: number | null | undefined): string => {
  if (role === undefined) return "no Meshtastic role answered";
  if (role === null) return "no role field in its last NodeInfo";
  const named = MT_ROLE_NAMES[role];
  return named
    ? `role ${role} — ${named}, the name the daemon’s own reader gives that number`
    : `role ${role} — a number with no name in this daemon’s table, printed as it arrived`;
};

/**
 * Hardware models have no name table anywhere in this daemon — the API answers
 * `hw_model` as the published number — so the page prints the number and says so
 * rather than guessing at a board name it would have invented.
 */
const hwModelText = (model: number | null | undefined): string => {
  if (model === undefined) return "no hardware model answered";
  if (model === null) return "no hardware model in its last NodeInfo";
  return `hardware model field ${model} — the number the packet carried; nothing here names hardware models`;
};

/**
 * Why the `direct` verdict and "this node has been in range" are two sentences.
 * Printed wherever they sit near each other, because a reader who is not told
 * collapses them — the confusion the daemon's own field documentation warns
 * about.
 */
const DIRECT_VS_EVER =
  "“Direct” is the daemon’s verdict about the last frame only. “Last heard directly” is the separate fact of when this node was last heard with no relay in front of it: a node that is usually in range and is not now is not the same node as one only ever heard through somebody else.";

const CLAIM_NOTE =
  "A name, a position, a hardware model and a role field are all things a sender said about itself. None of them is verified here, and none of them is derived here: the page prints the value the packet carried.";

/**
 * What the relay table is, and what it is not. A byte matching the end of a node
 * id is a claim about a header field, not a proof of who forwarded what.
 */
const RELAY_NOTE =
  "This is who has been repeating in front of this antenna. It is not a route: a byte matching a node id says a flood path carried that byte, not that the node it matches forwarded anything.";

/* ------------------------------------------------------------------ formatting --- */

/** A last-direct time, where `0` is "never" — an answer, not a missing value. */
const agoOrNever = (unix: number | undefined, now: number): string =>
  unix ? relative(unix, now) : "never heard directly";

const byteHex = (b: number): string => `0x${b.toString(16).padStart(2, "0")}`;

/** The relay byte as the daemon sent it: already two lowercase hex digits. */
const relayHex = (byte: string): string => (/^[0-9a-f]{2}$/.test(byte) ? `0x${byte}` : byte);

/** A count. `0` prints as `0`; only a field the daemon did not answer becomes words. */
const count = (v: number | undefined): string =>
  typeof v === "number" ? formatNumber(v) : "not answered";

const level = (v: number | null | undefined, fmt: (n: number) => string): string =>
  v === null || v === undefined ? "not measured" : fmt(v);

/* ------------------------------------------------------------------ sorting and rules --- */

type SortKey = "last_seen" | "direct_seen" | "snr" | "rssi" | "heard" | "name";

interface Sort {
  key: SortKey;
  /** Whether direct neighbours are pulled above everything else. */
  directFirst: boolean;
}

/** Label, plus the order and tie-break the page then prints in its subtitle — a
 *  table whose order is invisible reads as arbitrary. */
const SORTS: Array<{ key: SortKey; label: string; order: string }> = [
  {
    key: "last_seen",
    label: "Recently heard",
    order: "newest hear first, most hearings as the tie-break",
  },
  {
    key: "direct_seen",
    label: "Recently direct",
    order: "newest direct hear first, never-direct last",
  },
  {
    key: "snr",
    label: "Best SNR",
    order: "strongest signal-to-noise first, heard as the tie-break",
  },
  {
    key: "rssi",
    label: "Strongest RSSI",
    order: "loudest last frame first, heard as the tie-break",
  },
  {
    key: "heard",
    label: "Most heard",
    order: "most frames first, newest hear as the tie-break",
  },
  {
    key: "name",
    label: "Name",
    order: "alphabetically, unnamed nodes after the named ones, newest hear as the tie-break",
  },
];

/**
 * Which half of the table to ask the daemon for. It applies the rule and answers
 * `direct_rule` with the sentence it used, so this page never filters rows itself —
 * and the three blurbs below are its own sentences, copied, so the picker offers
 * exactly what the subtitle then reports. Exported because `/map` asks for the same
 * three things and must not keep its own copy of the words the API answers.
 */
export const RULES: Array<{ key: DirectRule; label: string; blurb: string }> = [
  { key: "all", label: "All nodes", blurb: "every node this run has heard" },
  {
    // The three blurbs are the daemon's own `direct_rule` sentences, copied, so
    // what the picker offers and what the subtitle reports are the same words.
    key: "direct",
    label: "Direct now",
    blurb: "the last frame from each node reached this antenna with no relay in front of it",
  },
  {
    key: "ever",
    label: "Ever direct",
    blurb: "each node has been heard at zero relays at some point this run",
  },
];

function readStored(key: string, fallback: string): string {
  try {
    return localStorage.getItem(key) ?? fallback;
  } catch {
    return fallback;
  }
}

function store(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // A browser that refuses storage is not a reason to stop refreshing.
  }
}

/**
 * The daemon's verdict, spelled out with a word and a mark. `hops === null` is the
 * case where the verdict cannot mean what it says: `direct` is derived from the
 * hop count, so a node whose frames never carried one is not "relayed", it is
 * unknown.
 */
function directVerdict(n: NodeInfo): {
  word: string;
  tone: "direct" | "relayed" | "unknown";
  mark: string;
  title: string;
} {
  if (typeof n.direct !== "boolean") {
    return {
      word: "not answered",
      tone: "unknown",
      mark: "—",
      title: "This daemon did not answer `direct`: it predates the field, so nothing is known.",
    };
  }
  if (n.hops === null || n.hops === undefined) {
    return {
      word: "unknown",
      tone: "unknown",
      mark: "?",
      title: "No frame from this node carried a hop count we could read, so there is no verdict to report.",
    };
  }
  return n.direct
    ? {
        word: "direct",
        tone: "direct",
        mark: "●",
        title: "The last frame from this node arrived with no relay in front of it.",
      }
    : {
        word: "relayed",
        tone: "relayed",
        mark: "◇",
        title: "The last frame from this node arrived as somebody else’s copy.",
      };
}

function hopsText(hops: number | null | undefined): string {
  if (hops === undefined) return "relays not answered";
  if (hops === null) return "relays unknown";
  return hops === 0 ? "0 (direct)" : String(hops);
}

/**
 * Which end of a node id a relay byte matched, in the words of the protocol whose
 * answer it is: a MeshCore match is the **leading** byte of the node id (its
 * public-key prefix), a Meshtastic one the **low** byte of the forwarding id.
 * Conflating them sends the operator looking for the wrong node; an unrecognised
 * spelling is quoted rather than guessed at.
 */
function matchedText(matched: Candidate["matched"]): string {
  if (typeof matched !== "string") {
    return "matched in a way this page has no word for, so the daemon’s answer is printed rather than guessed at";
  }
  switch (matched.toLowerCase().replace(/[^a-z]/g, "")) {
    case "prefix":
    case "leadingbyte":
      return "leading byte of its node id (MeshCore)";
    case "suffix":
    case "lowbyte":
      return "low byte of its node id (Meshtastic)";
    default:
      return `matched by “${matched}”`;
  }
}

/**
 * "No candidate" is a claim about a **position** in an id, so it has to name
 * which end: MeshCore matches the leading byte of the node id, Meshtastic the low
 * byte of the node number. Saying "ends its id" about a MeshCore byte would send
 * the operator to a node the daemon never claimed.
 */
function noCandidateText(protocol: string): string {
  if (protocol === PROTO_MC) {
    return "No node we have ever named begins its node id with this byte.";
  }
  if (protocol === PROTO_MT) {
    return "No node we have ever named ends its node number with this byte.";
  }
  return `No node we have ever named has an id this byte matches for the protocol “${protocol}”.`;
}

/**
 * What the remembered positions mean, in the daemon's own terms: `0` is the entry
 * nearest the origin, and the two airframes differ in how much of the path we are
 * given at all — which is why a Meshtastic row may hold one position where a
 * MeshCore row holds several.
 */
function positionsNote(protocol: string): string {
  const base = "0 is the entry nearest the origin";
  if (protocol === PROTO_MC) {
    return `${base} — a MeshCore flood path gives us every entry`;
  }
  if (protocol === PROTO_MT) {
    return `${base} — a Meshtastic header names only the last entry, at position hops − 1`;
  }
  return base;
}

/**
 * One of the two frames a node can point at, as a viewer target. A `PacketRef`
 * carries only the six fields the snoop ring still holds, so the label is built
 * from those plus which node this row is about. No `filters`: the target is an
 * exact cursor, not a search, and the viewer resolves `latest` filters this page
 * has no business inventing.
 */
function viewerFor(n: NodeInfo, which: "name" | "last"): ViewerTarget | null {
  const ref = which === "name" ? n.name_packet : n.last_packet;
  if (!ref) return null;
  return {
    seq: ref.seq,
    label:
      `event #${ref.seq} · ${clock(ref.ts)} · ${protoWord(ref.protocol)} ${ref.kind} on slot ${ref.slot} · ` +
      `node ${n.node}${n.name ? ` (named “${n.name}”)` : " (unnamed)"} · ` +
      (which === "name"
        ? "the frame this node’s name arrived in"
        : "the last frame heard from this node") +
      (ref.decoded ? "" : " · not decrypted: the bytes are there, the payload is not"),
  };
}

/** The position this node stated, with the raw integers the packet carried in the
 *  title: `latLon` is a unit conversion, and a conversion is worth being able to
 *  check against the number on the wire. */
function positionOf(n: NodeInfo): { text: string; raw: string } | null {
  // Absent and null are the same answer here, and neither is a position: a daemon
  // that did not answer the pair must not be drawn as `0, 0` off the sea.
  if (n.lat === null || n.lat === undefined || n.lon === null || n.lon === undefined) {
    return null;
  }
  return { text: `${latLon(n.lat)}, ${latLon(n.lon)}`, raw: `${n.lat}, ${n.lon}` };
}

/* ------------------------------------------------------------------ the page --- */

export function NodesPage() {
  const credential = useAuth().version();
  const now = useNow();

  const [sort, setSort] = useState<Sort>(() => ({
    key: (SORTS.some((s) => s.key === readStored(SORT_KEY, "last_seen"))
      ? readStored(SORT_KEY, "last_seen")
      : "last_seen") as SortKey,
    // Direct-first is the default: the question an operator asks this table is
    // "which of these can I actually reach", and newest-first buries that among
    // the repeaters' copies of distant nodes.
    directFirst: readStored(DIRECT_KEY, "1") !== "0",
  }));
  const [rule, setRule] = useState<DirectRule>(() =>
    RULES.some((r) => r.key === readStored(RULE_KEY, "all"))
      ? (readStored(RULE_KEY, "all") as DirectRule)
      : "all",
  );
  const [detailId, setDetailId] = useState<string | null>(null);
  const [viewer, setViewer] = useState<ViewerTarget | null>(null);
  const viewerFrom = useRef<HTMLElement | null>(null);

  const [airframe, setAirframe] = useState<AirframeRule>(() =>
    (["all", "meshtastic", "meshcore"] as const).some((k) => k === readStored(AIRFRAME_KEY, "all"))
      ? (readStored(AIRFRAME_KEY, "all") as AirframeRule)
      : "all",
  );
  const data = usePoll(() => getNodes(rule, NODE_LIMIT, airframe), 5000, [credential, rule, airframe]);
  const d = data.data;
  const nodes = useMemo(() => d?.nodes ?? [], [d]);

  const setKey = (key: SortKey) => {
    store(SORT_KEY, key);
    setSort((s) => ({ ...s, key }));
  };
  const setDirectFirst = (directFirst: boolean) => {
    store(DIRECT_KEY, directFirst ? "1" : "0");
    setSort((s) => ({ ...s, directFirst }));
  };
  const pickRule = (next: DirectRule) => {
    store(RULE_KEY, next);
    setRule(next);
  };
  const pickAirframe = (next: AirframeRule) => {
    store(AIRFRAME_KEY, next);
    setAirframe(next);
  };

  // Escape belongs to the topmost surface. `PacketViewerDialog` attaches its own
  // Escape handler whenever a target is set, so while one is open this dialog must
  // not also answer the key — otherwise one press closes both.
  useEffect(() => {
    if (!detailId || viewer) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setDetailId(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [detailId, viewer]);

  // Keep the selected node alive across polls so a refresh cannot drop the
  // dialog's subject mid-read; a node that has left the answer closes it.
  const [pinned, setPinned] = useState<NodeInfo | null>(null);
  useEffect(() => {
    if (!detailId) {
      setPinned(null);
      return;
    }
    const hit = nodes.find((n) => n.id === detailId);
    if (hit) setPinned(hit);
    else setDetailId(null);
  }, [detailId, nodes]);

  const detail = detailId && pinned?.id === detailId ? pinned : null;

  /** Same rule the snoop feed uses: remember what opened the viewer and hand
   *  focus back to it, `preventScroll` so a return is not read as the reader
   *  having moved. */
  const openViewer = useCallback((target: ViewerTarget, from: HTMLElement) => {
    viewerFrom.current = from;
    setViewer(target);
  }, []);
  const closeViewer = useCallback(() => {
    setViewer(null);
    viewerFrom.current?.focus({ preventScroll: true });
    viewerFrom.current = null;
  }, []);

  const rows = useMemo(() => {
    const list = [...nodes];
    const nameOf = (n: NodeInfo) => n.name ?? NO_NAME;
    // Direct-first sorts on the daemon's `direct` verdict; `hops === 0` is the
    // same statement about the same frame, used only if a daemon did not answer
    // `direct` at all. Spelled out, because deriving verdicts in the browser is
    // the one thing this page otherwise never does.
    const isDirect = (n: NodeInfo) =>
      typeof n.direct === "boolean" ? n.direct : n.hops !== null && n.hops === 0;
    const noHops = (n: NodeInfo) => n.hops === null || n.hops === undefined;

    list.sort((a, b) => {
      if (sort.directFirst) {
        const diff = Number(isDirect(b)) - Number(isDirect(a));
        if (diff !== 0) return diff;
      }
      const by: Record<SortKey, () => number> = {
        last_seen: () => b.last_seen - a.last_seen || b.heard - a.heard,
        direct_seen: () => (b.direct_seen ?? 0) - (a.direct_seen ?? 0) || b.heard - a.heard,
        snr: () => (b.snr4 ?? -1e9) - (a.snr4 ?? -1e9) || b.heard - a.heard,
        rssi: () => (b.rssi ?? -1e9) - (a.rssi ?? -1e9) || b.heard - a.heard,
        heard: () => b.heard - a.heard || b.last_seen - a.last_seen,
        name: () => nameOf(a).localeCompare(nameOf(b)) || b.last_seen - a.last_seen,
      };
      return by[sort.key]();
    });
    return { list, isDirect, noHops };
  }, [nodes, sort]);

  const table = rows.list;
  // Three tallies, not two, and each one is a statement about the rows on screen
  // read straight off the daemon's field: a row whose hop count could not be read
  // is not "relayed".
  const directCount = table.filter(rows.isDirect).length;
  const unknownCount = table.filter(rows.noHops).length;
  const relayedCount = table.length - directCount - unknownCount;
  const namedCount = table.filter((n) => n.name).length;
  const relays = d?.relays ?? [];

  const order = SORTS.find((s) => s.key === sort.key)?.order ?? "";
  const shownRule = RULES.find((r) => r.key === rule) ?? RULES[0];

  return (
    <>
      <PageTitle
        title="Nodes"
        summary={
          <>
            {d?.direct_rule ?? "The daemon has not answered the rule this list was taken under."}
            {" — "}
            ordered {order}
            {sort.directFirst ? ", direct nodes first" : ""}.
          </>
        }
        help="A name is what a sender said about itself; the frame it arrived in is named on the node."
      >
        <span className="nd-live" role="status">
          <span className="nd-live-dot" />
          every 5 s
        </span>
      </PageTitle>

      {data.error && !d ? (
        <div className="card pad">
          <div className="empty">
            <div className="big">⚠</div>
            <p>The daemon did not answer the node table: {data.error.message}</p>
          </div>
        </div>
      ) : null}

      <div className="card pad">
        <div className="nodes-bar">
          <label className="field nd-field-airframe">
            <span>Airframe</span>
            <select
              value={airframe}
              onChange={(ev) => pickAirframe(ev.target.value as AirframeRule)}
              title="Narrow the table to one protocol — the daemon applies it and reports the whole table's split beside it"
            >
              {AIRFRAMES.map((a) => (
                <option key={a.key} value={a.key}>
                  {a.label}
                </option>
              ))}
            </select>
          </label>
          <label className="field nd-field-rule">
            <span>Nodes</span>
            <select
              value={rule}
              onChange={(ev) => pickRule(ev.target.value as DirectRule)}
              title="Which nodes to ask the daemon for — it applies the rule and says so in the subtitle"
            >
              {RULES.map((r) => (
                <option key={r.key} value={r.key} title={r.blurb}>
                  {r.label}
                </option>
              ))}
            </select>
          </label>
          <label className="field nd-field-sort">
            <span>Sort by</span>
            <select value={sort.key} onChange={(ev) => setKey(ev.target.value as SortKey)}>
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
              onChange={(ev) => setDirectFirst(ev.target.checked)}
            />
            <span>Direct first</span>
          </label>
          <div className="nodes-tally">
            {d ? (
              <>
                <span
                  className="badge teal mono"
                  title="count is the rows this answer carries; total is how many rows the daemon's rule matched before the cap"
                >
                  {count(d.count)} of {count(d.total)} nodes, rule {shownRule.key}
                </span>
                {d.by_airframe ? (
                  <span
                    className="badge dim mono"
                    title="the whole table split by airframe — this count never filters, whatever the dropdowns say"
                  >
                    table {formatNumber(d.by_airframe.meshtastic)} MT · {formatNumber(d.by_airframe.meshcore)} MC
                  </span>
                ) : null}
                <span
                  className="badge dim mono"
                  title="known is the whole neighbour table this run has built, whatever rule the rows below were filtered by"
                >
                  {count(d.known)} known
                </span>
                <span className="badge dim mono">{formatNumber(directCount)} rows direct</span>
                <span className="badge dim mono">{formatNumber(relayedCount)} rows relayed</span>
                {unknownCount > 0 ? (
                  <span className="badge dim mono">{formatNumber(unknownCount)} rows no hop count</span>
                ) : null}
                <span className="badge dim mono">{formatNumber(namedCount)} rows named</span>
                <span className="badge dim mono">
                  {formatNumber(relays.length)} relay {relays.length === 1 ? "byte" : "bytes"}
                </span>
              </>
            ) : (
              <span className="badge dim">waiting for the first answer</span>
            )}
          </div>
        </div>

        <p className="n nd-note">
          Asking the daemon for <b>{shownRule.blurb}</b>
          {airframe !== "all" ? (
            <>
              {" · "}
              <b>{d?.airframe_rule ?? (airframe === "meshtastic" ? "Meshtastic rows only" : "MeshCore rows only")}</b>
            </>
          ) : null}
          . Both filters are the daemon&rsquo;s, not this page&rsquo;s: the route applies them and
          answers with these rows, so nothing is hidden from the table by a test written in the
          browser.
        </p>

        {d?.truncated ? (
          <div className="notice warn nd-note">
            <AlertTriangle size={15} />
            <div>
              <strong>
                The daemon answered {count(d.count)} of the {count(d.total)} nodes its rule matched.
              </strong>
              <p className="n">
                The answer is capped, so a node missing from this table may simply be past the cap
                rather than unheard. Every tally above counts the rows shown, not the air.
              </p>
            </div>
          </div>
        ) : null}

        {sort.directFirst && d && table.length > 0 && directCount === 0 ? (
          <p className="n nd-note">
            Direct first is on and no row here reads direct, so the order below is the
            sort&rsquo;s alone. The daemon&rsquo;s rule for these rows: {d.direct_rule}
          </p>
        ) : null}

        <details className="inline-help nd-help">
          <summary>How to read these rows</summary>
          <div className="page-help-body">
            <p>
              <b>Direct</b> is the daemon&rsquo;s verdict on a node&rsquo;s <em>last</em> frame: a
              Meshtastic header whose <em>hop_limit</em> had not moved from <em>hop_start</em>, or a
              MeshCore advert with an empty flood path. Every other row is a repeater&rsquo;s copy,
              so its RSSI describes the repeater. {DIRECT_VS_EVER}
            </p>
            <p>{CLAIM_NOTE}</p>
            <p>
              Every number is the daemon&rsquo;s: <code>GET /api/nodes</code> answers rows already
              sorted with its own verdicts and counters, and the rule sentence above is{" "}
              <code>direct_rule</code> quoted.
            </p>
          </div>
        </details>
      </div>

      <div className="card table-wrap">
        {table.length === 0 ? (
          <div className="empty">
            <div className="big">◎</div>
            Nothing matches this rule.
            <p className="n">
              {d
                ? `In the daemon’s words, these rows are ${d.direct_rule}. `
                : "The daemon has not answered this table yet. "}
              Before concluding the air is silent, ask for <b>All nodes</b> — and remember silence
              on one side of a link is not evidence.
            </p>
          </div>
        ) : (
          <table className="data">
            <thead>
              <tr>
                <th>Node</th>
                <th>Protocol</th>
                <th>Last frame heard as</th>
                <th>Relays</th>
                <th>Heard</th>
                <th>RSSI / SNR</th>
                <th>Times</th>
              </tr>
            </thead>
            <tbody>
              {table.map((n) => (
                <NodeRow
                  key={n.id}
                  n={n}
                  now={now}
                  open={detailId === n.id}
                  onOpen={() => setDetailId(n.id)}
                />
              ))}
            </tbody>
          </table>
        )}
      </div>

      <div className="card pad nd-relays">
        <h2 className="nd-title">
          <Radio size={14} />
          Relay bytes
        </h2>
        <p className="n">
          Relay bytes this run has seen, with the ids they match — leading byte for MeshCore,
          low byte for Meshtastic. {RELAY_NOTE}
        </p>
        {relays.length === 0 ? (
          <p className="n nd-note">
            {d?.relays_note ??
              "The daemon answered no relay table and no sentence explaining it, so nothing is claimed here."}
          </p>
        ) : (
          <div className="table-wrap">
            <table className="data nd-ro">
              <thead>
                <tr>
                  <th>Byte</th>
                  <th>Protocol</th>
                  <th>Heard</th>
                  <th>First / last</th>
                  <th>Path positions</th>
                  <th>RSSI / SNR</th>
                  <th>Named nodes for this byte</th>
                </tr>
              </thead>
              <tbody>
                {relays.map((r) => (
                  <RelayRow key={`${r.protocol}:${r.byte}`} r={r} now={now} />
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <footer className="page-foot">
        <Info size={13} />
        <span>
          A node is something this radio heard, not a device it spoke to — names are claims from
          packets {d ? `· the daemon’s rule for these rows: ${d.direct_rule}` : ""}
        </span>
      </footer>

      {detail ? (
        <NodeDetailDialog
          n={detail}
          now={now}
          onClose={() => setDetailId(null)}
          onOpenPacket={openViewer}
        />
      ) : null}

      <PacketViewerDialog target={viewer} onClose={closeViewer} />
    </>
  );
}

/* ------------------------------------------------------------------ one node row --- */

function NodeRow({
  n,
  now,
  onOpen,
  open,
}: {
  n: NodeInfo;
  now: number;
  onOpen: () => void;
  open: boolean;
}) {
  const verdict = directVerdict(n);
  const pos = positionOf(n);
  const via = n.via ?? [];
  const source = nameSourceText(n.name_source, n.node);

  return (
    <tr
      className={`nd-row${open ? " nd-row-open" : ""}`}
      tabIndex={0}
      role="button"
      aria-label={`Notes for ${n.name ?? n.id}`}
      onClick={onOpen}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onOpen();
        }
      }}
    >
      <td>
        <div className="nd-name-cell">
          {n.name ? (
            <span className="nd-name" title={source}>
              {n.name}
              {n.short_name ? <span className="nd-short mono"> {n.short_name}</span> : null}
            </span>
          ) : (
            <>
              <span className="mono nd-id">{n.id}</span>{" "}
              <span className="badge dim" title={source}>
                unnamed
              </span>
            </>
          )}
        </div>
        <span className="nd-sub" title={pos ? `the packet carried ${pos.raw}` : undefined}>
          <span className="mono">{n.node}</span> · {addrWord(n.proto)}
          {n.name ? ` · ${nameSourceShort(n.name_source)}` : ""}
          {n.infrastructure ? " · said it is infrastructure" : ""}
          {pos ? ` · position ${pos.text} (stated)` : ""}
        </span>
      </td>
      <td>
        {/* The tint is the two protocols this page has a word for; a third one
            would otherwise borrow Meshtastic's blue and read as that airframe. */}
        <span
          className={`badge ${
            n.proto === "meshcore" ? "violet" : n.proto === "meshtastic" ? "blue" : "dim"
          }`}
        >
          {n.proto === "meshcore" ? "MC" : n.proto === "meshtastic" ? "MT" : n.proto}
        </span>
        <span className="nd-sub">
          {protoWord(n.proto)}
          {n.kind ? (
            <span className="nd-kind" title="the daemon’s own kind word for this row">
              {" "}
              · {n.kind}
            </span>
          ) : null}
        </span>
      </td>
      <td>
        <span className={`nd-direct nd-direct-${verdict.tone}`} title={verdict.title}>
          <span aria-hidden className="nd-mark">
            {verdict.mark}
          </span>
          {verdict.word}
        </span>
      </td>
      <td className="mono">
        {hopsText(n.hops)}
        {via.length > 0 ? (
          <span className="nd-sub">bytes {via.map(byteHex).join(" ")}</span>
        ) : (
          <span className="nd-sub">no relay byte seen in front of it</span>
        )}
      </td>
      <td className="mono">
        {count(n.heard)}
        <span className="nd-sub">
          {count(n.direct_heard)} direct · {count(n.relayed_heard)} relayed ·{" "}
          {count(n.hops_unknown_heard)} no hop count
        </span>
      </td>
      <td className="mono">
        {level(n.rssi, rssiDba)}
        <span className="nd-sub">
          last SNR {level(n.snr_last4, snrDba)} · best {level(n.snr4, snrDba)}
        </span>
      </td>
      <td>
        <span className="nd-when">{relative(n.last_seen, now)}</span>
        <span className="nd-sub">direct {agoOrNever(n.direct_seen, now)}</span>
      </td>
    </tr>
  );
}

/* ------------------------------------------------------------------ relay byte row --- */

function RelayRow({ r, now }: { r: RelayView; now: number }) {
  const positions = r.hops_positions ?? [];
  const named = r.candidates ?? [];
  const unnamed = r.unnamed_matches ?? 0;

  return (
    <tr>
      <td className="mono">
        <span className="nd-byte mono">{relayHex(r.byte)}</span>
      </td>
      <td>
        <span className="badge dim">{protoWord(r.protocol)}</span>
      </td>
      <td className="mono">{count(r.heard)}</td>
      <td className="mono">
        first {relative(r.first_seen, now)}
        <span className="nd-sub">last {relative(r.last_seen, now)}</span>
      </td>
      <td className="mono">
        {positions.length ? positions.join(" ") : "no position answered"}
        <span className="nd-sub">{positionsNote(r.protocol)}</span>
      </td>
      <td className="mono">
        {level(r.rssi, rssiDba)}
        <span className="nd-sub">best SNR {level(r.snr4, snrDba)}</span>
      </td>
      <td>
        {named.length === 0 && unnamed === 0 ? (
          <div className="nd-cand-none">{noCandidateText(r.protocol)}</div>
        ) : (
          <>
            {named.map((c) => (
              <div className="nd-cand" key={c.id}>
                <span className="nd-cand-name">
                  {c.name ?? "a node this daemon has never named"}
                  {c.short_name ? <span className="nd-short mono"> {c.short_name}</span> : null}
                </span>
                <span className="nd-sub">
                  <span className="mono">{c.id}</span> · {protoWord(c.protocol)} · matched the{" "}
                  {matchedText(c.matched)} · {hopsText(c.hops)} on its last frame · last{" "}
                  {relative(c.last_seen, now)} · rssi {level(c.rssi, rssiDba)} · best SNR{" "}
                  {level(c.snr4, snrDba)}
                  {c.infrastructure ? " · said it is infrastructure" : ""}
                </span>
              </div>
            ))}
            {unnamed > 0 ? (
              <div className="nd-cand-none">
                {formatNumber(unnamed)} node{unnamed === 1 ? "" : "s"} match this byte but{" "}
                {unnamed === 1 ? "has" : "have"} never announced a name.
              </div>
            ) : null}
          </>
        )}
      </td>
    </tr>
  );
}

/* ------------------------------------------------------------------ the detail dialog --- */

/**
 * What the daemon knows about one node, opened from its row.
 *
 * Page-local on purpose: a node is not a frame, so this dialog never renders
 * bytes. It prints the identity, hearing and level notes the daemon keeps, and
 * hands each frame to `PacketViewerDialog`, which is the only place on this page
 * bytes are read. It has no Escape handler of its own while a viewer is stacked on
 * it, so one press closes only the dialog on top, and the gate sits below the
 * viewer's z-index for the same reason.
 */
function NodeDetailDialog({
  n,
  now,
  onClose,
  onOpenPacket,
}: {
  n: NodeInfo;
  now: number;
  onClose: () => void;
  onOpenPacket: (target: ViewerTarget, from: HTMLElement) => void;
}) {
  const closeRef = useRef<HTMLButtonElement>(null);

  // Save and restore, never assign: a viewer stacked on this dialog does the
  // same thing, and a hardcoded "" would leave the page scrollable behind it.
  useEffect(() => {
    const prev = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    closeRef.current?.focus();
    return () => {
      document.body.style.overflow = prev;
    };
  }, []);

  const verdict = directVerdict(n);
  const via = n.via ?? [];
  const pos = positionOf(n);

  return (
    <div
      className="nd-gate"
      role="dialog"
      aria-modal="true"
      aria-label={`Node notes for ${n.name ?? n.id}`}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="card nd-card">
        <header className="nd-card-head">
          <div>
            <h2>{n.name ?? "A node with no name"}</h2>
            <p className="n">
              <span className="mono">{n.id}</span> · {protoWord(n.proto)}
              {n.kind ? ` · ${n.kind}` : ""} · the daemon’s {addrWord(n.proto)}{" "}
              <span className="mono">{n.node}</span>
            </p>
          </div>
          <button
            type="button"
            ref={closeRef}
            className="btn icon-only"
            onClick={onClose}
            aria-label="Close node notes"
          >
            <X size={16} />
          </button>
        </header>

        <div className="nd-facts">
          <Fact
            label="Identity"
            lines={[
              n.name
                ? `named “${n.name}”${n.short_name ? ` (${n.short_name})` : ""}`
                : `no name has reached us — the ${addrWord(n.proto)} is all this id has`,
              nameSourceText(n.name_source, n.node),
              hwModelText(n.hw_model),
              mtRoleText(n.mt_role),
              n.infrastructure
                ? "what it announced read as infrastructure — a claim in a packet, not something we tested"
                : "nothing it announced read as infrastructure",
              n.advert_ts === undefined
                ? "no MeshCore advert timestamp answered"
                : n.advert_ts === null
                  ? "no MeshCore advert timestamp for this node"
                  : `advert timestamp ${n.advert_ts} — ${clock(n.advert_ts)} (${relative(n.advert_ts, now)}), the newest advert the daemon has seen from it`,
              pos
                ? `position ${pos.text} — stated in a packet, not measured here (the packet carried ${pos.raw})`
                : "that node has stated no position",
            ]}
            foot={CLAIM_NOTE}
          />

          <Fact
            label="Hearings"
            lines={[
              `heard ${count(n.heard)} frames in total`,
              `${count(n.direct_heard)} of them at zero relays`,
              `${count(n.relayed_heard)} carried by at least one relay`,
              `${count(n.hops_unknown_heard)} with no hop count we could read`,
              `last frame read ${verdict.word}${
                n.hops === null || n.hops === undefined
                  ? ""
                  : ` · ${n.hops} relay${n.hops === 1 ? "" : "s"} in front of it`
              }`,
              via.length
                ? `relay bytes its frames have carried, in the order first seen: ${via.map(byteHex).join(" ")}`
                : "no relay byte has ever been seen in front of this node’s frames",
            ]}
            foot={DIRECT_VS_EVER}
          />

          <Fact
            label="Levels and times"
            lines={[
              n.rssi === null || n.rssi === undefined
                ? "no RSSI on this row — the daemon keeps no level rather than record a failed " +
                  "packet-status read as 0 dBm, and a failed read never replaces a level it did " +
                  "read, so an absent one is not a level of zero"
                : `RSSI ${rssiDba(n.rssi)} on the last frame only`,
              `last-frame SNR ${level(n.snr_last4, snrDba)}`,
              `best SNR ever heard from it ${level(n.snr4, snrDba)}`,
              `last heard ${relative(n.last_seen, now)}`,
              `first heard ${relative(n.first_seen, now)}${
                n.first_seen ? "" : " — this row carries no first-hear time"
              }`,
              `last heard directly ${agoOrNever(n.direct_seen, now)}`,
            ]}
          />

          <section className="nd-fact nd-fact-wide">
            <h3 className="nd-title">Frames</h3>
            <PacketLink which="name" n={n} now={now} onOpen={onOpenPacket} />
            <PacketLink which="last" n={n} now={now} onOpen={onOpenPacket} />
            <p className="n">
              A frame marked <b>not decrypted</b> opened no armed key: its bytes are on air and are
              in the viewer, but its payload was not read, so nothing inside it is known.
            </p>
          </section>
        </div>
      </div>
    </div>
  );
}

function Fact({ label, lines, foot }: { label: string; lines: string[]; foot?: string }) {
  return (
    <section className="nd-fact">
      <h3 className="nd-title">{label}</h3>
      <ul className="nd-fact-lines">
        {lines.map((l, i) => (
          <li key={i}>{l}</li>
        ))}
      </ul>
      {foot ? <p className="n">{foot}</p> : null}
    </section>
  );
}

/**
 * One of the two frames a node can point at. `PacketRef` carries only what the
 * snoop ring still holds — cursor, time, protocol, kind, slot, whether an armed
 * channel opened it — so this prints exactly those six and nothing else. No
 * reference means the ring has evicted that frame, which is said out loud rather
 * than left as a dead link.
 */
function PacketLink({
  which,
  n,
  now,
  onOpen,
}: {
  which: "name" | "last";
  n: NodeInfo;
  now: number;
  onOpen: (target: ViewerTarget, from: HTMLElement) => void;
}) {
  const ref: PacketRef | null | undefined = which === "name" ? n.name_packet : n.last_packet;
  const target = viewerFor(n, which);
  const heading =
    which === "name" ? "The frame this name arrived in" : "The last frame heard from this node";

  return (
    <div className="nd-packet">
      <div className="nd-packet-head">
        <span className="nd-packet-what">{heading}</span>
        {ref ? (
          <span className="mono nd-packet-meta">
            event #{ref.seq} · {clock(ref.ts)} ({relative(ref.ts, now)}) · {protoWord(ref.protocol)}{" "}
            {ref.kind} · slot {ref.slot}
          </span>
        ) : (
          <span className="nd-packet-meta">
            no reference — that frame is no longer in the daemon&rsquo;s ring
          </span>
        )}
      </div>
      {ref ? (
        <div className="nd-packet-row">
          {/* Three answers, not two: a daemon that did not answer `decoded` is not
              a daemon that said the frame was unreadable. */}
          <span
            className={`badge${
              typeof ref.decoded !== "boolean" ? " dim" : ref.decoded ? " teal" : " amber"
            }`}
          >
            {typeof ref.decoded !== "boolean"
              ? "decryption not answered"
              : ref.decoded
                ? "decrypted"
                : "not decrypted"}
          </span>
          {target ? (
            <button
              type="button"
              className="btn sm"
              onClick={(e) => onOpen(target, e.currentTarget)}
            >
              <ScrollText size={13} />
              Open this frame in the packet viewer
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
