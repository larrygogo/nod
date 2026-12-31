// The window: unified top bar + pages, shared state (overview, settings draft, plugin catalog) and the save bar.
import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, withApis, type Config, type LoadedConfig, type Overview, type Plugin, type Status } from "./api";
import { StoreCtx, stateLabel, statusPillLabel, useStore, useUpdate, type Page, type Store } from "./store";
import "./theme";
import { Icon } from "./icons";
import { ago, setLang, t, type Key } from "./i18n";
import { Button, IconButton, Spinner, StatusDot, cx, errText } from "./ui";
import { ReviewsPage } from "./pages/reviews";
import { PluginsPage } from "./pages/plugins";
import { SettingsPage } from "./pages/settings";
import { Setup } from "./pages/setup";

const clone = <T,>(x: T): T => JSON.parse(JSON.stringify(x));

// ------------------------------------------------------------------ app

const PAGES: Page[] = ["reviews", "plugins", "settings"];

export function App() {
  const [ov, setOv] = useState<Overview | null>(null);
  const [loaded, setLoaded] = useState<LoadedConfig | null>(null);
  const [draft, setDraft] = useState<Config | null>(null);
  const [catalog, setCatalog] = useState<Plugin[]>([]);
  const [page, setPage] = useState<Page>("reviews");
  const [review, setReview] = useState<string | null>(null);
  const [toastMsg, setToast] = useState<{ text: string; tone: string } | null>(null);
  const [fatal, setFatal] = useState<string | null>(null);
  const [cleared, setClearedList] = useState<string[]>([]);
  const editSeq = useRef(0);
  const draftLangRef = useRef<string | undefined>(undefined);
  const toastTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  draftLangRef.current = draft?.language;
  useEffect(() => () => { if (toastTimer.current) clearTimeout(toastTimer.current); }, []);

  // Coalesce overlapping callers. A save during a slow request still gets one fresh read afterwards.
  const refresh = useMemo(() => {
    let current: Promise<void> | null = null;
    let pending = false;
    let revision: string | undefined;
    return () => {
      if (current) {
        pending = true;
        return current;
      }
      current = (async () => {
        try {
          do {
            pending = false;
            const next = await api.overview(revision);
            setOv((previous) => previous?.revision === next.revision ? { ...next, rows: previous.rows } : next);
            revision = next.revision;
          } while (pending);
        } finally {
          current = null;
        }
      })();
      return current;
    };
  }, []);
  const reloadConfig = useCallback(async (expectedSeq?: number) => {
    const l = await api.config();
    setLoaded(l);
    const keepDraft = expectedSeq !== undefined && editSeq.current !== expectedSeq;
    if (!keepDraft) {
      setLang(l.config.language);
      setDraft(clone(l.config));
      setClearedList([]);
    }
    setCatalog(await api.catalog(keepDraft ? draftLangRef.current : undefined));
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
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      if (document.visibilityState === "visible") await refresh().catch(() => {});
      if (!stopped) timer = setTimeout(poll, 3000);
    };
    timer = setTimeout(poll, 3000);
    return () => { stopped = true; clearTimeout(timer); un.then((f) => f()); };
  }, []);

  // Cmd/Ctrl + 1..3 switches between the three primary views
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
    if (toastTimer.current) clearTimeout(toastTimer.current);
    setToast({ text, tone });
    toastTimer.current = setTimeout(() => { toastTimer.current = null; setToast(null); }, 2500); // success messages leave after 2.5 s
  }, []);

  // plugin names and descriptions follow the language picked in the window, even before it is saved
  const draftLang = draft?.language;
  useEffect(() => {
    if (!draftLang) return;
    let active = true;
    api.catalog(draftLang).then((c) => { if (active) setCatalog(c); }).catch(() => {});
    return () => { active = false; };
  }, [draftLang]);

  // extra API endpoints are engines of their own: listed and named everywhere, as soon as one is added
  const catalogFull = useMemo(() => withApis(catalog, draft), [catalog, draft]);

  const dirty = useMemo(() => cleared.length > 0
    || (!!(loaded && draft) && JSON.stringify(loaded.config) !== JSON.stringify(draft)), [loaded, draft, cleared]);

  if (fatal) return <div class="grid place-items-center h-screen text-text-2 gap-2"><Icon name="alert" /> {fatal}</div>;
  if (!ov || !loaded || !draft) return <div class="grid place-items-center h-screen text-text-2 gap-2"><Spinner /></div>;

  const store: Store = {
    ov, loaded, draft, catalog: catalogFull, page, review, refresh, reloadConfig, toast, cleared,
    setCleared: (name, on) => { editSeq.current++; setClearedList((l) => (on ? [...l.filter((x) => x !== name), name] : l.filter((x) => x !== name))); },
    edit: (f) => { editSeq.current++; setDraft((d) => { const c = clone(d!); f(c); return c; }); },
    go: (p, r) => { setPage(p); if (r !== undefined) setReview(r); },
  };

  if (!ov.configured) {
    return (
      <StoreCtx.Provider value={store}>
        <div class="flex flex-col h-screen bg-bg">
          <SetupTitleBar />
          <div class="flex-1 min-h-0 overflow-hidden"><Setup /></div>
        </div>
      </StoreCtx.Provider>
    );
  }

  return (
    <StoreCtx.Provider value={store}>
      <div class="flex flex-col h-screen bg-bg">
        <TopBar />
        <main class="flex-1 min-h-0 overflow-hidden flex flex-col min-w-0">
          {page === "reviews" && <ReviewsPage />}
          {page === "plugins" && <PluginsPage />}
          {page === "settings" && <SettingsPage />}
        </main>
        {dirty && <SaveBar getEditSeq={() => editSeq.current} onReload={reloadConfig} />}
        {toastMsg && (
          <div
            role="status"
            class={cx(
              "fixed bottom-[72px] right-5 z-[70] max-w-[400px] inline-flex items-center gap-2 px-[14px] py-[9px] rounded-md font-medium shadow-pop animate-rise-toast",
              toastMsg.tone === "bad" ? "bg-bad text-white" : "bg-text text-surface",
            )}
          >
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
  const capBtn = "grid place-items-center w-[42px] h-full p-0 border-0 bg-transparent text-text-2 cursor-default hover:bg-surface-2 hover:text-text active:bg-surface-3";
  return (
    <div class="flex h-full ml-1">
      <button type="button" class={capBtn} aria-label={t("win.minimize")} title={t("win.minimize")} onClick={() => w().minimize()}>
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.15" stroke-linecap="round"><path d="M1 5.5h8" /></svg>
      </button>
      <button type="button" class={capBtn} aria-label={t(max ? "win.restore" : "win.maximize")} title={t(max ? "win.restore" : "win.maximize")} onClick={() => w().toggleMaximize()}>
        {max
          ? <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.1"><path d="M2.5 2.5V1h6.5v6.5H7.5" /><rect x="1" y="2.5" width="6.5" height="6.5" rx="0.6" /></svg>
          : <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.1"><rect x="1" y="1" width="8" height="8" rx="0.6" /></svg>}
      </button>
      <button type="button" class={cx(capBtn, "hover:bg-[#dc2626]! hover:text-white! active:bg-[#b91c1c]! active:text-white!")} aria-label={t("win.close")} title={t("win.close")} onClick={() => w().close()}>
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linecap="round"><path d="M1.5 1.5l7 7M8.5 1.5l-7 7" /></svg>
      </button>
    </div>
  );
}

/** Minimal drag bar for the first-run setup wizard: continues the left column seamlessly with no duplicate logo. */
function SetupTitleBar() {
  if (!ownTitleBar) return null;
  return (
    <header
      class={cx("flex items-center shrink-0 h-9 bg-bg border-b-0 drag-region pl-0", isMac && "pl-[78px]")}
      data-tauri-drag-region
    >
      <div class="w-[296px] h-full bg-pane-list border-r border-border shrink-0 max-[760px]:hidden" data-tauri-drag-region />
      <div class="flex-1 min-w-4 h-full" data-tauri-drag-region />
      {!isMac && <WindowControls />}
    </header>
  );
}

/** The top bar: the logo (home: the list with nothing picked), then on the right the three places as icons, the update
 *  and the watch state with its pause button, and the window controls. */
function TopBar() {
  const { page, go } = useStore();
  const items: [Page, string, Key][] = [
    ["reviews", "pr", "nav.reviews"],
    ["plugins", "puzzle", "nav.plugins"],
    ["settings", "settings", "nav.settings"],
  ];
  const drag = ownTitleBar ? true : undefined;
  return (
    <header
      class={cx(
        "flex items-center shrink-0 h-[var(--topbar-h)] bg-topbar border-b border-border drag-region pl-3",
        isMac && "pl-[78px]",
        !ownTitleBar && "pr-3",
      )}
      data-tauri-drag-region={drag}
    >
      <div class="flex items-center gap-[6px] min-w-0" data-tauri-drag-region={drag}>
        <button
          type="button"
          class="inline-flex items-center justify-center gap-2 h-[30px] px-[5px] border-0 rounded-sm bg-transparent text-text font-sans font-semibold text-[14px] tracking-[-0.02em] cursor-pointer hover:bg-surface-2"
          onClick={() => go("reviews", null as unknown as string)}
          title="Nod"
          aria-label="Nod"
        >
          <img src="./logo.svg" alt="" class="w-[22px] h-[22px] pointer-events-none rounded-[5px]" />
        </button>
      </div>
      <div class="flex-1 min-w-4 h-full" data-tauri-drag-region={drag} />
      <div class={cx("flex items-center gap-[6px] h-full", isMac && "pr-3")}>
        <UpdatePill />
        <nav class="flex items-center gap-[2px]" aria-label="Main">
          {items.map(([id, icon, label]) => {
            const active = page === id;
            return (
              <button
                key={id}
                type="button"
                aria-current={active ? "page" : undefined}
                aria-label={t(label)}
                title={t(label)}
                onClick={() => go(id)}
                class={cx(
                  "relative inline-flex items-center justify-center gap-[6px] w-auto h-8 px-[10px] max-[760px]:px-2 border-0 rounded-sm font-sans text-[13px] cursor-pointer whitespace-nowrap press-sm",
                  active
                    ? "bg-accent-bg text-accent-fg font-semibold [&_[data-icon]]:text-accent-fg"
                    : "bg-transparent text-text-2 font-medium hover:bg-surface-2 hover:text-text [&_[data-icon]]:text-text-3 hover:[&_[data-icon]]:text-text-2",
                )}
              >
                <Icon name={icon} size={15} class="transition-colors duration-120 ease-ui" />
                <span>{t(label)}</span>
              </button>
            );
          })}
        </nav>
        <StatusPill />
        {ownTitleBar && !isMac && <WindowControls />}
      </div>
    </header>
  );
}


function UpdatePill() {
  const { toast } = useStore();
  const [u, setU] = useUpdate();
  if (!u?.available) return null;
  const install = async () => {
    setU({ ...u, installing: true });
    try { await api.installUpdate(); } catch (e) { toast(errText(e), "bad"); setU({ ...u, installing: false }); }
  };
  const label = `${t("up.available", { v: u.available })} · ${t("up.restart_hint")}`;
  return (
    <button
      type="button"
      disabled={u.installing}
      title={label}
      aria-label={label}
      onClick={install}
      class="inline-flex items-center gap-[5px] h-7 px-[9px] border border-accent/26 rounded-full bg-accent-bg text-accent-fg font-sans text-[12px] font-medium cursor-pointer whitespace-nowrap press-sm hover:not-disabled:bg-accent/16 disabled:opacity-65 disabled:cursor-default"
    >
      {u.installing ? <Spinner size="sm" /> : <Icon name="download" size={14} />}
      <span>{u.installing ? t("up.installing") : `v${u.available}`}</span>
    </button>
  );
}

/** The watch state in a few words (what it is doing, or paused), and the pause / resume button beside it. */
function StatusPill() {
  const { ov, refresh } = useStore();
  const s = ov.status;
  const paused = s.state === "paused";
  const detail = s.active > 0 ? t("status.active", { n: s.active }) : t("status.last_poll", { t: ago(s.last_poll) });
  const act = paused ? t("btn.resume") : t("btn.pause");
  const toneCls = s.state === "paused"
    ? "text-warn bg-warn-bg border-warn/32"
    : s.state === "error"
      ? "text-bad bg-bad-bg border-bad/32"
      : "text-text-2 bg-surface border-border-strong";
  return (
    <div
      class={cx("inline-flex items-center h-7 gap-[7px] pl-[10px] pr-[2px] ml-[6px] rounded-full border cursor-default text-[12px] font-medium overflow-hidden", toneCls)}
      title={`${stateLabel(s)} · ${detail}`}
    >
      <StatusDot tone={s.state} ring size="xs" />
      <span class="whitespace-nowrap tabular-nums max-[760px]:hidden">
        {s.active > 0 ? t("status.active", { n: s.active }) : statusPillLabel(s)}
      </span>
      <IconButton
        label={act}
        onClick={async () => { await api.pause(!paused); setTimeout(refresh, 500); }}
        class={cx("w-6! h-6! rounded-full!", s.state === "paused" && "text-warn!", s.state === "error" && "text-bad!")}
      >
        <Icon name={paused ? "play" : "pause"} size={13} />
      </IconButton>
    </div>
  );
}

function SaveBar({ getEditSeq, onReload }: { getEditSeq: () => number; onReload: (expectedSeq?: number) => Promise<void> }) {
  const { draft, toast, cleared } = useStore();
  const [err, setErr] = useState<string | null>(null);
  return (
    <div
      role="region"
      aria-label={t("save.dirty")}
      class="fixed left-1/2 -translate-x-1/2 bottom-[18px] z-40 w-[min(600px,calc(100%-32px))] flex items-center gap-[10px] py-[9px] pl-[14px] pr-[10px] bg-surface rounded-[11px] shadow-pop animate-rise-center"
    >
      <span class="inline-flex items-center gap-2 font-medium whitespace-nowrap">
        <span class="w-2 h-2 rounded-full bg-accent shadow-[0_0_0_3px_var(--accent-bg)] shrink-0" />
        <span>{t("save.dirty")}</span>
      </span>
      {err && <span class="text-bad text-[12px] overflow-hidden text-ellipsis whitespace-nowrap block">{err}</span>}
      <div class="flex-1 min-w-0" />
      <Button small kind="quiet" onClick={() => { setErr(null); return onReload(); }}>{t("btn.discard")}</Button>
      <Button small kind="primary" onClick={async () => {
        setErr(null);
        const seq = getEditSeq();
        try {
          const kept = await api.save(draft, cleared);
          await onReload(seq);
          toast(kept.length ? t("set.kept", { f: kept.join(", ") }) : t("btn.saved"), kept.length ? "bad" : "good");
        } catch (e) { setErr(String(e)); }
      }}>{t("btn.save")}</Button>
    </div>
  );
}
