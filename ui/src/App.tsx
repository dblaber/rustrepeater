import { useEffect, useMemo, useState } from "react";
import { LayoutDashboard, ScrollText, Users, Send, Layers, KeyRound, Settings, LogOut, MessagesSquare, ChartNoAxesGantt, MapPin, Radar } from "lucide-react";
import { useEvents } from "./hooks/useEvents";
import { useRoute } from "./router";
import { useToken } from "./context/TokenContext";
import { gateOpen, observeNeeded } from "./authStore";
import { get } from "./api";
import { Dashboard } from "./components/Dashboard";
import { EventsConsole } from "./components/EventsConsole";
import { SnoopPage } from "./components/SnoopPage";
import { ScanPage } from "./components/ScanPage";
import { MetricsPage } from "./components/MetricsPage";
import { NodesPage } from "./components/NodesPage";
import { MapPage } from "./components/MapPage";
import { TxPage } from "./components/TxPage";
import { SlotsPage } from "./components/SlotsPage";
import { ChannelsPage } from "./components/ChannelsPage";
import { ConfigPage } from "./components/ConfigPage";
import { RunControls } from "./components/RunControls";

type NavTarget =
  | "/"
  | "/events"
  | "/snoop"
  | "/scan"
  | "/metrics"
  | "/nodes"
  | "/map"
  | "/tx"
  | "/slots"
  | "/channels"
  | "/config";
const NAV: Array<{ to: NavTarget; label: string; icon: typeof LayoutDashboard }> = [
  { to: "/", label: "Overview", icon: LayoutDashboard },
  { to: "/events", label: "Live events", icon: ScrollText },
  { to: "/snoop", label: "Snoop", icon: MessagesSquare },
  { to: "/scan", label: "Scan", icon: Radar },
  { to: "/metrics", label: "Metrics", icon: ChartNoAxesGantt },
  { to: "/nodes", label: "Neighbours", icon: Users },
  { to: "/map", label: "Map", icon: MapPin },
  { to: "/tx", label: "Transmit", icon: Send },
  { to: "/slots", label: "Slots", icon: Layers },
  { to: "/channels", label: "Channels", icon: KeyRound },
  { to: "/config", label: "Config", icon: Settings },
];

function AuthGate({ onSave }: { onSave: () => void }) {
  const auth = useToken();
  const [password, setPassword] = useState("");
  const [token, setTokenValue] = useState(auth.token ?? "");
  const [showToken, setShowToken] = useState(!auth.hasPassword && !auth.token);

  // One field has to be the obvious one, and it is the password: the daemon's
  // human credential. The token stays reachable because a deployment that has
  // never set `[web] admin_password_hash` has nothing else to offer.
  return (
    <div className="auth-gate" role="dialog" aria-modal="true" aria-label="Connect to the daemon">
      <div className="auth-card card">
        <img src="/favicon.svg" alt="" className="auth-logo" />
        <h1>Connect to rustrepeater</h1>
        <p className="n">
          <b>Admin password</b> (user <code>admin</code>) or a <b>bearer token</b> from{" "}
          <code>[web]</code>. The password lives in this tab only; the token between visits.
        </p>
        <form
          className="auth-form"
          onSubmit={(e) => {
            e.preventDefault();
            if (password.trim()) auth.setPassword(password);
            if (token.trim()) auth.setToken(token);
            onSave();
          }}
        >
          <input
            className="input"
            type="password"
            autoFocus
            autoComplete="current-password"
            placeholder="Admin password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
          {showToken ? (
            <input
              className="input"
              type="password"
              autoComplete="off"
              placeholder="Bearer token (optional)"
              value={token}
              onChange={(e) => setTokenValue(e.target.value)}
            />
          ) : (
            <button
              type="button"
              className="btn ghost sm"
              style={{ justifyContent: "flex-start" }}
              onClick={() => setShowToken(true)}
            >
              Use a bearer token instead
            </button>
          )}
          <button
            type="submit"
            className="btn primary"
            disabled={!password.trim() && !token.trim()}
          >
            Connect
          </button>
        </form>
        {auth.hasCredential() ? (
          <div className="auth-held">
            <span className="auth-held-badge">
              held: {auth.hasPassword ? "admin password" : "bearer token"}
              {auth.token ? " + bearer token" : ""}
            </span>
            <button
              type="button"
              className="btn ghost sm"
              onClick={() => {
                auth.forget();
                setPassword("");
                setTokenValue("");
              }}
            >
              Forget what this browser holds
            </button>
          </div>
        ) : null}
      </div>
    </div>
  );
}

