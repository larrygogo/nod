// The theme: a per-window preference, applied as soon as the window loads.
import { getCurrentWindow } from "@tauri-apps/api/window";

export type Theme = "system" | "light" | "dark";
export function getTheme(): Theme {
  try { return (localStorage.getItem("theme") as Theme) || "system"; } catch { return "system"; }
}
export function setTheme(v: Theme) {
  try { localStorage.setItem("theme", v); } catch { /* private storage: just apply */ }
  applyTheme(v);
}
function applyTheme(v: Theme) {
  if (v === "system") document.documentElement.removeAttribute("data-theme");
  else document.documentElement.setAttribute("data-theme", v);
  // the title bar is drawn by the system: give the window the same theme so it does not stay light over a dark page
  try { getCurrentWindow().setTheme(v === "system" ? null : v).catch(() => {}); } catch { /* not in the app (tests, browser) */ }
}
applyTheme(getTheme());
