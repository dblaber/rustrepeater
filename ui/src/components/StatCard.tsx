import type { ReactNode } from "react";

export function StatCard({
  k,
  v,
  n,
  tone,
  icon,
  onClick,
  ariaLabel,
}: {
  k: string;
  v: ReactNode;
  n?: ReactNode;
  tone?: "amber" | "teal" | "red" | "blue" | "violet";
  icon?: ReactNode;
  onClick?: () => void;
  ariaLabel?: string;
}) {
  const content = (
    <>
      <span className="k">{icon}<span>{k}</span></span>
      <span className={`v${tone ? ` ${tone}` : ""}`}>{v}</span>
      {n !== undefined ? <span className="n">{n}</span> : null}
    </>
  );
  if (onClick) {
    return (
      <button
        type="button"
        className="stat stat-button"
        onClick={onClick}
        aria-label={ariaLabel}
      >
        {content}
      </button>
    );
  }
  return <div className="stat">{content}</div>;
}
