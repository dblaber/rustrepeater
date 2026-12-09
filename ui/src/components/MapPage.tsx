import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import * as L from "leaflet";
import "leaflet/dist/leaflet.css";
import { MapPin, ScrollText, X } from "lucide-react";
import { getNodes, type DirectRule, type NodeInfo } from "../api";
import { RULES } from "./NodesPage";
import { useAuth } from "../context/AuthContext";
import { usePoll } from "../hooks/usePoll";
import { useNow } from "../hooks/useNow";
import { clock, formatNumber, latLon, relative, rssiDba, snrDba } from "../format";
import { PacketViewerDialog, type ViewerTarget } from "./PacketViewerDialog";
import { PageTitle } from "./PageTitle";
import { useResolvedTheme } from "../theme";
import "../styles/map.css";

/**
 * Where the nodes the daemon has heard are, on real map tiles.
 *
 * Four rules, all of them the project's:
 *
 * 1. **A position is a claim.** `POSITION_APP` packets and MeshCore adverts are
 *    not signed (fact 19), so every coordinate here is labelled *stated*, and the
 *    panel names the message it arrived in and the moment we heard it. A node
 *    that has moved does not move until it publishes again, and the age shown is
 *    ours, not the sender's fix time.
 * 2. **No position, no marker.** A node whose rows carry no coordinates is listed
 *    under the map, never drawn at `0, 0`: firmware's all-zero `Position` means
 *    "no fix", and a marker in the Gulf of Guinea would be a marker about a node
 *    that said nothing. The daemon refuses out-of-range coordinates for the same
 *    reason.
 * 3. **The tiles are somebody else's pixels.** They are fetched by the browser,
 *    from `tile.openstreetmap.org`, which is the one foreign origin the CSP names;
 *    the daemon itself never fetches anything for this page. Their CDN requires a
 *    `Referer` on the request, which is why the daemon answers
 *    `Referrer-Policy: origin-when-cross-origin` and not `no-referrer` — see
 *    `docs/osm-tile-usage.md` §1 before changing that header. Tiles are a toggle,
 *    and with them off the page is the same information over a grey grid — a host
 *    with no route to the internet gets the nodes, not an empty box.
 * 4. **The view is the operator's.** The map fits itself to the first answer that
 *    has points and then keeps its hands off the viewport: a map that re-centres
 *    every 5 s cannot be looked at. `Fit to nodes` does it again, on request.
 */

const RULE_KEY = "rustrepeater.nodes.rule";
const TILES_KEY = "rustrepeater.map.tiles";
const NODE_LIMIT = 500;

/** OpenStreetMap's raster tiles. `maxZoom: 19` is what their servers serve; the
 *  attribution is their usage policy's requirement, not decoration. */
const TILE_URL = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
const TILE_ATTR =
  '&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors';

/** Where to sit when nothing has a position yet: a world view, because a default
 *  zoomed somewhere arbitrary would read as "the nodes are around here". */
const WORLD: L.LatLngExpression = [20, 0];
const WORLD_ZOOM = 2;

const PROTO_MC = "meshcore";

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
    // A browser that refuses storage is not a reason to stop drawing.
  }
}

interface Plotted {
  n: NodeInfo;
  lat: number;
  lon: number;
}

