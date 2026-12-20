import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { get, wsUrl, type LibsView, type LogEvent, type PacketsPage } from "../api";
import { useAuth } from "../context/AuthContext";

export type ConnStatus = "connecting" | "live" | "offline";

export interface Hello {
  version?: string;
  /** The build facts `/api/status` answers, on the handshake too: a client
   * that stays connected across a daemon restart reads the new build from
   * the new hello. Absent on a daemon older than the field. */
  commit?: string | null;
  tag?: string | null;
  /** The published rustmesh tree this daemon links; absent on a daemon older
   * than the field, null in a dev workspace. */
  libs?: LibsView | null;
  radio?: string;
  mode?: string;
  filter?: string[];
}

interface EventsApi {
  status: ConnStatus;
  hello: Hello | null;
  /** Oldest-first, capped at EVENT_CAP. Deduplicated by seq. */
  events: LogEvent[];
  /**
   * Everything at or below this seq was already in the daemon's log when this
   * page started listening (0 = nothing has been classed as history yet).
   *
   * The buffer is deliberately a *retained* log: it seeds from REST, the WS
   * `hello` hands out a backlog, and `[state] file` puts the previous run's tail
   * back into the ring — so a page opened half an hour later can be handed a
   * thousand frames that landed half an hour ago. `events` should show them;
   * anything that reads the buffer as **what is happening now** must filter on
   * this. It only ever moves forward, including across a reconnect or resync,
   * because lowering it would turn frames we missed while offline into pulses.
   */
  liveFrom: number;
  /** Highest seq delivered so far (0 = none). */
  cursor: number;
  /** How many times the fan-out overflowed and the client fell behind. */
  lagged: number;
  /** How many times the backlog was truncated by the ring. */
  truncated: number;
  /** Rebuild from the REST cursor (recover from a gap/overflow). */
  resync: () => Promise<void>;
  /** Clear the visible buffer. */
  clear: () => void;
}

const EVENT_CAP = 1000;
const Ctx = createContext<EventsApi | null>(null);

