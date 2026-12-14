import { useCallback, useEffect, useRef, useState } from "react";
import { getSnoop, snoopWsUrl, type SnoopEntry, type SnoopFilters } from "../api";
import { useAuth } from "../context/AuthContext";
import type { ConnStatus } from "./useEvents";

/**
 * How many rows the page keeps. The daemon always holds `capacity` (its own
 * ring); this is a **display** limit, applied here, so "unlimited" can mean
 * "everything the daemon still has" without asking the server to remember more.
 * 0 means unlimited-within-the-ring.
 */
export const RETENTION_CHOICES = [200, 500, 1000, 2000, 5000, 0];
export const RETENTION_UNLIMITED = 0;

const LIMIT_KEY = "rustrepeater.snoop.limit";

function readLimit(): number {
  const raw = localStorage.getItem(LIMIT_KEY);
  const n = raw === null ? NaN : Number(raw);
  return RETENTION_CHOICES.includes(n) ? n : 1000;
}

export interface SnoopApi {
  status: ConnStatus;
  /** Oldest first, deduplicated by `seq`, trimmed to the retention limit. */
  entries: SnoopEntry[];
  /** Highest snoop cursor delivered (0 = none). Independent of the log cursor. */
  cursor: number;
  /** Rows this page dropped to honour the retention limit. */
  trimmed: number;
  /** Times the fan-out overflowed and the socket fell behind. */
  lagged: number;
  /** Times the backlog was truncated because the ring had already evicted. */
  truncated: number;
  /** Ring size and how many entries it currently holds. */
  capacity: number;
  retained: number;
  /** Rows the daemon has ever recorded, including evicted ones. */
  heard: number;
  limit: number;
  setLimit: (n: number) => void;
  filters: SnoopFilters;
  setFilters: (f: Partial<SnoopFilters>) => void;
  clear: () => void;
  refresh: () => Promise<void>;
}

const ANY: SnoopFilters = { protocol: "", kind: "", decodedOnly: false };

/**
 * The live snoop feed: one `GET /api/snoop/events` socket whose backlog the
 * server sends first, so the list never needs a manual refresh. A lag frame
 * means our socket was too slow for the fan-out, and the same cursor read the
 * REST page answers is how the list gets whole again.
 *
 * Changing a filter rebuilds the list from the ring with that filter applied on
 * the server — the cursor is the ring's own, so the rows stay contiguous even
 * though the sequence now has holes.
 */
