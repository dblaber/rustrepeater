import { useState } from "react";
import { RefreshCw, Power } from "lucide-react";
import { ApiError, postMcRelay } from "../api";

interface Props {
  /** What the running scan loop armed with. */
  armed: boolean;
  /** What the file on disk says — the value `POST /api/config/mc_relay` writes. */
  file: boolean;
  /** Whether there is a config file to write at all. */
  hasFile: boolean;
  /** The derived detail the row used to print (same slot, path, scopes). */
  detail: string;
  onWritten: () => void;
}

/**
 * The MeshCore relay switch. One boolean, written through
 * `POST /api/config/mc_relay`; the write answers `restart_required`, so the badge
 * says what the file says and, when it disagrees with the run, that a restart is
 * what arms it. A refusal (a file with no resolvable `path_hash`, a config that
 * stopped parsing) is shown verbatim — the daemon's sentence, not a rewrite.
 */
export function McRelayToggle({ armed, file, hasFile, detail, onWritten }: Props) {
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<{
    kind: "ok" | "err";
    text: string;
    warnings?: string[];
  } | null>(null);

  if (!hasFile) {
    return (
      <span className="mc-relay">
        <span className="badge dim">no file</span>
        <span className="mc-relay-detail">
          no config file to write — relay follows the startup config
        </span>
      </span>
    );
  }

  const write = async () => {
    setBusy(true);
    setOutcome(null);
    try {
      const res = await postMcRelay({ enabled: !file });
      setOutcome({
        kind: "ok",
        text: res.changed
          ? res.restart_required
            ? "written — restart to arm"
            : "written"
          : "the file already said this",
        warnings: res.warnings,
      });
      onWritten();
    } catch (e) {
      setOutcome({
        kind: "err",
        text: e instanceof ApiError ? e.message : (e as Error).message,
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <span className="mc-relay">
      <span className="mc-relay-line">
        <span className={`badge ${file ? "ok" : "dim"}`}>{file ? "on" : "off"}</span>
        <button
          type="button"
          className="btn sm"
          aria-pressed={file}
          aria-label={file ? "Turn MeshCore relay off" : "Turn MeshCore relay on"}
          disabled={busy}
          onClick={() => void write()}
        >
          {busy ? <RefreshCw size={13} className="spin" /> : <Power size={13} />}
          {file ? "Turn off" : "Turn on"}
        </button>
        {file !== armed ? (
          <span className="badge warn" title="the file and the running loop disagree until restart">
            restart to arm
          </span>
        ) : null}
      </span>
      <span className="mc-relay-detail mono">{detail}</span>
      {outcome ? (
        <span className={`mc-relay-note ${outcome.kind}`}>
          {outcome.text}
          {outcome.warnings?.map((w, i) => (
            <span key={i} className="mc-relay-warn">
              {" "}
              · {w}
            </span>
          ))}
        </span>
      ) : null}
    </span>
  );
}
