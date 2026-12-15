import { createRoot } from "react-dom/client";

// The `main` window is hidden (see tauri.conf.json) — the visible surface is
// the per-monitor overlay. Tray/settings UI lands in a later phase.
createRoot(document.getElementById("root")!).render(null);
