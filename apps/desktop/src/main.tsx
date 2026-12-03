import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./styles/tokens.css";
import "./styles/app.css";
import "./styles/popover.css";
import { App } from "./App.tsx";
import { isPopoverWindow } from "./lib/tauri.ts";
import { TrayPopoverApp } from "./popover/TrayPopoverApp.tsx";

const popoverMode = isPopoverWindow();
if (popoverMode) {
  document.documentElement.classList.add("popover-mode");
  document.body.classList.add("popover-mode");
}

const rootEl = document.getElementById("root");
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>{popoverMode ? <TrayPopoverApp /> : <App />}</StrictMode>,
  );
}
