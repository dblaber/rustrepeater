import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { TokenProvider } from "./context/TokenContext";
import { RouterProvider } from "./router";
import { EventsProvider } from "./hooks/useEvents";
import { registerServiceWorker } from "./pwa";
// Order matters: styles.css owns the desktop shell, shell.css the phone one, and
// its media-query rules win by coming later in the bundle — a media query adds
// no specificity, so the later rule is the only tie-breaker there is.
import "./styles.css";
import "./styles/shell.css";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <TokenProvider>
      <RouterProvider>
        <EventsProvider>
          <App />
        </EventsProvider>
      </RouterProvider>
    </TokenProvider>
  </StrictMode>,
);

// After hydration, not before: the worker caches the shell, and nothing about
// the console's first paint should wait for a cache install.
registerServiceWorker();