export function useSnoop(limitDefault?: number): SnoopApi {
  const credential = useAuth().version();
  const [filters, setFiltersState] = useState<SnoopFilters>(ANY);
  const [limit, setLimitState] = useState<number>(() => limitDefault ?? readLimit());

  const [status, setStatus] = useState<ConnStatus>("connecting");
  const [entries, setEntries] = useState<SnoopEntry[]>([]);
  const [cursor, setCursor] = useState(0);
  const [trimmed, setTrimmed] = useState(0);
  const [lagged, setLagged] = useState(0);
  const [truncated, setTruncated] = useState(0);
  const [meta, setMeta] = useState({ capacity: 0, retained: 0, heard: 0 });

  const cursorRef = useRef(0);
  const limitRef = useRef(limit);
  limitRef.current = limit;

  /** Append, dedup by cursor, then trim the oldest rows past the display cap. */
  const push = useCallback((rows: SnoopEntry[]) => {
    const fresh: SnoopEntry[] = [];
    for (const r of rows) {
      if (r.seq <= cursorRef.current) continue;
      cursorRef.current = r.seq;
      fresh.push(r);
    }
    if (fresh.length === 0) return;
    setCursor(cursorRef.current);
    setEntries((prev) => {
      const cap = limitRef.current;
      const next = [...prev, ...fresh];
      if (cap > 0 && next.length > cap) {
        const over = next.length - cap;
        setTrimmed((t) => t + over);
        return next.slice(over);
      }
      return next;
    });
  }, []);

  const loadBacklog = useCallback(
    async (since: number) => {
      try {
        const page = await getSnoop(filters, since, 1000);
        setMeta({ capacity: page.capacity, retained: page.retained, heard: page.heard });
        if (page.truncated) setTruncated((n) => n + 1);
        push(page.events);
        setStatus("live");
      } catch {
        setStatus("offline");
      }
    },
    [credential, filters, push],
  );

  useEffect(() => {
    let ws: WebSocket | null = null;
    let timer: number | undefined;
    let closed = false;
    setStatus("connecting");
    cursorRef.current = 0;
    setEntries([]);
    setCursor(0);
    setTrimmed(0);

    const connect = async () => {
      if (closed) return;
      // Seed from the REST cursor first — the same read the stream's backlog is
      // built from — so a page that opens onto a busy afternoon shows it, and so
      // the socket can ask for `since=<what we hold>` instead of guessing.
      await loadBacklog(cursorRef.current);
      if (closed) return;
      setStatus("connecting");
      const sock = new WebSocket(snoopWsUrl(filters, cursorRef.current, 1000));
      ws = sock;
      sock.onopen = () => setStatus("live");
      sock.onmessage = (msg) => {
        let frame: Record<string, unknown>;
        try {
          frame = JSON.parse(msg.data) as Record<string, unknown>;
        } catch {
          return;
        }
        switch (frame.kind) {
          case "hello":
            setMeta({
              capacity: Number(frame.capacity ?? 0),
              retained: Number(frame.retained ?? 0),
              heard: Number(frame.heard ?? 0),
            });
            setStatus("live");
            return;
          case "backlog":
            push((Array.isArray(frame.events) ? frame.events : []) as SnoopEntry[]);
            return;
          case "lag":
            setLagged((n) => n + 1);
            // The rows we missed are still in the ring: read them by cursor.
            void loadBacklog(Number(frame.cursor ?? cursorRef.current));
            return;
          case "truncated":
            // The ring evicted part of what we asked for. Ask again from where
            // we are, and count it: a gap the client cannot close is worth
            // showing, not smoothing over.
            setTruncated((n) => n + 1);
            void loadBacklog(cursorRef.current);
            return;
          case "error":
            setStatus("offline");
            return;
        }
        // A live row is the bare SnoopEntry, and its own `kind` is what it
        // carried (`text`/`advert`/`frame`), so a row is recognised by carrying
        // the ring's cursor and an airframe — not by a control kind we hope no
        // frame ever takes.
        if (typeof frame.seq === "number" && typeof frame.protocol === "string") {
          push([frame as unknown as SnoopEntry]);
        }
      };
      sock.onclose = () => {
        if (closed) return;
        setStatus("offline");
        timer = window.setTimeout(connect, 2500);
      };
      sock.onerror = () => sock.close();
    };

    void connect();
    return () => {
      closed = true;
      if (timer) window.clearTimeout(timer);
      ws?.close();
    };
  }, [credential, filters, push, loadBacklog]);

  const setLimit = useCallback((n: number) => {
    localStorage.setItem(LIMIT_KEY, String(n));
    setLimitState(n);
  }, []);

  const setFilters = useCallback((f: Partial<SnoopFilters>) => {
    setFiltersState((prev) => ({ ...prev, ...f }));
  }, []);

  const clear = useCallback(() => {
    cursorRef.current = 0;
    setEntries([]);
    setCursor(0);
    setTrimmed(0);
  }, []);

  const refresh = useCallback(async () => {
    // Re-read from the last cursor we hold: the same contiguity rule, and the
    // only way a filtered list picks up rows that arrived while the socket was
    // down without assuming nothing did.
    await loadBacklog(cursorRef.current);
  }, [loadBacklog]);

  // Trimming is a function of the limit alone: lowering it drops old rows at
  // once instead of waiting for the next frame to arrive.
  useEffect(() => {
    if (limit === 0) return;
    setEntries((prev) => {
      if (prev.length <= limit) return prev;
      const over = prev.length - limit;
      setTrimmed((t) => t + over);
      return prev.slice(over);
    });
  }, [limit]);

  return {
    status,
    entries,
    cursor,
    trimmed,
    lagged,
    truncated,
    limit,
    setLimit,
    filters,
    setFilters,
    capacity: meta.capacity,
    retained: meta.retained,
    heard: meta.heard,
    clear,
    refresh,
  };
}