export function MapPage() {
  const credential = useAuth().version();
  const now = useNow();

  const [rule, setRule] = useState<DirectRule>(() =>
    RULES.some((r) => r.key === readStored(RULE_KEY, "all"))
      ? (readStored(RULE_KEY, "all") as DirectRule)
      : "all",
  );
  const [tiles, setTiles] = useState(() => readStored(TILES_KEY, "on") !== "off");
  const [selected, setSelected] = useState<string | null>(null);
  const [viewer, setViewer] = useState<ViewerTarget | null>(null);
  const [tileProblem, setTileProblem] = useState(false);

  const holder = useRef<HTMLDivElement | null>(null);
  const map = useRef<L.Map | null>(null);
  const tileLayer = useRef<L.TileLayer | null>(null);
  const marks = useRef<L.LayerGroup | null>(null);
  /** Whether the viewport has been fitted once. Fitting is a one-time courtesy. */
  const fitted = useRef(false);

  const data = usePoll(() => getNodes(rule, NODE_LIMIT), 5000, [credential, rule]);
  const d = data.data;
  const nodes = useMemo(() => d?.nodes ?? [], [d]);

  const plotted = useMemo<Plotted[]>(
    () =>
      nodes
        .filter((n) => typeof n.lat === "number" && typeof n.lon === "number")
        .map((n) => ({ n, lat: n.lat as number, lon: n.lon as number })),
    [nodes],
  );
  // `undefined` counts too: a daemon older than these fields omits them, and an
  // omitted coordinate is the same answer as a null one — nothing published.
  const homeless = useMemo(
    () => nodes.filter((n) => typeof n.lat !== "number" || typeof n.lon !== "number"),
    [nodes],
  );

  /* ---------------------------------------------------------------- the map --- */

  useEffect(() => {
    if (!holder.current) return;
    const m = L.map(holder.current, {
      center: WORLD,
      zoom: WORLD_ZOOM,
      zoomControl: true,
      attributionControl: true,
      // The keyboard is the operator's to use; Leaflet's own arrow-key pan would
      // eat them while the page is being scrolled.
      keyboard: false,
    });
    marks.current = L.layerGroup().addTo(m);
    map.current = m;
    return () => {
      m.remove();
      map.current = null;
      marks.current = null;
      tileLayer.current = null;
    };
  }, []);

  // Tiles on or off. Off is a real mode, not a failure: the markers, their
  // colours and the fit all work without a tile server.
  useEffect(() => {
    const m = map.current;
    if (!m) return;
    if (!tiles) {
      if (tileLayer.current) {
        m.removeLayer(tileLayer.current);
        tileLayer.current = null;
      }
      setTileProblem(false);
      return;
    }
    if (tileLayer.current) return;
    const layer = L.tileLayer(TILE_URL, {
      attribution: TILE_ATTR,
      maxZoom: 19,
      crossOrigin: true,
    });
    layer.on("tileerror", () => setTileProblem(true));
    layer.on("tileload", () => setTileProblem(false));
    layer.addTo(m);
    tileLayer.current = layer;
  }, [tiles]);

  // The markers. Rebuilt whenever the rows — or the theme — change; a few
  // hundred circle markers are cheaper to rebuild than to diff, and the viewport
  // is not touched here.
  //
  // Leaflet draws in SVG and its `color`/`fillColor` options take a **literal**
  // colour, not `var(--token)` (a `var()` string is parsed by CSSOM on an
  // element, not by the canvas/SVG attribute Leaflet writes). So the two tokens
  // are read off the document once per rebuild: the palette stays the single
  // source, and a theme flip after mount re-reads it instead of leaving one
  // theme's markers on the other theme's tiles.
  const theme = useResolvedTheme();
  useEffect(() => {
    const group = marks.current;
    if (!group) return;
    const cs = getComputedStyle(document.documentElement);
    const mt = cs.getPropertyValue("--map-mt").trim() || "#2dd4bf";
    const mc = cs.getPropertyValue("--map-mc").trim() || "#8b5cf6";
    group.clearLayers();
    for (const p of plotted) {
      const direct = p.n.direct === true;
      const isMc = p.n.proto === PROTO_MC;
      const marker = L.circleMarker([p.lat, p.lon], {
        radius: direct ? 9 : 7,
        // Colour carries the airframe; **direct** is carried by the shape — a
        // filled disc versus a hollow ring — so it survives greyscale, as every
        // other surface in this dashboard does.
        color: isMc ? mc : mt,
        weight: 2,
        fillColor: isMc ? mc : mt,
        fillOpacity: direct ? 0.9 : 0.15,
        opacity: direct ? 1 : 0.8,
        dashArray: direct ? undefined : "3 3",
      });
      marker.bindTooltip(tooltip(p.n), { direction: "top", offset: [0, -8] });
      marker.on("click", () => setSelected(p.n.id));
      marker.addTo(group);
    }
  }, [plotted, theme]);

  // Fit once, and again when the rule changes or the operator asks.
  useEffect(() => {
    fitted.current = false;
    setSelected(null);
  }, [rule]);

  useEffect(() => {
    const m = map.current;
    if (!m || fitted.current || plotted.length === 0) return;
    fitted.current = true;
    fitTo(m, plotted);
  }, [plotted]);

  const doFit = () => {
    if (map.current && plotted.length > 0) {
      fitted.current = true;
      fitTo(map.current, plotted);
    }
  };

  // Either half of that lookup matters: a node selected from the list of rows
  // without coordinates has no marker, and its facts are exactly the sentence
  // "this node never published a position".
  const selectedNode = useMemo(
    () =>
      plotted.find((p) => p.n.id === selected)?.n ??
      nodes.find((n) => n.id === selected) ??
      null,
    [plotted, nodes, selected],
  );

  const shownRule = RULES.find((r) => r.key === rule) ?? RULES[0];

  return (
    <>
      <PageTitle
        title="Map"
        summary={
          <>
            {d?.direct_rule ?? "The daemon has not answered the rule these nodes were taken under."}
            {" — "}
            {formatNumber(plotted.length)} of {formatNumber(nodes.length)} rows have coordinates.
          </>
        }
        help="Every position is stated: the node said where it is, in a frame this daemon can name but did not verify. A node with no coordinates is listed under the map, never drawn at 0, 0."
      >
        <span className="badge dim">
          <MapPin size={13} />
          {tiles ? "OpenStreetMap tiles" : "tiles off"}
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

      {tileProblem ? (
        <div className="notice warn mp-notice">
          <div>
            <strong>The tiles did not load.</strong>
            <p className="n">
              The browser could not fetch tiles from <code>tile.openstreetmap.org</code>. The
              markers are still there — the map, not the tiles, is what the daemon answers — so this
              is a route to that host from <em>the machine showing this page</em>, not a problem
              with the radio. Tiles can be switched off below.
            </p>
          </div>
        </div>
      ) : null}

      <div className="mp-layout">
        <div className="card mp-card">
          <div className="mp-bar">
            <label className="field mp-field">
              <span>Nodes</span>
              <select
                value={rule}
                onChange={(ev) => {
                  setRule(ev.target.value as DirectRule);
                  store(RULE_KEY, ev.target.value);
                }}
                title="Which nodes to ask the daemon for — the same rule /nodes applies"
              >
                {RULES.map((r) => (
                  <option key={r.key} value={r.key}>
                    {r.label}
                  </option>
                ))}
              </select>
            </label>

            <button
              type="button"
              className="btn ghost mp-btn"
              onClick={doFit}
              disabled={plotted.length === 0}
              title="Frame the map on the nodes that have coordinates"
            >
              Fit to nodes
            </button>

            <label className="mp-toggle">
              <input
                type="checkbox"
                checked={tiles}
                onChange={(ev) => {
                  setTiles(ev.target.checked);
                  store(TILES_KEY, ev.target.checked ? "on" : "off");
                }}
              />
              <span>Map tiles</span>
            </label>

            <span className="mp-legend">
              <span className="mp-key mp-key-direct" aria-hidden />
              heard direct ·{" "}
              <span className="mp-key mp-key-relay" aria-hidden />
              a repeater&rsquo;s copy · <span className="mp-key mp-key-mc" aria-hidden />
              MeshCore
            </span>
          </div>

          <div className="mp-map" ref={holder} role="region" aria-label="Map of heard nodes" />

          <p className="n mp-note">
            Asking the daemon for <b>{shownRule.blurb}</b> — the same rule <code>/nodes</code> uses,
            stored under the same key, so the two pages cannot disagree about what &ldquo;direct&rdquo;
            was asked for. Tiles are fetched by this browser from OpenStreetMap; the daemon fetches
            nothing, and with tiles off the same markers sit on a plain grid.
          </p>
        </div>

        <div className="card pad mp-side">
          {selectedNode ? (
            <NodePlace
              n={selectedNode}
              now={now}
              onClose={() => setSelected(null)}
              onOpenPacket={(t) => setViewer(t)}
            />
          ) : (
            <>
              <h2 className="mp-side-h">No node selected</h2>
              <p className="n">
                Pick a marker to see what this daemon heard from that node: when, how, at what level,
                and the frame its position arrived in.
              </p>
              {plotted.length === 0 ? (
                <div className="empty">
                  <div className="big">◎</div>
                  Nothing to plot.
                  <p className="n">
                    {d
                      ? `These rows are, in the daemon’s words, ${d.direct_rule}. `
                      : "The daemon has not answered this table yet. "}
                    A node has to have published a position — a Meshtastic{" "}
                    <code>POSITION_APP</code> packet or a MeshCore advert with lat/lon — before it
                    can appear here.
                  </p>
                </div>
              ) : null}
            </>
          )}

          {homeless.length > 0 ? (
            <div className="mp-unplaced">
              <h3 className="mp-side-h">
                {formatNumber(homeless.length)} {homeless.length === 1 ? "node" : "nodes"} heard
                without a position
              </h3>
              <p className="n">
                Not drawn. A node that has never published coordinates is not at <code>0, 0</code>,
                so this page lists them instead of inventing a place for them.
              </p>
              <ul>
                {homeless.slice(0, 40).map((n) => (
                  <li key={n.id}>
                    <button type="button" className="mp-unplaced-row" onClick={() => setSelected(n.id)}>
                      <span className="mono">{n.node ?? n.id}</span>
                      {n.name ? <span> {n.name}</span> : <span className="badge dim">unnamed</span>}
                      <span className="mp-sub">{relative(n.last_seen, now)}</span>
                    </button>
                  </li>
                ))}
              </ul>
              {homeless.length > 40 ? (
                <p className="n mp-sub">
                  …and {formatNumber(homeless.length - 40)} more. The table on <code>/nodes</code>{" "}
                  holds every row.
                </p>
              ) : null}
            </div>
          ) : null}
        </div>
      </div>

      <PacketViewerDialog target={viewer} onClose={() => setViewer(null)} />
    </>
  );
}

