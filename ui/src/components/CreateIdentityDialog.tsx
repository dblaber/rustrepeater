import { useEffect, useRef, useState } from "react";
import { KeyRound, X } from "lucide-react";
import {
  ApiError,
  postIdentityWrite,
  type IdentityEntityWrite,
  type IdentityEntityWriteResult,
} from "../api";
import {
  ADVERT_NAME_MAX,
  LONG_NAME_MAX,
  SHORT_NAME_MAX,
  advertNameProblem,
  mtGenerateNameProblem,
} from "../identityNames";
import "../styles/create-identity.css";

/** The two key-bearing identity kinds this dialog can generate. */
export type IdentityKind = "nodeinfo" | "mc_advertise";

export interface CreateIdentityDialogProps {
  /** The airframe this dialog creates for. A slot opens it locked to its own
   * protocol — the identity a slot carries must ride the slot's airframe —
   * while /identities leaves the choice open. */
  lockedKind?: IdentityKind;
  /** The write's answer, once. The dialog has already closed itself; the parent
   * owns the outcome (the shared confirmation box) and, on a slot, the wait for
   * the daemon's own reload before it assigns the new row. */
  onCreated: (res: IdentityEntityWriteResult) => void;
  onClose: () => void;
}

/**
 * The one create-identity form, opened from a slot's picker and from
 * /identities: pick the mesh protocol, give it a name, and the daemon makes or
 * adopts the key and writes the row on (`POST /api/config/identities`,
 * `action: "generate"`).
 *
 * The dialog owns the form and the POST, and a refusal stays here verbatim —
 * the daemon's sentence names the key or the name it refused, and the operator
 * is still looking at the field that caused it. On success it reports the whole
 * answer upward and gets out of the way: the write is a config write, so the
 * confirmation is the parent page's shared box, and a slot must wait for the
 * daemon's reload before the new row exists in its picker.
 *
 * Modal conventions follow `PacketViewerDialog`: Escape and the scrim close,
 * Tab is trapped inside the card, the document behind stops scrolling, and
 * focus lands on the close button.
 */
export function CreateIdentityDialog({
  lockedKind,
  onCreated,
  onClose,
}: CreateIdentityDialogProps) {
  const [kind, setKind] = useState<IdentityKind>(lockedKind ?? "nodeinfo");
  const [name, setName] = useState("");
  const [longName, setLongName] = useState("");
  const [shortName, setShortName] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);

  const isMc = kind === "mc_advertise";
  // MeshCore drops a nameless advert, so an empty field is a blocker here; a
  // Meshtastic name is optional — the daemon falls back to `[device] name`
  // and its first four bytes, so an empty field is the default, not a problem.
  const nameProblem = isMc ? advertNameProblem(name) : mtGenerateNameProblem(longName, shortName);

  // The latest `onClose` rides a ref, because both call sites pass an inline
  // arrow and /identities re-renders on every 5 s poll: keyed on the prop,
  // this effect would re-run on each parent re-render, and its `focus()` would
  // steal the field the operator is typing in every few seconds.
  const closeCb = useRef(onClose);
  useEffect(() => {
    closeCb.current = onClose;
  });

  // Escape closes, Tab is trapped inside the dialog, and the document behind a
  // modal stops scrolling. Focus first lands on the close button, the one
  // control a reader of a dialog modal can reach without having seen it.
  // This runs once, on mount — never again while the dialog is open.
  useEffect(() => {
    const FOCUSABLE =
      'button:not([disabled]), summary, a[href], [tabindex]:not([tabindex="-1"])';
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        closeCb.current();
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
  }, []);

  const generate = () => {
    setErr(null);
    setBusy(true);
    void (async () => {
      try {
        const body: IdentityEntityWrite = { action: "generate", kind };
        if (isMc) {
          body.name = name.trim();
        } else {
          if (longName.trim()) body.long_name = longName.trim();
          if (shortName.trim()) body.short_name = shortName.trim();
        }
        const res = await postIdentityWrite(body);
        onCreated(res);
      } catch (e) {
        // The daemon's refusal is the answer, not padding: it names the key it
        // refused or the name the air would rewrite.
        setErr(e instanceof ApiError ? e.message : (e as Error).message);
      } finally {
        setBusy(false);
      }
    })();
  };

  return (
    <div
      className="cid-gate"
      role="dialog"
      aria-modal="true"
      aria-label="Create an identity"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="cid-card card" ref={cardRef}>
        <header className="cid-head">
          <div>
            <h2>Create an identity</h2>
            <p className="n">
              {isMc
                ? "The name peers see on this radio's adverts."
                : "The names peers see in Meshtastic nodeinfo broadcasts; the key determines the node number used for relay attribution."}
            </p>
          </div>
          <button
            ref={closeRef}
            type="button"
            className="btn icon-only"
            onClick={onClose}
            aria-label="Close"
          >
            <X size={16} />
          </button>
        </header>

        <div className="cid-fields">
          {lockedKind ? null : (
            <label className="field">
              Mesh protocol
              <select
                className="input"
                value={kind}
                disabled={busy}
                onChange={(e) => {
                  setKind(e.target.value as IdentityKind);
                  setErr(null);
                }}
              >
                <option value="nodeinfo">Meshtastic nodeinfo</option>
                <option value="mc_advertise">MeshCore advert</option>
              </select>
            </label>
          )}
          {isMc ? (
            <label className="field">
              Name
              <input
                className="input mono"
                type="text"
                autoComplete="off"
                spellCheck={false}
                maxLength={ADVERT_NAME_MAX * 4}
                placeholder="the name peers see in adverts"
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
            </label>
          ) : (
            <>
              <label className="field">
                Long name
                <input
                  className="input mono"
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  maxLength={LONG_NAME_MAX * 4}
                  placeholder="defaults to [device] name"
                  value={longName}
                  onChange={(e) => setLongName(e.target.value)}
                />
              </label>
              <label className="field">
                Short name
                <input
                  className="input mono"
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  maxLength={SHORT_NAME_MAX * 4}
                  placeholder="first four bytes of the long name (up to 4 bytes)"
                  value={shortName}
                  onChange={(e) => setShortName(e.target.value)}
                />
              </label>
            </>
          )}
        </div>

        {nameProblem ? <p className="muted-note">{nameProblem}.</p> : null}
        {err ? (
          <div className="notice err" role="alert">
            <span>{err}</span>
          </div>
        ) : null}

        <div className="cid-actions">
          <button
            type="button"
            className="btn primary sm"
            disabled={busy || !!nameProblem}
            onClick={generate}
          >
            <KeyRound size={13} /> {busy ? "Generating…" : "Generate identity"}
          </button>
        </div>
      </div>
    </div>
  );
}