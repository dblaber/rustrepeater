import { Radar } from "lucide-react";
import type { RunMode } from "../api";
import type { ScanView } from "./ScanViewSwitch";

/** The status shared by Survey and Spectrum in the Scan page head. */
export function ScanStatusBadge({ current, mode }: { current: ScanView; mode?: RunMode }) {
  const known = mode === "run" || mode === "monitor" || mode === "survey" || mode === "spectrum";
  const active = current === "survey" ? mode === "survey" : mode === "spectrum";
  const label = !known
    ? "no answer"
    : active
      ? current === "survey" ? "scanning" : "analyzing"
      : "not scanning";
  return (
    <span className={`badge scan-status-badge ${active ? "teal" : "dim"}`}>
      <Radar size={13} aria-hidden="true" />
      {label}
    </span>
  );
}