export function EventsProvider({ children }: { children: ReactNode }) {
  const auth = useAuth();
  // The seed and the handshake are keyed on the credential this browser
  // presents, so signing in restarts this loop instead of leaving it retrying a
  // handshake the daemon keeps refusing. `version()` is that fact as a number:
  // the password itself must never end up in a dependency or a URL built here.
  const credential = auth.version();
  const [status, setStatus] = useState<ConnStatus>("connecting");
  const [hello, setHello] = useState<Hello | null>(null);
  const [events, setEvents] = useState<LogEvent[]>([]);
  const [cursor, setCursor] = useState(0);
  const [lagged, setLagged] = useState(0);
  const [truncated, setTruncated] = useState(0);
  const wsRef = useRef<WebSocket | null>(null);
  const retries = useRef(0);
  const bufferRef = useRef<LogEvent[]>([]);
  const cursorRef = useRef(0);
  const eventsRef = useRef<LogEvent[]>([]);
  const alive = useRef(true);
  const seeded = useRef(false);
  const unauthorized = useRef(false);
  const liveFromRef = useRef(0);
  const [liveFrom, setLiveFrom] = useState(0);

  const merge = useCallback((batch: LogEvent[]) => {
    const bySeq = new Map<number, LogEvent>();
    for (const e of bufferRef.current) bySeq.set(e.seq, e);
    for (const e of batch) bySeq.set(e.seq, e);
    const list = [...bySeq.values()].sort((a, b) => a.seq - b.seq).slice(-EVENT_CAP);
    bufferRef.current = list;
    eventsRef.current = list;
    setEvents(list);
    setCursor(list.length ? list[list.length - 1].seq : 0);
    cursorRef.current = list.length ? list[list.length - 1].seq : 0;
  }, []);

  /**
   * Class a merged batch as history rather than as a frame that just happened.
   *
   * Three sources are history by construction: the REST seed, the WS `backlog`
   * frame, and a `resync` after the fan-out overflowed. All three are *reads of
   * the ring*, not live fan-out, and the ring can be as old as the daemon's last
   * restart. A live push is the other arm of `onmessage`, which never calls this.
   */
  const asHistory = useCallback((batch: LogEvent[]) => {
    let top = liveFromRef.current;
    for (const e of batch) if (e.seq > top) top = e.seq;
    if (top === liveFromRef.current) return;
    liveFromRef.current = top;
    setLiveFrom(top);
  }, []);

  const resync = useCallback(async () => {
    try {
      const page = await get<PacketsPage>(`/api/packets?since=${cursorRef.current}&n=200`);
      if (alive.current && page.events?.length) {
        merge(page.events);
        asHistory(page.events);
      }
      if (alive.current) setStatus("connecting");
    } catch {
      if (alive.current) setStatus("offline");
    }
  }, [credential, merge, asHistory]);

  const connect = useCallback(() => {
    if (!alive.current || unauthorized.current) return;
    setStatus("connecting");
    const since = cursorRef.current;
    const ws = new WebSocket(wsUrl(since, 200));
    wsRef.current = ws;

    ws.onopen = () => {
      retries.current = 0;
      setStatus("connecting");
    };
    ws.onmessage = (msg) => {
      let parsed: Record<string, unknown>;
      try { parsed = JSON.parse(String(msg.data)); } catch { return; }
      const kind = parsed.kind as string | undefined;
      if (kind === "hello") {
        setHello(parsed as Hello);
        setStatus("live");
        return;
      }
      if (kind === "backlog") {
        const batch = Array.isArray(parsed.events) ? (parsed.events as LogEvent[]) : [];
        merge(batch);
        asHistory(batch);
        return;
      }
      if (kind === "lag") {
        setLagged((n) => n + 1);
        void resync();
        return;
      }
      if (kind === "truncated") {
        setTruncated((n) => n + 1);
        void resync();
        return;
      }
      if (kind === "error") {
        setStatus("offline");
        return;
      }
      // An event frame arrives as a bare LogEvent with a seq.
      const ev = parsed as unknown as LogEvent;
      if (typeof ev.seq === "number" && typeof ev.kind === "string") {
        merge([ev]);
        setStatus("live");
      }
    };
    ws.onclose = () => {
      if (!alive.current) return;
      wsRef.current = null;
      setHello(null);
      const delay = Math.min(2000 * 2 ** retries.current, 20000);
      retries.current += 1;
      setStatus("offline");
      window.setTimeout(() => { if (alive.current) connect(); }, delay);
    };
    ws.onerror = () => {
      setStatus("offline");
    };
  }, [credential, merge, resync, asHistory]);

  // A refusal anywhere (seed, poll, WS) means the credential on the wire is not
  // the one this daemon has. Tear the loop down — the shell renders the gate from
  // the same store flag. The `credential` effect re-runs with the corrected one
  // and re-seeds from scratch.
  useEffect(() => {
    const fire = () => {
      unauthorized.current = true;
      wsRef.current?.close();
      wsRef.current = null;
      setStatus("offline");
    };
    window.addEventListener("rr:unauthorized", fire);
    return () => window.removeEventListener("rr:unauthorized", fire);
  }, []);

  // Seed the buffer from REST first (so a reopening shows recent history), then
  // open the stream with since=<cursor> — the server subscribes before it
  // reads the backlog, so no event is lost or shown twice.
  useEffect(() => {
    unauthorized.current = false;
    seeded.current = false;
    alive.current = true;
    let cancelled = false;
    (async () => {
      if (!unauthorized.current && !seeded.current) {
        seeded.current = true;
        try {
          const page = await get<PacketsPage>("/api/packets?n=100");
          if (!cancelled && page.events?.length) {
            const oldestFirst = [...page.events].reverse();
            merge(oldestFirst);
            asHistory(oldestFirst);
          }
        } catch {
          // A 401 surfaces through the store's refusal and the gate; the WS
          // reconnect loop is the fallback.
        }
      }
      if (!cancelled && !unauthorized.current) connect();
    })();
    return () => {
      cancelled = true;
      alive.current = false;
      wsRef.current?.close();
      wsRef.current = null;
    };
  }, [credential, connect, merge, asHistory]);

  const clear = useCallback(() => {
    bufferRef.current = [];
    eventsRef.current = [];
    setEvents([]);
    // Leave the cursor: the daemon keeps incrementing, so "clear" only means
    // "hide it", never "rewind" — a rewind would duplicate events on reconnect.
  }, []);

  const value = useMemo<EventsApi>(
    () => ({ status, hello, events, liveFrom, cursor, lagged, truncated, resync, clear }),
    [status, hello, events, liveFrom, cursor, lagged, truncated, resync, clear],
  );

  return <Ctx.Provider value={value}>{children}</Ctx.Provider>;
}

export function useEvents(): EventsApi {
  const api = useContext(Ctx);
  if (!api) throw new Error("useEvents must be used inside <EventsProvider>");
  return api;
}