function Shell() {
  const { route, navigate } = useRoute();
  const { status } = useEvents();
  const auth = useToken();
  const [denied, setDenied] = useState(auth.isDenied());
  /** The dialog was closed by its own Connect button; only the shell knows that,
   * and only until the daemon refuses again. */
  const [dismissed, setDismissed] = useState(false);

  useEffect(() => {
    const fire = () => {
      setDenied(true);
      setDismissed(false);
    };
    window.addEventListener("rr:unauthorized", fire);
    return () => window.removeEventListener("rr:unauthorized", fire);
  }, []);

  // Ask the daemon once, on every credential change, whether it wants a
  // credential at all. `/api/config/effective` carries `authenticated` (the
  // listener's own `has_credential()`); an armed listener answers 401 to this
  // fetch, which is the same answer the gate exists for.
  useEffect(() => {
    let live = true;
    void (async () => {
      try {
        const eff = await get<{ authenticated?: boolean }>("/api/config/effective", auth.token);
        if (live) observeNeeded(eff?.authenticated !== false);
      } catch {
        // A 401 already recorded itself through `noteUnauthorized`; anything
        // else (`[web]` absent → this page is a static bundle with no API) leaves
        // the fact unmeasured, and an unmeasured fact is not a verdict.
      }
    })();
    return () => {
      live = false;
    };
  }, [auth.token, auth]);

  const nav = useMemo(() => NAV, []);

  const page = useMemo(() => {
    switch (route) {
      case "/": return <Dashboard />;
      case "/events": return <EventsConsole />;
      case "/snoop": return <SnoopPage />;
      case "/scan": return <ScanPage />;
      case "/metrics": return <MetricsPage />;
      case "/nodes": return <NodesPage />;
      case "/map": return <MapPage />;
      case "/tx": return <TxPage />;
      case "/slots": return <SlotsPage />;
      case "/channels": return <ChannelsPage />;
      case "/config": return <ConfigPage />;
    }
  }, [route]);

  const dotClass = status === "live" ? "live" : status === "offline" ? "offline" : "";
  const dotLabel = status === "live" ? "live" : status === "offline" ? "reconnecting" : "connecting";
  // The gate's condition is measured, not remembered from one mount: an
  // `authenticated: false` listener never blocked, so closing the gate is the
  // daemon's answer and `dismissed` only covers the window before it lands.
  const blocking = !dismissed && (denied || gateOpen(auth));

  return (
    <div className="app">
      <aside className="sidebar">
        <div className="brand">
          <img src="/logo.svg" alt="rustrepeater logo" />
          <div className="wordmark">
            <b>rustrepeater</b>
            <span>live console</span>
          </div>
        </div>
        <nav className="nav" aria-label="Sections">
          {nav.map((item) => (
            <button
              key={item.to}
              type="button"
              className={`nav-link${route === item.to ? " active" : ""}`}
              onClick={() => navigate(item.to)}
              aria-current={route === item.to ? "page" : undefined}
            >
              <item.icon size={17} />
              <span>{item.label}</span>
            </button>
          ))}
        </nav>
        <RunControls />
        <div className="sidebar-foot">
          <div className="meta live-dot">
            <span className={`live-dot ${dotClass}`}><span className="pulse" /></span>
            <span>{dotLabel}</span>
          </div>
          {/* The credential kind is not printed here: the gate and this sidebar's
              own Forget button are the places that say what is held, and a
              second copy in the footer was the redundant one. */}
          {auth.hasCredential() ? (
            <button
              type="button"
              className="btn sm ghost"
              style={{ justifyContent: "flex-start" }}
              title="Forget the credential this browser holds"
              onClick={() => {
                auth.forget();
                setDenied(true);
              }}
            >
              <LogOut size={13} />
              Forget credential
            </button>
          ) : null}
        </div>
      </aside>

      <main className="main">
        <div className="main-inner">{page}</div>
      </main>

      {blocking ? (
        <AuthGate
          onSave={() => {
            setDenied(false);
            setDismissed(true);
          }}
        />
      ) : null}
    </div>
  );
}
export default function App() {
  return <Shell />;
}