function fitTo(m: L.Map, pts: Plotted[]) {
  const b = L.latLngBounds(pts.map((p) => [p.lat, p.lon] as L.LatLngExpression));
  if (pts.length === 1) m.setView(b.getCenter(), Math.max(m.getZoom(), 12));
  else m.fitBounds(b.pad(0.25));
}

/** The hover label. Names and ids are sender-supplied text, so they go in as
 *  `textContent` on a detached element rather than as an HTML string: Leaflet
 *  would otherwise paste a node&rsquo;s chosen name into the DOM as markup. */
function tooltip(n: NodeInfo): HTMLElement {
  const el = document.createElement("div");
  el.className = "mp-tip";
  const name = document.createElement("b");
  name.textContent = n.name ?? "unnamed";
  const id = document.createElement("span");
  id.className = "mono";
  id.textContent = ` ${n.node ?? n.id}`;
  const where =
    typeof n.lat === "number" && typeof n.lon === "number"
      ? `${latLon(n.lat)}, ${latLon(n.lon)} · ${relative(n.last_seen, Date.now() / 1000)}`
      : relative(n.last_seen, Date.now() / 1000);
  const sub = document.createElement("span");
  sub.textContent = ` ${where}`;
  el.append(name, id, document.createElement("br"), sub);
  return el;
}

