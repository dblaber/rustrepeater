/**
 * One table for the shell's sections, so the desktop sidebar, the phone tab bar
 * and the More sheet cannot drift about what exists or what it is called.
 *
 * `short` is the tab word and `label` the sidebar/section one: a bottom tab is
 * ~70 px wide, and "Live" is the word that survives a fingertip icon. The
 * three tabs are the surfaces an operator opens while watching the air;
 * everything else is one More tap away.
 */

import {
  ChartNoAxesGantt,
  Fingerprint,
  KeyRound,
  Layers,
  LayoutDashboard,
  MapPin,
  MessagesSquare,
  Radar,
  Send,
  Settings,
  Users,
} from "lucide-react";
import type { Route } from "./router";

/** The icon component type; `typeof` an import keeps it tied to what the table
 *  below is actually given, not to a d.ts we would otherwise guess at. */
export type NavIcon = typeof LayoutDashboard;

export interface NavItem {
  to: Route;
  /** Sidebar and section label. */
  label: string;
  /** The tab-bar word: same section, a name that survives a 70 px target. */
  short: string;
  icon: NavIcon;
}

/** Scan is an experimental feature (operator ask). The marker is spelled once
 *  here: the nav label below and the Scan page's own head both read this
 *  constant, so the words cannot drift between the sidebar, the More sheet
 *  and the page. The word is the marker — no tint or glyph carries it alone. */
export const EXPERIMENTAL = "(Experimental)";

export const NAV: readonly NavItem[] = [
  { to: "/", label: "Overview", short: "Overview", icon: LayoutDashboard },
  { to: "/events", label: "Live", short: "Live", icon: MessagesSquare },
  // The marker rides the `label` only: `short` never renders for Scan,
  // because the tab bar maps `TAB_ROUTES` and Scan is not one of the tabs.
  { to: "/scan", label: `Scan ${EXPERIMENTAL}`, short: "Scan", icon: Radar },
  { to: "/metrics", label: "Metrics", short: "Metrics", icon: ChartNoAxesGantt },
  { to: "/nodes", label: "Nodes", short: "Nodes", icon: Users },
  { to: "/map", label: "Map", short: "Map", icon: MapPin },
  { to: "/tx", label: "Transmit", short: "Transmit", icon: Send },
  { to: "/slots", label: "Slots", short: "Slots", icon: Layers },
  { to: "/identities", label: "Identities", short: "Identities", icon: Fingerprint },
  { to: "/channels", label: "Channels", short: "Channels", icon: KeyRound },
  { to: "/config", label: "Config", short: "Config", icon: Settings },
];

/** The three tabs, in order. Everything else lives in the More sheet, and a
 *  route outside this set lights More. */
export const TAB_ROUTES: readonly Route[] = ["/", "/events", "/nodes"];

/** `/snoop`, `/log` and `/spectrum` are deep links into the Live screen, not
 *  sections of their own — so they resolve to the Live tab (and light the Live
 *  nav item) wherever a route has to answer "which section am I in". */
export function tabOf(route: Route): Route {
  return route === "/snoop" || route === "/log" || route === "/spectrum"
    ? "/events"
    : route;
}
