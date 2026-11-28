import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { TokenProvider } from "./context/TokenContext";
import { RouterProvider } from "./router";
import { EventsProvider } from "./hooks/useEvents";
import "./styles.css";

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
