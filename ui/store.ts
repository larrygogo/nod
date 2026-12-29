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

let sharedUpdate: UpdateState | null = null;
const updateListeners = new Set<(u: UpdateState | null) => void>();
let updateTimer: ReturnType<typeof setInterval> | null = null;
let updateLoading = false;

function publishUpdate(next: UpdateState | null) {
  sharedUpdate = next;
  for (const fn of updateListeners) fn(next);
}

function loadUpdate() {
  if (updateLoading) return;
  updateLoading = true;
  api.updateStatus()
    .then(publishUpdate)
    .catch(() => {})
    .finally(() => { updateLoading = false; });
}

/** "Nod x.y.z is out": compact pill in the top bar while a newer release is available. */
export function useUpdate() {
  const [u, setLocal] = useState<UpdateState | null>(sharedUpdate);
  useEffect(() => {
    updateListeners.add(setLocal);
    if (sharedUpdate !== null) setLocal(sharedUpdate);
    if (!updateTimer) {
      loadUpdate();
      updateTimer = setInterval(loadUpdate, 60_000);
    }
    return () => {
      updateListeners.delete(setLocal);
      if (updateListeners.size === 0 && updateTimer) {
        clearInterval(updateTimer);
        updateTimer = null;
      }
    };
  }, []);
  return [u, publishUpdate] as const;
}
