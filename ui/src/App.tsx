import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Ellipsis } from "lucide-react";
import { useEvents } from "./hooks/useEvents";
import { useRoute } from "./router";
import { useToken } from "./context/TokenContext";
import { gateOpen, observeNeeded } from "./authStore";
import { get } from "./api";
import { NAV, TAB_ROUTES } from "./nav";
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
import { SidebarMetrics } from "./components/SidebarMetrics";
import { ThemePicker } from "./components/ThemePicker";
import { MoreSheet } from "./components/MoreSheet";
import { InstallApp, Logout } from "./components/InstallApp";
import { useMedia } from "./hooks/useMedia";



function AuthGate() {
  const auth = useToken();
  const [password, setPassword] = useState("");
  const [token, setTokenValue] = useState(auth.token ?? "");
  const [showToken, setShowToken] = useState(!auth.hasPassword && !auth.token);

  // One field has to be the obvious one, and it is the password: the daemon's
  // human credential. The token stays reachable because a deployment that has
  // never set `[web] admin_password_hash` has nothing else to offer.
  //
  // This dialog is the only sign-in surface. The daemon answers a refusal with
  // `401` and **no** `WWW-Authenticate`, precisely so the browser does not open
  // its own credentials box first and leave this one asking again afterwards.
  return (
    <div className="auth-gate" role="dialog" aria-modal="true" aria-label="Connect to the daemon">
      <div className="auth-card card">
        <img src="/favicon.svg" alt="" className="auth-logo" />
        <h1>Connect to rustrepeater</h1>
        <p className="n">
          The daemon refused this page. Enter its <b>admin password</b> (user{" "}
          <code>admin</code>) or a <b>bearer token</b> from <code>[web]</code>. The
          password lives in this tab only; the token between visits.
        </p>
        <form
          className="auth-form"
          onSubmit={(e) => {
            e.preventDefault();
            // Storing a credential clears the store's refusal flag, which is the
            // gate's whole condition — so a correct password closes this dialog
            // and a wrong one brings it back when the next request is refused.
            if (password.trim()) auth.setPassword(password);
            if (token.trim()) auth.setToken(token);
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
  // One mount per width: the sidebar's copy on a desk, the sheet's on a phone.
  // Both would otherwise poll `/api/status` for the same three fields, and only
  // one of the two is on screen at any width — so this is a mount decision, not
  // a CSS one.
  const phone = useMedia("(max-width: 760px)");
  // The gate is the store's `denied` flag and nothing else (`gateOpen`). Storing
  // a credential clears it, a refusal of the credential currently held sets it,
  // and `useToken` re-renders on either — so there is no second copy of the fact
  // here to fall out of step with the one that opened the gate.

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

  // The More sheet belongs to the shell, not to a page: it holds every section,
  // so opening it after a navigation would be a drawer the reader has to close
  // again. A route outside the four tabs lights More — which is also the answer
  // to "where am I", since the bar never lights a tab for a page it does not hold.
  const [more, setMore] = useState(false);
  useEffect(() => setMore(false), [route]);
  const onTabs = TAB_ROUTES.includes(route);
  // Closing hands focus back to whichever control opened the sheet: a dialog that
  // vanishes leaves a keyboard user with no cursor, and the opener is the one
  // place they know where it was.
  const openRef = useRef<HTMLElement | null>(null);
  // Re-tapping the lit tab goes to the top of its own page — the one affordance
  // every phone app has and this shell lacked: on a long feed the bar was a
  // route switch only and the reader had to flick back up by hand. The
  // scroller is asked for, not named: `.main` on a desk, the document on a
  // phone, where the shell scrolls the page instead.
  const topOfPage = useCallback(() => {
    const main = document.querySelector(".main");
    const scroller = main && main.scrollHeight > main.clientHeight ? main : null;
    const how = window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth";
    scroller ? scroller.scrollTo({ top: 0, behavior: how }) : window.scrollTo({ top: 0, behavior: how });
  }, []);
  const openMore = useCallback((from: HTMLElement) => {
    openRef.current = from;
    setMore(true);
  }, []);
  const closeMore = useCallback(() => {
    setMore(false);
    openRef.current?.focus({ preventScroll: true });
    openRef.current = null;
  }, []);
  const dotClass = status === "live" ? "live" : status === "offline" ? "offline" : "";
  const dotLabel = status === "live" ? "live" : status === "offline" ? "reconnecting" : "connecting";
  const blocking = gateOpen(auth);

  return (
    <div className="app">
      <aside className="sidebar">
        <div className="sidebar-top">
          <div className="brand">
            <img src="/logo.svg" alt="" />
            <div className="wordmark">
              <b>rustrepeater</b>
              <span>live console</span>
            </div>
          </div>
          {/* The header's one status word sits left of the menu button, the
              way a native app's title bar puts state beside the actions: dot
              plus word, so state is never colour alone — the sidebar foot says
              the same thing at desk width, and this only exists where that foot
              is gone. */}
          <span className={`head-dot live-dot ${dotClass}`}>
            <span className="pulse" aria-hidden="true" />
            <span>{dotLabel}</span>
          </span>
          {/* Below 760 px this row is the shell's whole header: mark, name,
              status and one button — no wrapped rail of eleven pills. */}
          <button
            type="button"
            className="btn icon-only ghost head-more"
            aria-label="Menu, run and install"
            aria-haspopup="dialog"
            aria-expanded={more}
            onClick={(e) => openMore(e.currentTarget)}
          >
            <Ellipsis size={20} aria-hidden="true" />
          </button>
        </div>
        <nav className="nav" aria-label="Sections">
          {NAV.map((item) => (
            <button
              key={item.to}
              type="button"
              className={`nav-link${route === item.to ? " active" : ""}`}
              onClick={() => navigate(item.to)}
              aria-current={route === item.to ? "page" : undefined}
            >
              <item.icon size={17} aria-hidden="true" />
              <span>{item.label}</span>
            </button>
          ))}
        </nav>
        {phone ? null : <RunControls />}
        {phone ? null : <SidebarMetrics />}
        <div className="sidebar-foot">
          <div className="meta live-dot">
            <span className={`live-dot ${dotClass}`}><span className="pulse" /></span>
            <span>{dotLabel}</span>
          </div>
          {/* The credential kind is not printed here: the gate and this sidebar's
              own Forget button are the places that say what is held, and a
              second copy in the footer was the redundant one. */}
          {/* The theme is a property of *this browser*, so it belongs beside
              Logout in the foot and not in the sidebar's constant chrome. Three
              words, one row; the tooltip carries which one is in effect. */}
          <ThemePicker compact />
          {/* The install control sits *above* the credential line: forgetting a
              credential is a re-entry, install is a one-time action, and the
              two never read as one stack. */}
          <InstallApp variant="foot" />
          <Logout auth={auth} />
        </div>
      </aside>

      <main className="main">
        <div className="main-inner">{page}</div>
      </main>

      {/* The phone's navigation. Four sections plus More, painted over the page
          so the bar is always one tap away however far the reader scrolled; its
          real height reaches the shell as `--tabbar-h`, or the last card on
          every page would sit under it. */}
      <nav className="tabbar" aria-label="Sections">
        {TAB_ROUTES.map((to) => {
          const item = NAV.find((n) => n.to === to);
          if (!item) return null;
          const active = route === to;
          return (
            <button
              key={to}
              type="button"
              className={`tab${active ? " active" : ""}`}
              aria-current={active ? "page" : undefined}
              onClick={() => (active ? topOfPage() : navigate(to))}
            >
              <item.icon size={22} aria-hidden="true" />
              <span>{item.short}</span>
            </button>
          );
        })}
        <button
          type="button"
          className={`tab${!onTabs || more ? " active" : ""}`}
          aria-haspopup="dialog"
          aria-expanded={more}
          aria-current={!onTabs ? "page" : undefined}
          onClick={(e) => openMore(e.currentTarget)}
        >
          <Ellipsis size={22} aria-hidden="true" />
          <span>More</span>
        </button>
      </nav>

      <MoreSheet open={more} route={route} navigate={navigate} onClose={closeMore} />

      {blocking ? <AuthGate /> : null}
    </div>
  );
}
export default function App() {
  return <Shell />;
}
