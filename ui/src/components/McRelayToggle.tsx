import { useState } from "react";
import { RefreshCw, Power } from "lucide-react";
import { ApiError, postMcRelay } from "../api";
import { writeOutcome, WriteOutcome, type WriteOutcomeProps } from "./WriteOutcome";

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
 * `POST /api/config/mc_relay`. A write that moved the file also parks the
 * daemon's own reload, so the switch is on the air a moment later with no second
 * click; the answer's `restarting` is that wait, and the badge beside the button
 * keeps saying what the **file** says until the run has loaded it. A refusal (a
 * file with no resolvable `path_hash`, a config that stopped parsing) is shown
 * verbatim — the daemon's sentence, not a rewrite.
 */
export function McRelayToggle({ armed, file, hasFile, detail, onWritten }: Props) {
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<WriteOutcomeProps | null>(null);

  if (!hasFile) {
    return (
      <div className="mc-relay">
        <span className="badge dim">no file</span>
        <span className="mc-relay-detail">
          no config file to write — relay follows the startup config
        </span>
      </div>
    );
  }

  const write = async () => {
    setBusy(true);
    setOutcome(null);
    try {
      const res = await postMcRelay({ enabled: !file });
      // The shared confirmation: `Config updated` / `No changes`, the wait when
      // this write reloaded the run, and a `Restart daemon` button for the cases
      // that did not (a staged write, or a `[[radios]]` fabric).
      setOutcome(writeOutcome(res, onWritten));
      onWritten();
    } catch (e) {
      setOutcome({
        kind: "err",
        title: "Refused",
        line: e instanceof ApiError ? e.message : (e as Error).message,
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="mc-relay">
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
      {outcome ? <WriteOutcome {...outcome} /> : null}
    </div>
  );
}
