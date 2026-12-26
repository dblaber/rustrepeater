import { useCallback, useEffect, useRef, useState } from "react";
import {
  getSpectrum,
  startSpectrum,
  tryExperimentalSpectrum,
  stopSpectrum,
  spectrumWsUrl,
  type SpectrumSweep,
  type SpectrumView,
} from "../api";
import { useAuth } from "../context/AuthContext";
import type { ConnStatus } from "./useEvents";

export interface SpectrumApi {
  view: SpectrumView | null;
  status: ConnStatus;
  error: string | null;
  /** A mode switch is parked, not instantaneous: the old process answers until exec. */
  pending: "start" | "stop" | "experimental" | null;
  /** Client-side waterfall rows; partial rows update in place and are not daemon history. */
  partialSweeps: SpectrumSweep[];
  refresh: () => Promise<void>;
  start: () => Promise<void>;
  tryExperimental: () => Promise<void>;
  stop: () => Promise<void>;
}

/** Merge a REST page with rows already received live. Sequence numbers, not
 * array positions, are the identity: a slow response can never erase a newer
 * sweep or duplicate one. */
function mergeSweeps(
  previous: SpectrumSweep[] | undefined,
  incoming: SpectrumSweep[],
  capacity: number,
): SpectrumSweep[] {
  const bySeq = new Map<number, SpectrumSweep>();
  for (const row of [...(previous ?? []), ...incoming]) bySeq.set(row.seq, row);
  return [...bySeq.values()]
    .sort((a, b) => a.seq - b.seq)
    .slice(-Math.max(16, capacity));
}

const PARTIAL_WATERFALL_CAP = 32;

function upsertPartial(
  rows: SpectrumSweep[],
  row: SpectrumSweep,
): SpectrumSweep[] {
  return [
    ...rows.filter((sweep) =>
      sweep.sweep_id !== row.sweep_id || sweep.method !== row.method
    ),
    row,
  ].slice(-PARTIAL_WATERFALL_CAP);
}

function removeCompletedPartials(
  rows: SpectrumSweep[],
  completed: SpectrumSweep[],
): SpectrumSweep[] {
  return rows.filter((row) => !completed.some((sweep) =>
    !sweep.partial
    && sweep.sweep_id === row.sweep_id
    && sweep.method === row.method
  ));
}

function blankSpectrumView(capacity: number, instance: number): SpectrumView {
  return {
    instance,
    active: false,
    mode: "spectrum",
    plan: {
      freqs: [], band: null, step_khz: 250, bw_khz: 250, sf: 7, sync_word: 0x1424, samples: 4,
      dwell_ms: 100, settle_ms: 60, method: "rssi", history: capacity,
      experimental_samples: 2048,
    },
    current: null,
    cursor: 0, retained: 0, capacity, truncated: false, note: "",
    sweeps: [],
  };
}

/** Keep the newest current snapshot when a REST page and a live event race. */
function mergeCurrent(
  previous: SpectrumSweep | null | undefined,
  incoming: SpectrumSweep | null | undefined,
  completed: SpectrumSweep[],
): SpectrumSweep | null {
  if (incoming) {
    if (!previous || incoming.ts_ms >= previous.ts_ms) return incoming;
    return previous;
  }
  if (previous && completed.some((sweep) =>
    !sweep.partial
    && sweep.sweep_id === previous.sweep_id
    && sweep.method === previous.method
    && sweep.ts_ms >= previous.ts_ms
  )) return null;
  return previous ?? null;
}

/**
 * The Live analyzer. REST supplies the initial plan/history/current snapshot;
 * the websocket supplies completed sweeps and partial progress. A lag or
 * truncated frame causes a cursor read, and every response carries a generation
 * so an old request cannot overwrite a newer one.
 */
