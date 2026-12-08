// The window: unified top bar + pages, shared state (overview, settings draft, plugin catalog) and the save bar.
import { createContext } from "preact";
import { useCallback, useContext, useEffect, useMemo, useState } from "preact/hooks";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, withApis, type Config, type LoadedConfig, type Overview, type Plugin, type Status, type UpdateState } from "./api";
import { Icon } from "./icons";
import { ago, setLang, t, type Key } from "./i18n";
import { Button, errText } from "./ui";
import { OverviewPage } from "./pages/overview";
import { ReviewsPage } from "./pages/reviews";
import { PluginsPage } from "./pages/plugins";
import { SettingsPage } from "./pages/settings";
import { Setup } from "./pages/setup";

export type Page = "overview" | "reviews" | "plugins" | "settings";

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

const clone = <T,>(x: T): T => JSON.parse(JSON.stringify(x));

// ------------------------------------------------------------------ theme (a per-window preference)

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

// ------------------------------------------------------------------ app

const PAGES: Page[] = ["overview", "reviews", "plugins", "settings"];

export function App() {
  const [ov, setOv] = useState<Overview | null>(null);
  const [loaded, setLoaded] = useState<LoadedConfig | null>(null);
  const [draft, setDraft] = useState<Config | null>(null);
  const [catalog, setCatalog] = useState<Plugin[]>([]);
  const [page, setPage] = useState<Page>("overview");
  const [review, setReview] = useState<string | null>(null);
  const [toastMsg, setToast] = useState<{ text: string; tone: string } | null>(null);
  const [fatal, setFatal] = useState<string | null>(null);
  const [cleared, setClearedList] = useState<string[]>([]);

  const refresh = useCallback(async () => setOv(await api.overview()), []);
  const reloadConfig = useCallback(async () => {
    const l = await api.config();
    setLang(l.config.language);
    setLoaded(l);
    setDraft(clone(l.config));
    setClearedList([]);
    setCatalog(await api.catalog());
    if (l.error) setPage("settings");
  }, []);

  useEffect(() => {
    (async () => {
      try {
        await reloadConfig();
        await refresh();
      } catch (e) { setFatal(errText(e)); }
    })();
    const un = listen<Status>("status", (e) => setOv((o) => (o ? { ...o, status: e.payload } : o)));
    const timer = setInterval(() => { if (document.visibilityState === "visible") refresh().catch(() => {}); }, 3000);
    return () => { clearInterval(timer); un.then((f) => f()); };
  }, []);

  // Cmd/Ctrl + 1..4 switches between the four primary views
  const configured = !!ov?.configured;
  useEffect(() => {
    if (!configured) return;
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey) return;
      const idx = Number(e.key) - 1;
      if (idx >= 0 && idx < PAGES.length) { e.preventDefault(); setPage(PAGES[idx]); }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [configured]);

  const toast = useCallback((text: string, tone: "good" | "bad" = "good") => {
    setToast({ text, tone });
    setTimeout(() => setToast(null), 2500); // success messages leave after 2.5 s
  }, []);

  // plugin names and descriptions follow the language picked in the window, even before it is saved
  const draftLang = draft?.language;
  useEffect(() => { if (draftLang) api.catalog(draftLang).then(setCatalog).catch(() => {}); }, [draftLang]);

  // extra API endpoints are engines of their own: listed and named everywhere, as soon as one is added
  const catalogFull = useMemo(() => withApis(catalog, draft), [catalog, draft]);

  const dirty = useMemo(() => cleared.length > 0
    || (!!(loaded && draft) && JSON.stringify(loaded.config) !== JSON.stringify(draft)), [loaded, draft, cleared]);

  if (fatal) return <div class="fatal"><Icon name="alert" /> {fatal}</div>;
  if (!ov || !loaded || !draft) return <div class="boot"><span class="spinner" /></div>;

  const store: Store = {
    ov, loaded, draft, catalog: catalogFull, page, review, refresh, reloadConfig, toast, cleared,
    setCleared: (name, on) => setClearedList((l) => (on ? [...l.filter((x) => x !== name), name] : l.filter((x) => x !== name))),
    edit: (f) => setDraft((d) => { const c = clone(d!); f(c); return c; }),
    go: (p, r) => { setPage(p); if (r !== undefined) setReview(r); },
  };

  if (!ov.configured) {
    return (
      <StoreCtx.Provider value={store}>
        <div class="frame">
          <SetupTitleBar />
          <div class="frame-body"><Setup /></div>
        </div>
      </StoreCtx.Provider>
    );
  }

  return (
    <StoreCtx.Provider value={store}>
      <div class="frame">
        <TopBar />
        <main class="main">
          {page === "overview" && <OverviewPage />}
          {page === "reviews" && <ReviewsPage />}
          {page === "plugins" && <PluginsPage />}
          {page === "settings" && <SettingsPage />}
        </main>
        {dirty && <SaveBar />}
        {toastMsg && (
          <div class={`toast ${toastMsg.tone}`} role="status">
            <Icon name={toastMsg.tone === "bad" ? "alert" : "check-circle"} size={15} />
            <span>{toastMsg.text}</span>
          </div>
        )}
      </div>
    </StoreCtx.Provider>
  );
}

