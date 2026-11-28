import type { ReactNode } from "react";

export function StatCard({ k, v, n, tone, icon }: {
  k: string;
  v: ReactNode;
  n?: ReactNode;
  tone?: "amber" | "teal" | "red" | "blue" | "violet";
  icon?: ReactNode;
}) {
  return (
    <div className="stat">
      <span className="k">{icon}<span>{k}</span></span>
      <span className={`v${tone ? ` ${tone}` : ""}`}>{v}</span>
      {n !== undefined ? <span className="n">{n}</span> : null}
    </div>
  );
}
