import { useState } from "react";
import { Send, Power, AlertTriangle, CheckCircle2, Radio } from "lucide-react";
import { get, post, ApiError, type Status } from "../api";
import { usePoll } from "../hooks/usePoll";
import { useToken } from "../context/TokenContext";

type Protocol = "meshtastic" | "meshcore";

export function TxPage() {
  const { token } = useToken();
  const [protocol, setProtocol] = useState<Protocol>("meshtastic");
  const [text, setText] = useState("");
  const [state, setState] = useState<{ kind: "idle" | "sending" | "ok" | "err"; msg?: string }>({ kind: "idle" });
  const [shutdownArmed, setShutdownArmed] = useState(false);
  const [shutdownState, setShutdownState] = useState<"idle" | "sending" | "ok" | "err">("idle");

  const { data: status } = usePoll<Status>(() => get<Status>("/api/status", token), 5000, [token]);
  const monitor = status?.monitor === true;

  const send = async () => {
    const t = text.trim();
    if (!t) return;
    setState({ kind: "sending" });
    try {
      await post("/api/send", { text: t, protocol }, token);
      setState({ kind: "ok", msg: `Queued on the ${protocol === "meshtastic" ? "Meshtastic" : "MeshCore"} air — the console shows the result.` });
      setText("");
    } catch (e) {
      const msg = e instanceof ApiError ? e.message : (e as Error).message;
      setState({ kind: "err", msg });
    }
  };

  const shutdown = async () => {
    setShutdownState("sending");
    try {
      await post("/api/shutdown", null, token);
      setShutdownState("ok");
    } catch {
      setShutdownState("err");
      setShutdownArmed(false);
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Transmit</h1>
          <div className="sub">Park a one-shot on the egress queue — the scan loop transmits it between dwells.</div>
        </div>
      </div>

      <div className="two-col">
        <div className="card pad">
          <h2 style={{ fontSize: 13, letterSpacing: "0.12em", textTransform: "uppercase", color: "var(--muted)", margin: "0 0 12px", fontWeight: 700 }}>Send a message</h2>
          <label className="field">
            Airframe
            <select className="input" value={protocol} onChange={(e) => setProtocol(e.target.value as Protocol)}>
              <option value="meshtastic">Meshtastic (LongFast)</option>
              <option value="meshcore">MeshCore (standard preset)</option>
            </select>
          </label>
          <label className="field" style={{ marginTop: 12 }}>
            Text
            <textarea
              className="textarea"
              style={{ minHeight: 90 }}
              placeholder="Message to put on the air…"
              value={text}
              onChange={(e) => setText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void send();
              }}
              maxLength={200}
            />
          </label>

          {state.kind === "ok" ? (
            <div className="notice ok" style={{ marginTop: 12 }}>
              <CheckCircle2 size={16} />
              <span>{state.msg}</span>
            </div>
          ) : null}
          {state.kind === "err" ? (
            <div className="notice err" style={{ marginTop: 12 }}>
              <AlertTriangle size={16} />
              <span>{state.msg}</span>
            </div>
          ) : null}
          {monitor ? (
            <div className="notice warn" style={{ marginTop: 12 }}>
              <Radio size={16} />
              <span>This is a <b>monitor run</b> (RX only) — TX is disabled and the server refuses it with <code>409</code>.</span>
            </div>
          ) : null}

          <div style={{ marginTop: 14 }}>
            <button type="button" className="btn primary" disabled={!text.trim() || state.kind === "sending" || monitor} onClick={() => void send()}>
              <Send size={15} />
              {state.kind === "sending" ? "Queuing…" : "Transmit"}
            </button>
            <span className="hist-label" style={{ marginLeft: 12 }}>⌘/Ctrl + Enter to send</span>
          </div>
        </div>

        <div className="card pad" style={{ borderColor: "rgba(255,107,107,0.28)" }}>
          <h2 style={{ fontSize: 13, letterSpacing: "0.12em", textTransform: "uppercase", color: "#f0b5b5", margin: "0 0 12px", fontWeight: 700 }}>Shutdown</h2>
          <p className="n" style={{ marginTop: 0 }}>
            Stops the scan loop cooperatively — the final state flush still happens, then the daemon exits and this page goes offline.
          </p>
          {shutdownState === "ok" ? (
            <div className="notice ok"><CheckCircle2 size={16} /><span>Shutdown requested — the run is ending.</span></div>
          ) : shutdownState === "sending" ? (
            <div className="notice">Awaiting the daemon…</div>
          ) : shutdownState === "err" ? (
            <div className="notice err"><AlertTriangle size={16} /><span>Shutdown was refused or the daemon is unreachable.</span></div>
          ) : !shutdownArmed ? (
            <button type="button" className="btn danger" onClick={() => setShutdownArmed(true)}>
              <Power size={15} />
              Shut down the daemon
            </button>
          ) : (
            <div style={{ display: "flex", gap: 10, alignItems: "center" }}>
              <button type="button" className="btn danger" onClick={() => void shutdown()}>
                <Power size={15} />
                Confirm shutdown
              </button>
              <button type="button" className="btn ghost" onClick={() => setShutdownArmed(false)}>
                Cancel
              </button>
            </div>
          )}
        </div>
      </div>
    </>
  );
}