/** Which title bar the window has (see show_main in app.rs): our own on Windows, ours with the system traffic
 *  lights on macOS, the native one on Linux. */
const platform: "mac" | "windows" | "linux" = /Mac/.test(navigator.userAgent) ? "mac"
  : /Windows/.test(navigator.userAgent) ? "windows" : "linux";
const isMac = platform === "mac";
/** Linux keeps the native OS title bar; the unified top navigation bar sits cleanly right beneath it. */
const ownTitleBar = platform !== "linux";

function WindowControls() {
  const [max, setMax] = useState(false);
  useEffect(() => {
    const w = getCurrentWindow();
    const sync = () => w.isMaximized().then(setMax).catch(() => {});
    sync();
    let off: (() => void) | undefined;
    w.onResized(sync).then((f) => (off = f)).catch(() => {});
    return () => off?.();
  }, []);
  const w = () => getCurrentWindow();
  return (
    <div class="tb-controls">
      <button class="tb-btn" aria-label={t("win.minimize")} title={t("win.minimize")} onClick={() => w().minimize()}>
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.15" stroke-linecap="round"><path d="M1 5.5h8" /></svg>
      </button>
      <button class="tb-btn" aria-label={t(max ? "win.restore" : "win.maximize")} title={t(max ? "win.restore" : "win.maximize")} onClick={() => w().toggleMaximize()}>
        {max
          ? <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.1"><path d="M2.5 2.5V1h6.5v6.5H7.5" /><rect x="1" y="2.5" width="6.5" height="6.5" rx="0.6" /></svg>
          : <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.1"><rect x="1" y="1" width="8" height="8" rx="0.6" /></svg>}
      </button>
      <button class="tb-btn close" aria-label={t("win.close")} title={t("win.close")} onClick={() => w().close()}>
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linecap="round"><path d="M1.5 1.5l7 7M8.5 1.5l-7 7" /></svg>
      </button>
    </div>
  );
}

/** Minimal drag bar for the first-run setup wizard: continues the left column seamlessly with no duplicate logo. */
function SetupTitleBar() {
  if (!ownTitleBar) return null;
  return (
    <header class={`topbar setup-tb${isMac ? " mac" : ""}`} data-tauri-drag-region>
      <div class="tb-setup-side" data-tauri-drag-region />
      <div class="tb-fill" data-tauri-drag-region />
      {!isMac && <WindowControls />}
    </header>
  );
}

/** Unified top navigation bar: brand + 4 primary destinations on the left, live daemon status & window controls on the right. */
function TopBar() {
  const { page, go, ov } = useStore();
  const items: [Page, string, Key][] = [
    ["overview", "home", "nav.overview"],
    ["reviews", "pr", "nav.reviews"],
    ["plugins", "puzzle", "nav.plugins"],
    ["settings", "settings", "nav.settings"],
  ];
  const drag = ownTitleBar ? true : undefined;
  return (
    <header class={`topbar${isMac ? " mac" : ""}${!ownTitleBar ? " native" : ""}`} data-tauri-drag-region={drag}>
      <div class="tb-left" data-tauri-drag-region={drag}>
        <button class="tb-brand" onClick={() => go("overview")} title="Nod">
          <img src="./logo.svg" alt="" />
          <span>Nod</span>
        </button>
        <span class="tb-sep" aria-hidden="true" />
        <nav class="topnav" aria-label="Main">
          {items.map(([id, icon, label]) => (
            <button key={id} class={`nav${page === id ? " active" : ""}`} aria-current={page === id ? "page" : undefined} onClick={() => go(id)}>
              <Icon name={icon} size={15} />
              <span>{t(label)}</span>
              {id === "reviews" && ov.status.active > 0 && <span class="count">{ov.status.active}</span>}
            </button>
          ))}
        </nav>
      </div>
      <div class="tb-fill" data-tauri-drag-region={drag} />
      <div class="tb-right">
        <UpdatePill />
        <StatusPill />
        {ownTitleBar && !isMac && <WindowControls />}
      </div>
    </header>
  );
}

export function stateLabel(s: Status) {
  return s.state === "error" && s.title ? s.title : t(`state.${s.state}` as Key);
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

function UpdatePill() {
  const { toast } = useStore();
  const [u, setU] = useUpdate();
  if (!u?.available) return null;
  const install = async () => {
    setU({ ...u, installing: true });
    try { await api.installUpdate(); } catch (e) { toast(errText(e), "bad"); setU({ ...u, installing: false }); }
  };
  return (
    <button class="update-pill" disabled={u.installing} title={`${t("up.available", { v: u.available })} · ${t("up.restart_hint")}`} onClick={install}>
      {u.installing ? <span class="spinner" /> : <Icon name="download" size={13} />}
      <span>{u.installing ? t("up.installing") : `v${u.available}`}</span>
    </button>
  );
}

function StatusPill() {
  const { ov, refresh, go } = useStore();
  const s = ov.status;
  const paused = s.state === "paused";
  const detail = s.active > 0 ? t("status.active", { n: s.active }) : t("status.last_poll", { t: ago(s.last_poll) });
  return (
    <div class={`status-pill ${s.state}`}>
      <button class="status-pill-main" title={`${stateLabel(s)} · ${detail}`} onClick={() => go("overview")}>
        <span class="dot" />
        <span class="status-pill-label">{s.active > 0 ? t("status.active", { n: s.active }) : t(`state.${s.state}` as Key)}</span>
      </button>
      <span class="status-pill-div" aria-hidden="true" />
      <button class="status-pill-act" title={paused ? t("btn.resume") : t("btn.pause")} aria-label={paused ? t("btn.resume") : t("btn.pause")}
        onClick={async () => { await api.pause(!paused); setTimeout(refresh, 500); }}>
        <Icon name={paused ? "play" : "pause"} size={12} />
      </button>
    </div>
  );
}

function SaveBar() {
  const { draft, reloadConfig, toast, cleared } = useStore();
  const [err, setErr] = useState<string | null>(null);
  return (
    <div class="savebar" role="region" aria-label={t("save.dirty")}>
      <span class="savebar-msg"><span class="savebar-dot" /><span>{t("save.dirty")}</span></span>
      {err && <span class="bad-text small ellipsis">{err}</span>}
      <div class="grow" />
      <Button small kind="quiet" onClick={() => { setErr(null); return reloadConfig(); }}>{t("btn.discard")}</Button>
      <Button small kind="primary" onClick={async () => {
        setErr(null);
        try {
          const kept = await api.save(draft, cleared);
          await reloadConfig();
          toast(kept.length ? t("set.kept", { f: kept.join(", ") }) : t("btn.saved"), kept.length ? "bad" : "good");
        } catch (e) { setErr(String(e)); }
      }}>{t("btn.save")}</Button>
    </div>
  );
}
