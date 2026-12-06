import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { TokenProvider } from "./context/TokenContext";
import { RouterProvider } from "./router";
import { EventsProvider } from "./hooks/useEvents";
import { registerServiceWorker } from "./pwa";
import { initTheme } from "./theme";
// Order matters: styles.css owns the desktop shell, shell.css the phone one, and
// its media-query rules win by coming later in the bundle — a media query adds
// no specificity, so the later rule is the only tie-breaker there is.
import "./styles.css";
import "./styles/shell.css";

// Before the first render, over the attribute `public/theme-init.js` already
// wrote: the module owns every change after load, and the pre-paint file owns
// every paint before it. Two halves, one storage key.
initTheme();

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
