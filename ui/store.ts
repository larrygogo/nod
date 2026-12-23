// The window's shared state, read by every page (provided by app.tsx), and small hooks the pages share.
import { createContext } from "preact";
import { useContext, useEffect, useState } from "preact/hooks";
import { api, type Config, type LoadedConfig, type Overview, type Plugin, type Status, type UpdateState } from "./api";
import { t, type Key } from "./i18n";

export type Page = "reviews" | "plugins" | "settings";

export interface Store {
  ov: Overview;
  loaded: LoadedConfig;
  draft: Config;
  /** Change the settings draft (shown in the save bar until saved). */
  edit: (f: (c: Config) => void) => void;
  /** Stored secrets (keychain names) the user asked to delete; sent with the next save. */
  cleared: string[];
  setCleared: (name: string, on: boolean) => void;
  catalog: Plugin[];
  page: Page;
  go: (p: Page, review?: string) => void;
  review: string | null;
  refresh: () => Promise<void>;
  reloadConfig: () => Promise<void>;
  toast: (text: string, tone?: "good" | "bad") => void;
}

export const StoreCtx = createContext<Store>(null as unknown as Store);
export const useStore = () => useContext(StoreCtx);

export function stateLabel(s: Status) {
  return s.state === "error" && s.title ? s.title : t(`state.${s.state}` as Key);
}

/** A short status-pill label that tells the user what needs attention without repeating the full explanation. */
export function statusPillLabel(s: Status) {
  if (s.state === "error") {
    if (/github/i.test(s.title ?? "")) return t("status.github_setup");
    if (s.action === "plugins") return t("status.plugin_setup");
    if (s.action === "settings") return t("status.settings_setup");
  }
  return t(`state.${s.state}` as Key);
}

/** "Nod x.y.z is out": compact pill in the top bar while a newer release is available. */
export function useUpdate() {
  const [u, setU] = useState<UpdateState | null>(null);
  useEffect(() => {
    const load = () => api.updateStatus().then(setU).catch(() => {});
    load();
    const id = setInterval(load, 60_000);
    return () => clearInterval(id);
  }, []);
  return [u, setU] as const;
}
