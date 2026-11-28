import { useEffect, useMemo, useState } from "react";
import { LayoutDashboard, ScrollText, Users, Send, Layers, KeyRound, Settings, LogOut, MessagesSquare, ChartNoAxesGantt } from "lucide-react";
import { useEvents } from "./hooks/useEvents";
import { useRoute } from "./router";
import { useToken } from "./context/TokenContext";
import { Dashboard } from "./components/Dashboard";
import { EventsConsole } from "./components/EventsConsole";
import { SnoopPage } from "./components/SnoopPage";
import { MetricsPage } from "./components/MetricsPage";
import { NodesPage } from "./components/NodesPage";
import { TxPage } from "./components/TxPage";
import { SlotsPage } from "./components/SlotsPage";
import { ChannelsPage } from "./components/ChannelsPage";
import { ConfigPage } from "./components/ConfigPage";

type NavTarget =
  | "/"
  | "/events"
  | "/snoop"
  | "/metrics"
  | "/nodes"
  | "/tx"
  | "/slots"
  | "/channels"
  | "/config";
const NAV: Array<{ to: NavTarget; label: string; icon: typeof LayoutDashboard }> = [
  { to: "/", label: "Overview", icon: LayoutDashboard },
  { to: "/events", label: "Live events", icon: ScrollText },
  { to: "/snoop", label: "Snoop", icon: MessagesSquare },
  { to: "/metrics", label: "Metrics", icon: ChartNoAxesGantt },
  { to: "/nodes", label: "Neighbours", icon: Users },
  { to: "/tx", label: "Transmit", icon: Send },
  { to: "/slots", label: "Slots", icon: Layers },
  { to: "/channels", label: "Channels", icon: KeyRound },
  { to: "/config", label: "Config", icon: Settings },
];

function AuthGate({ onSave }: { onSave: () => void }) {
  const { token, setToken, clearToken } = useToken();
  const [value, setValue] = useState(token ?? "");
  return (
    <div className="auth-gate" role="dialog" aria-modal="true" aria-label="Connect to the daemon">
      <div className="auth-card card">
        <img src="/favicon.svg" alt="" className="auth-logo" />
        <h1>Connect to rustrepeater</h1>
        <p className="n">
          The daemon serves this API with a bearer token. Paste the token from <code>[web] token</code> (or{" "}
          <code>RUSTREPEATER_TOKEN</code>) — it is kept in this browser only, never sent anywhere but the loopback daemon.
        </p>
        <form
          className="auth-form"
          onSubmit={(e) => {
            e.preventDefault();
            setToken(value);
            onSave();
          }}
        >
          <input
            className="input"
            type="password"
            autoFocus
            autoComplete="current-password"
            placeholder="Bearer token"
            value={value}
            onChange={(e) => setValue(e.target.value)}
          />
          <button type="submit" className="btn primary" disabled={!value.trim()}>
            Connect
          </button>
        </form>
        {token ? (
          <button
            type="button"
            className="btn ghost sm"
            onClick={() => {
              clearToken();
              setValue("");
            }}
          >
            Forget the stored token
          </button>
        ) : null}
      </div>
    </div>
  );
}

function Shell() {
  const { route, navigate } = useRoute();
  const { status } = useEvents();
  const { token, clearToken } = useToken();
  const [denied, setDenied] = useState(false);

  useEffect(() => {
    const fire = () => setDenied(true);
    window.addEventListener("rr:unauthorized", fire);
    return () => window.removeEventListener("rr:unauthorized", fire);
  }, []);

  const nav = useMemo(() => NAV, []);

  const page = useMemo(() => {
    switch (route) {
      case "/": return <Dashboard />;
      case "/events": return <EventsConsole />;
      case "/snoop": return <SnoopPage />;
      case "/metrics": return <MetricsPage />;
      case "/nodes": return <NodesPage />;
      case "/tx": return <TxPage />;
      case "/slots": return <SlotsPage />;
      case "/channels": return <ChannelsPage />;
      case "/config": return <ConfigPage />;
    }
  }, [route]);

  const dotClass = status === "live" ? "live" : status === "offline" ? "offline" : "";
  const dotLabel = status === "live" ? "live" : status === "offline" ? "reconnecting" : "connecting";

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
        <div className="sidebar-foot">
          <div className="meta live-dot">
            <span className={`live-dot ${dotClass}`}><span className="pulse" /></span>
            <span>{dotLabel}</span>
          </div>
          <div className="version">{token ? "token in browser" : "no token"}</div>
          {token ? (
            <button
              type="button"
              className="btn sm ghost"
              style={{ justifyContent: "flex-start" }}
              title="Forget the token stored in this browser"
              onClick={() => { clearToken(); setDenied(true); }}
            >
              <LogOut size={13} />
              Forget token
            </button>
          ) : null}
        </div>
      </aside>

      <main className="main">
        <div className="main-inner">{page}</div>
      </main>

      {denied || !token ? <AuthGate onSave={() => setDenied(false)} /> : null}
    </div>
  );
}

export default function App() {
  return <Shell />;
}