/* ------------------------------------------------------------------ the side panel --- */

function NodePlace({
  n,
  now,
  onClose,
  onOpenPacket,
}: {
  n: NodeInfo;
  now: number;
  onClose: () => void;
  onOpenPacket: (t: ViewerTarget) => void;
}) {
  const hasPos = typeof n.lat === "number" && typeof n.lon === "number";
  const posPacket = n.pos_packet ?? null;
  const lastPacket = n.last_packet ?? null;

  return (
    <div className="mp-place">
      <div className="mp-place-head">
        <div>
          <h2 className="mp-side-h">{n.name ?? "Unnamed node"}</h2>
          <span className="mp-sub mono">
            {n.node ?? n.id} · {n.proto === PROTO_MC ? "MeshCore" : n.proto === "meshtastic" ? "Meshtastic" : n.proto}
            {n.kind ? ` · ${n.kind}` : ""}
          </span>
        </div>
        <button type="button" className="btn ghost mp-close" onClick={onClose} aria-label="Close">
          <X size={15} />
        </button>
      </div>

      <div className="mp-facts">
        <Fact k="Position">
          {hasPos ? (
            <span className="mono">
              {latLon(n.lat)}, {latLon(n.lon)}
              <span className="badge dim">stated</span>
            </span>
          ) : (
            "no coordinate published"
          )}
        </Fact>

        {hasPos && n.alt_m !== null && n.alt_m !== undefined ? (
          <Fact k="Altitude">
            <span className="mono">{n.alt_m} m</span> <span className="badge dim">stated</span>
          </Fact>
        ) : null}

        <Fact k="Heard">
          {n.direct === true ? "direct" : "via relay"}
          {n.hops !== null && n.hops !== undefined ? ` · ${n.hops} hop${n.hops === 1 ? "" : "s"}` : ""}
          {n.via && n.via.length > 0 ? (
            <span className="mono"> · {n.via.map(byteHex).join(" ")}</span>
          ) : null}
        </Fact>

        <Fact k="Name source">{n.name ? nameShort(n.name_source) : "never named"}</Fact>
        <Fact k="Carried by">{n.pos_via ?? "never published a position"}</Fact>
        <Fact k="Position heard">
          {n.pos_ts ? `${relative(n.pos_ts, now)} · ${clock(n.pos_ts)}` : "—"}
        </Fact>
        <Fact k="Sender fix time">
          {n.pos_fix_ts ? `${relative(n.pos_fix_ts, now)} · ${clock(n.pos_fix_ts)}` : "—"}
        </Fact>

        {n.pos_precision_bits ? <Fact k="Precision">{n.pos_precision_bits} bits</Fact> : null}

        <Fact k="Last frame">
          {relative(n.last_seen, now)} · heard {formatNumber(n.heard)},{" "}
          {formatNumber(n.direct_heard)} direct
        </Fact>

        <Fact k="Last level">
          <span className="mono">
            {n.rssi === null ? "—" : rssiDba(n.rssi)}
            {n.snr_last4 !== null && n.snr_last4 !== undefined ? ` · SNR ${snrDba(n.snr_last4)}` : ""}
          </span>
        </Fact>
      </div>
      <details className="inline-help mp-help">
        <summary>How to read a position</summary>
        <p className="n">
          A marker is the node&rsquo;s own statement, kept until it says otherwise. A relayed copy is
          drawn where its origin said it was, and its RSSI belongs to the repeater that forwarded it.
          A frame that is no longer in the ring cannot be opened, though the position it carried
          still stands.
        </p>
      </details>

      {posPacket ? (
        <button
          type="button"
          className="btn mp-btn"
          onClick={() =>
            onOpenPacket({
              seq: posPacket.seq,
              // The dialog prints this as its title, so it has to carry what the
              // frame was and whether it was readable — the same facts the row
              // chip shows, and nothing invented.
              label: `seq ${posPacket.seq} · ${posPacket.kind} · slot ${posPacket.slot} · ${clock(posPacket.ts)}${posPacket.decoded ? "" : " · not decrypted"}`,
            })
          }
        >
          <ScrollText size={15} /> Open packet
        </button>
      ) : hasPos ? (
        <p className="n mp-sub">That frame has aged out of the ring; the position stands.</p>
      ) : null}

      {lastPacket && lastPacket.seq !== posPacket?.seq ? (
        <button
          type="button"
          className="btn ghost mp-btn"
          onClick={() =>
            onOpenPacket({
              seq: lastPacket.seq,
              label: `seq ${lastPacket.seq} · ${lastPacket.kind} · slot ${lastPacket.slot} · ${clock(lastPacket.ts)}${lastPacket.decoded ? "" : " · not decrypted"}`,
            })
          }
        >
          <ScrollText size={15} /> Open last frame
        </button>
      ) : null}

    </div>
  );
}

function byteHex(b: number): string {
  return `0x${b.toString(16).padStart(2, "0")}`;
}

/** The claim behind a name, in one sentence that names the message it came from. */
function nameShort(source: string | null | undefined): string {
  switch ((source ?? "").toLowerCase().replace(/[-_]/g, "")) {
    case "mtnodeinfo":
    case "meshtasticnodeinfo":
      return "NodeInfo packet";
    case "mcadvert":
    case "meshcoreadvert":
      return "Advert (unsigned)";
    case "mqtt":
      return "MQTT bridge";
    case "":
      return "never named";
    default:
      return String(source);
  }
}


/** One row of the side panel: a micro label over a value, stacked so a sentence
 *  never lands in the label column and the panel cannot be cramped by its own
 *  longest key. */
function Fact({ k, children }: { k: string; children: ReactNode }) {
  return (
    <div className="mp-fact">
      <span className="mp-k">{k}</span>
      <span className="mp-v">{children}</span>
    </div>
  );
}
