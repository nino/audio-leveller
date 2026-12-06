import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { SettingsWindow } from "./Settings";

const root = document.getElementById("root");
if (!root) throw new Error("index.html has no #root");

createRoot(root).render(
  <StrictMode>
    {/* One page for both windows; the shell opens the settings with this query. */}
    {new URLSearchParams(window.location.search).get("window") === "settings" ? <SettingsWindow /> : <App />}
  </StrictMode>,
);
