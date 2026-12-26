import { createContext, useContext, useEffect, useState, type ReactNode } from "react";

export type Route =
  | "/"
  | "/events"
  | "/snoop"
  | "/log"
  | "/spectrum"
  | "/scan"
  | "/metrics"
  | "/nodes"
  | "/map"
  | "/tx"
  | "/slots"
  | "/identities"
  | "/channels"
  | "/config";

const ROUTES: Route[] = [
  "/",
  "/events",
  "/snoop",
  "/log",
  "/spectrum",
  "/scan",
  "/metrics",
  "/nodes",
  "/map",
  "/tx",
  "/slots",
  "/identities",
  "/channels",
  "/config",
];
const ROUTE_LABELS: Record<Route, string> = {
  "/": "Overview",
  "/events": "Live packets",
  "/snoop": "Live packets",
  "/log": "Raw log",
  "/spectrum": "Live spectrum",
  "/scan": "Scan",
  "/metrics": "Metrics",
  "/nodes": "Nodes",
  "/map": "Map",
  "/tx": "Transmit",
  "/slots": "Slots",
  "/identities": "Identities",
  "/channels": "Channels",
  "/config": "Config",
};

function pathToRoute(path: string): Route {
  const p = (path.split(/[?#]/)[0].replace(/\/+$/, "") || "/") as Route;
  return (ROUTES as string[]).includes(p) ? p : "/";
}

interface RouteApi {
  route: Route;
  navigate: (to: Route) => void;
}

const Ctx = createContext<RouteApi | null>(null);

export function RouterProvider({ children }: { children: ReactNode }) {
  const [route, setRoute] = useState<Route>(() => pathToRoute(window.location.pathname));
  useEffect(() => {
    const onPop = () => setRoute(pathToRoute(window.location.pathname));
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  const navigate = (to: Route) => {
    if (to !== pathToRoute(window.location.pathname)) {
      window.history.pushState(null, "", to);
      setRoute(to);
    }
  };
  return <Ctx.Provider value={{ route, navigate }}>{children}</Ctx.Provider>;
}

export function useRoute(): RouteApi {
  const api = useContext(Ctx);
  if (!api) throw new Error("useRoute must be used inside <RouterProvider>");
  return api;
}

export function routeLabel(route: Route): string {
  return ROUTE_LABELS[route];
}

export function Link({ to, label, icon }: { to: Route; label: string; icon?: ReactNode }) {
  const { route, navigate } = useRoute();
  return (
    <button
      type="button"
      className={`nav-link${route === to ? " active" : ""}`}
      onClick={() => navigate(to)}
      aria-current={route === to ? "page" : undefined}
    >
      {icon}
      <span>{label}</span>
    </button>
  );
}
