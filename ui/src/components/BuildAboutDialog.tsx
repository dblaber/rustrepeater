import { useEffect, useRef } from "react";
import { X } from "lucide-react";
import type { BuildInfo } from "../api";
import { buildLine, utcDateTime } from "../format";
import "../styles/packet.css";
import "../styles/build-about.css";

/**
 * The clickable build line and its technical-details dialog.
 *
 * The compact line stays short; this is where a support conversation gets the
 * full commit hashes, the rustmesh version and source, and the build's own
 * time. Every fact comes from the daemon's build stamp — the browser does not
 * invent a date or lengthen a hash it was never given.
 */
export function BuildVersionButton({
  build,
  onOpen,
}: {
  build: BuildInfo | null;
  onOpen: () => void;
}) {
  if (!build) return null;
  return (
    <button
      type="button"
      className="version build-version"
      title="About this build"
      aria-haspopup="dialog"
      onClick={onOpen}
    >
      {buildLine(build)}
    </button>
  );
}

interface Props {
  open: boolean;
  build: BuildInfo | null;
  onClose: () => void;
}

/**
 * One modal, one convention: Escape and the scrim close, Tab is trapped inside
 * the card, the document behind stops scrolling, and focus lands on the close
 * button — the same contract as the packet viewer and identity dialogs.
 */
export function BuildAboutDialog({ open, build, onClose }: Props) {
  const closeRef = useRef<HTMLButtonElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const closeCb = useRef(onClose);

  useEffect(() => {
    closeCb.current = onClose;
  });

  useEffect(() => {
    if (!open) return;
    const FOCUSABLE =
      'button:not([disabled]), summary, a[href], [tabindex]:not([tabindex="-1"])';
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        closeCb.current();
        return;
      }
      if (event.key !== "Tab") return;
      const card = cardRef.current;
      if (!card) return;
      const focusable = card.querySelectorAll<HTMLElement>(FOCUSABLE);
      if (focusable.length === 0) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement;
      if (event.shiftKey) {
        if (active === first || !card.contains(active)) {
          event.preventDefault();
          last.focus();
        }
      } else if (active === last || !card.contains(active)) {
        event.preventDefault();
        first.focus();
      }
    };
    const previous = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    window.addEventListener("keydown", onKey);
    closeRef.current?.focus();
    return () => {
      document.body.style.overflow = previous;
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  if (!open || !build) return null;

  const built = utcDateTime(build.built_epoch) ?? "not recorded";
  const daemonCommit = build.commit_full ?? build.commit ?? "not recorded";
  const libs = build.libs;
  const libSource = !libs
    ? "No library stamp was recorded by this build."
    : libs.source === "workspace"
      ? "Built from this repository's path dependencies."
      : libs.source === "git"
        ? "Published rustmesh tree pinned by Cargo.lock."
        : libs.source === "registry"
          ? "Published crates.io package."
          : "Stamp recorded by this build.";
  const libVersion = libs?.version ?? libs?.tag ?? "unknown";
  const libTag = libs?.tag ?? "none";
  const libCommit = libs?.commit_full ?? libs?.commit ?? "not recorded";

  return (
    <div
      className="pv-gate"
      role="dialog"
      aria-modal="true"
      aria-label="About this build"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="pv-card card" ref={cardRef}>
        <header className="pv-head">
          <div>
            <h2>About this build</h2>
            <p className="n">Version, commits and build time for this daemon.</p>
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

        <section className="ba-section">
          <h3 className="section-title">rustrepeater</h3>
          <dl className="pv-facts">
            <Row k="Version" v={build.version ?? "unknown"} />
            <Row k="Release" v={build.tag ?? "not tagged"} />
            <Row k="Commit" v={daemonCommit} mono />
            <Row k="Built" v={built} />
          </dl>
        </section>

        <section className="ba-section">
          <h3 className="section-title">rustmesh</h3>
          <p className="ba-source">{libSource}</p>
          <dl className="pv-facts">
            <Row k="Version" v={libVersion} />
            <Row k="Tag" v={libTag} />
            <Row k="Commit" v={libCommit} mono />
          </dl>
        </section>
      </div>
    </div>
  );
}

function Row({ k, v, mono }: { k: string; v: string; mono?: boolean }) {
  return (
    <div className="pv-f">
      <dt className="pv-k">{k}</dt>
      <dd className={mono ? "pv-v mono" : "pv-v"}>{v}</dd>
    </div>
  );
}