export function useSpectrum(): SpectrumApi {
  const credential = useAuth().version();
  const [view, setView] = useState<SpectrumView | null>(null);
  const [status, setStatus] = useState<ConnStatus>("connecting");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState<"start" | "stop" | "experimental" | null>(null);
  const [partialSweeps, setPartialSweeps] = useState<SpectrumSweep[]>([]);
  const viewRef = useRef<SpectrumView | null>(null);
  const partialRef = useRef<SpectrumSweep[]>([]);
  const cursorRef = useRef(0);
  const instanceRef = useRef<number | null>(null);
  const refreshRef = useRef<() => Promise<void>>(async () => {});
  const pendingTimer = useRef<number | null>(null);

  const clearPendingTimer = useCallback(() => {
    if (pendingTimer.current !== null) {
      window.clearTimeout(pendingTimer.current);
      pendingTimer.current = null;
    }
  }, []);

  const armPending = useCallback((kind: "start" | "stop" | "experimental") => {
    clearPendingTimer();
    setPending(kind);
    pendingTimer.current = window.setTimeout(() => {
      pendingTimer.current = null;
      setPending(null);
      setError(
        kind === "start"
          ? "The analyzer did not report a mode change; check the daemon and try again."
          : kind === "experimental"
            ? "The experimental analyzer did not report a mode change; check the daemon and try again."
            : "The analyzer did not report that it stopped; check the daemon before trying again.",
      );
    }, 30_000);
  }, [clearPendingTimer]);

  const finishPending = useCallback(() => {
    clearPendingTimer();
    setPending(null);
  }, [clearPendingTimer]);

  const publish = useCallback((next: SpectrumView) => {
    viewRef.current = next;
    cursorRef.current = Math.max(cursorRef.current, next.cursor);
    setView(next);
  }, []);

  const publishPartials = useCallback((rows: SpectrumSweep[]) => {
    partialRef.current = rows;
    setPartialSweeps(rows);
  }, []);

  useEffect(() => {
    if ((pending === "start" || pending === "experimental") && view?.active && view.mode === "spectrum") finishPending();
    if (pending === "stop" && view && !view.active) finishPending();
  }, [pending, view?.active, view?.mode, finishPending]);

  useEffect(() => {
    let closed = false;
    let socket: WebSocket | null = null;
    let timer: number | undefined;
    let generation = 0;
    cursorRef.current = 0;
    instanceRef.current = null;
    viewRef.current = null;
    partialRef.current = [];
    setPartialSweeps([]);
    setView(null);
    setError(null);
    setPending(null);
    setStatus("connecting");

    const noteInstance = (instance: number) => {
      if (instanceRef.current !== null && instanceRef.current !== instance) {
        // Invalidate an in-flight REST page from the previous analyzer process.
        generation += 1;
        // A same-PID exec starts a new spectrum ring and restarts seq at 1.
        // Keeping the old rows/cursor would hide every new sweep.
        viewRef.current = null;
        partialRef.current = [];
        setPartialSweeps([]);
        cursorRef.current = 0;
        setView(null);
      }
      instanceRef.current = instance;
    };

    const applyPage = (page: SpectrumView) => {
      if (closed) return;
      if (instanceRef.current !== null && page.instance < instanceRef.current) return;
      noteInstance(page.instance);
      const previous = viewRef.current;
      const retainedPartials = removeCompletedPartials(partialRef.current, page.sweeps);
      publishPartials(page.current?.partial
        ? upsertPartial(retainedPartials, page.current)
        : retainedPartials);
      const next: SpectrumView = {
        ...page,
        current: mergeCurrent(previous?.current, page.current, page.sweeps),
        sweeps: mergeSweeps(previous?.sweeps, page.sweeps, page.capacity),
        cursor: Math.max(page.cursor, previous?.cursor ?? 0),
      };
      publish(next);
      if (page.truncated) setError("The daemon evicted part of the requested history; showing the retained sweeps.");
      else setError(null);
    };

    const load = async (since?: number) => {
      const id = ++generation;
      try {
        const page = await getSpectrum(since, 256);
        if (closed || id !== generation) return;
        const previousInstance = instanceRef.current;
        if (previousInstance !== null && page.instance !== previousInstance) {
          // A mode exec starts a new ring. Do not open the websocket with the
          // old cursor: fetch a fresh newest page first, then reconnect.
          noteInstance(page.instance);
          if (!closed) void load();
          return;
        }
        applyPage(page);
        setStatus("live");
      } catch (e) {
        if (!closed && id === generation) {
          setError((e as Error).message);
          setStatus("offline");
        }
      }
    };

    const push = (rows: SpectrumSweep[]) => {
      if (closed || rows.length === 0) return;
      const previous = viewRef.current;
      const capacity = previous?.capacity ?? 256;
      const fresh = rows.filter((row) => !row.partial && row.seq > cursorRef.current);
      if (fresh.length === 0) return;
      const remainingPartials = removeCompletedPartials(partialRef.current, fresh);
      if (remainingPartials.length !== partialRef.current.length) {
        publishPartials(remainingPartials);
      }
      cursorRef.current = Math.max(cursorRef.current, ...fresh.map((row) => row.seq));
      const current = previous?.current && fresh.some((row) =>
        row.sweep_id === previous.current?.sweep_id && row.method === previous.current?.method
      ) ? null : previous?.current ?? null;
      const next: SpectrumView = {
        ...(previous ?? blankSpectrumView(capacity, instanceRef.current ?? 0)),
        current,
        sweeps: mergeSweeps(previous?.sweeps, fresh, capacity),
        cursor: cursorRef.current,
        retained: Math.min(capacity, (previous?.retained ?? 0) + fresh.length),
      };
      publish(next);
      setStatus("live");
    };

    const applyPartial = (row: SpectrumSweep) => {
      if (closed || !row.partial) return;
      const previous = viewRef.current;
      const current = previous?.current;
      if (current && current.sweep_id === row.sweep_id && current.method === row.method
        && current.ts_ms > row.ts_ms) return;
      publishPartials(upsertPartial(partialRef.current, row));
      const next: SpectrumView = {
        ...(previous ?? blankSpectrumView(viewRef.current?.capacity ?? 256, instanceRef.current ?? 0)),
        current: row,
      };
      publish(next);
      setStatus("live");
    };

    const connect = async () => {
      if (closed) return;
      // Fill any gap before opening the socket. The socket's own backlog is
      // deduplicated by the same cursor.
      // With no cursor yet, ask for the newest page rather than `since=0`:
      // that is not a claim to have every historical sweep and does not
      // manufacture an eviction warning on a healthy, wrapped ring.
      await load(cursorRef.current > 0 ? cursorRef.current : undefined);
      if (closed) return;
      setStatus("connecting");
      const sock = new WebSocket(spectrumWsUrl(cursorRef.current, 256));
      socket = sock;
      sock.onopen = () => setStatus("live");
      sock.onmessage = (message) => {
        let frame: Record<string, unknown>;
        try {
          frame = JSON.parse(message.data) as Record<string, unknown>;
        } catch {
          return;
        }
        switch (frame.kind) {
          case "hello": {
            const instance = Number(frame.instance ?? 0);
            if (instance > 0) noteInstance(instance);
            const previous = viewRef.current;
            const helloCurrent = frame.current === undefined
              ? previous?.current
              : frame.current as SpectrumSweep | null;
            if (helloCurrent?.partial) {
              publishPartials(upsertPartial(partialRef.current, helloCurrent));
            }
            if (previous) {
              publish({
                ...previous,
                plan: (frame.plan as SpectrumView["plan"]) ?? previous.plan,
                current: helloCurrent ?? null,
                capacity: Number(frame.capacity ?? previous.capacity),
                retained: Number(frame.retained ?? previous.retained),
              });
            } else {
              // The handshake can be the first thing a new process sends after
              // an exec. Fetch its plan/history instead of painting the old one.
              void load();
            }
            setStatus("live");
            return;
          }
          case "partial":
            if (frame.event && typeof frame.event === "object") {
              applyPartial(frame.event as SpectrumSweep);
            }
            return;
          case "backlog":
            push((Array.isArray(frame.events) ? frame.events : []) as SpectrumSweep[]);
            return;
          case "lag":
          case "truncated":
            void load(cursorRef.current > 0 ? cursorRef.current : undefined);
            return;
          case "error":
            setStatus("offline");
            setError(String(frame.error ?? "Spectrum stream unavailable"));
            return;
        }
        if (typeof frame.seq === "number" && typeof frame.method === "string") {
          push([frame as unknown as SpectrumSweep]);
        }
      };
      sock.onclose = () => {
        if (closed) return;
        setStatus("offline");
        timer = window.setTimeout(() => void connect(), 2500);
      };
      sock.onerror = () => sock.close();
    };

    refreshRef.current = () => load(cursorRef.current > 0 ? cursorRef.current : undefined);
    void connect();
    return () => {
      closed = true;
      generation += 1;
      clearPendingTimer();
      if (timer) window.clearTimeout(timer);
      socket?.close();
    };
  }, [credential, publish, publishPartials, clearPendingTimer]);

  const start = useCallback(async () => {
    armPending("start");
    try {
      await startSpectrum();
      setError(null);
      await refreshRef.current();
    } catch (e) {
      clearPendingTimer();
      setPending(null);
      setError((e as Error).message);
    }
  }, [armPending, clearPendingTimer]);

  const tryExperimental = useCallback(async () => {
    armPending("experimental");
    try {
      await tryExperimentalSpectrum();
      setError(null);
      await refreshRef.current();
    } catch (e) {
      clearPendingTimer();
      setPending(null);
      setError((e as Error).message);
    }
  }, [armPending, clearPendingTimer]);

  const stop = useCallback(async () => {
    armPending("stop");
    try {
      await stopSpectrum();
      setError(null);
      await refreshRef.current();
    } catch (e) {
      clearPendingTimer();
      setPending(null);
      setError((e as Error).message);
    }
  }, [armPending, clearPendingTimer]);

  return {
    view,
    status,
    error,
    pending,
    partialSweeps,
    refresh: () => refreshRef.current(),
    start,
    tryExperimental,
    stop,
  };
}
