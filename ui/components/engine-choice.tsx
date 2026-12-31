// Picking an engine and its model: used by the plugins page (an engine's settings) and the reviews page (review a PR by hand).
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { api, engineOn, type ApiEndpoint, type ApiModel, type ModelList } from "../api";
import { useStore } from "../store";
import { Icon } from "../icons";
import { ago, t } from "../i18n";
import { Field, INPUT_CLASS, IconButton, Select, Spinner, cx, errText } from "../ui";

/** "1M", "256K": a context length in tokens, short. */
export function ctxLabel(n?: number) {
  if (!n) return "";
  const k = n % 1024 === 0 ? n / 1024 : Math.round(n / 1000);
  return k >= 1000 ? `${Math.round(k / (n % 1024 === 0 ? 1024 : 1000))}M` : `${k}K`;
}

/** The config path of each engine's model, and the engine it lists models of. */
export const MODEL_FIELDS: Record<string, string> = {
  "review.model": "claude",
  "review.codex.model": "codex",
  "review.antigravity.model": "antigravity",
  "review.kimi.model": "kimi",
};

/** An engine (and its model) picked for one review; engine "" = as the settings say (one switched on, at random). */
export interface EngineChoice { engine: string; model: string }

/** Pick the engine and model for one review: the engines switched on first, then the others set up. The model list
 *  is the engine's own (an engine with no model setting, a third-party one, has none). */
export function EngineChoicePicker({ value, onChange }: { value: EngineChoice; onChange: (v: EngineChoice) => void }) {
  const { draft, catalog } = useStore();
  const engines = catalog.filter((p) => p.kind === "engine");
  const on = engines.filter((p) => engineOn(draft, p.id));
  const off = engines.filter((p) => !engineOn(draft, p.id));
  const p = engines.find((x) => x.id === value.engine);
  const hasModels = !!value.engine && (Object.values(MODEL_FIELDS).includes(value.engine) || value.engine === "api" || value.engine.startsWith("api:"));
  return (
    <div class="grid grid-cols-[repeat(auto-fit,minmax(220px,1fr))] gap-[10px] items-start">
      <Field label={t("pick.engine")} as="div">
        <Select value={value.engine} aria-label={t("pick.engine")} onChange={(engine) => onChange({ engine, model: "" })}
          options={[["", t("pick.engine_any")], ...on.map((x) => [x.id, x.name] as [string, string]),
            ...off.map((x) => [x.id, `${x.name} (${t("pl.disabled")})`] as [string, string])]} />
      </Field>
      {hasModels && p && (
        <Field label={t("pick.model")} as="div">
          <ModelPicker key={value.engine} engine={value.engine} engineName={p.name} value={value.model} onChange={(model) => onChange({ ...value, model })} />
        </Field>
      )}
    </div>
  );
}

/** Pick an engine's model from the list the engine itself (or its catalog) gives: shown at once from the last sync,
 *  synced again whenever the pane opens, and on demand. Empty = the engine's own default. */
export function ModelPicker({ engine, value, onChange, engineName, required, quiet }: {
  engine: string; value: string; onChange: (v: string, m?: ApiModel) => void; engineName: string;
  /** without the line saying when the list was synced (one picker of several for the same engine says it) */
  quiet?: boolean;
  /** no "default" choice: the engine needs a model (an API endpoint) */
  required?: boolean;
}) {
  const { draft, loaded, cleared } = useStore();
  const [list, setList] = useState<ModelList | null>(null);
  const [busy, setBusy] = useState(false);
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState("");
  const [hi, setHi] = useState(0);
  const wrap = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  // the menu is fixed to the window, so a dialog or pane that scrolls does not cut it off; above the field when
  // there is no room below
  const [pos, setPos] = useState({ left: 0, top: 0, width: 0, up: false });
  const MENU_H = 360;
  const toggle = () => {
    if (!open && trigger.current) {
      const r = trigger.current.getBoundingClientRect();
      const up = r.bottom + 4 + MENU_H > window.innerHeight - 8 && r.top - 4 - MENU_H > 8;
      const width = Math.max(r.width, 300);
      setPos({ left: Math.max(8, Math.min(r.left, window.innerWidth - width - 8)), width, top: up ? r.top - 4 : r.bottom + 4, up });
    }
    setOpen(!open); setHi(0);
  };
  const endpoint: ApiEndpoint | undefined = engine === "api" ? draft.review.api :
    draft.review.apis?.find((a: ApiEndpoint) => `api:${a.id}` === engine);
  const savedEndpoint: ApiEndpoint | undefined = engine === "api" ? loaded.config.review.api :
    loaded.config.review.apis?.find((a: ApiEndpoint) => `api:${a.id}` === engine);
  const trimUrl = (u?: string) => (u ?? "").trim().replace(/\/+$/, "");
  const matchesSaved = !endpoint || (!!savedEndpoint
    && (endpoint.protocol || "openai") === (savedEndpoint.protocol || "openai")
    && trimUrl(endpoint.base_url) === trimUrl(savedEndpoint.base_url));
  const blankBase = !!endpoint && !trimUrl(endpoint.base_url);
  const keyName = engine === "api" ? "review.api.key" : endpoint ? `review.apis.${endpoint.id}.key` : "";
  const run = useRef(0);
  // Edits invalidate both pending requests without syncing on every keystroke.
  useLayoutEffect(() => {
    setList(null);
    setBusy(false);
    return () => { run.current++; };
  }, [engine, endpoint?.protocol, endpoint?.base_url, endpoint?.key,
    cleared.includes(keyName), !!draft._geminiNative?.includes(keyName)]);
  const sync = async (withCache = false) => {
    const id = ++run.current;
    setBusy(true);
    if (withCache && matchesSaved) {
      api.engineModelsCached(engine).then((l) => {
        if (id === run.current && l) setList(current => current ?? l);
      }).catch(() => {});
    }
    try {
      const result = await api.engineModels(draft, engine, cleared);
      if (id === run.current) setList(result);
    } catch (e) {
      if (id === run.current) setList((l) => ({ models: l?.models ?? [], at: l?.at ?? 0, error: errText(e) }));
    } finally {
      if (id === run.current) setBusy(false);
    }
  };
  useLayoutEffect(() => { if (!blankBase) sync(true); }, [engine]);
  useEffect(() => {
    if (!open) return;
    listRef.current?.querySelector<HTMLLIElement>("li[data-hi='true']")?.scrollIntoView({ block: "nearest" });
  }, [open, hi]);
  useEffect(() => {
    if (!open) return;
    search.current?.focus();
    const outside = (e: Event) => { if (!wrap.current?.contains(e.target as Node)) setOpen(false); };
    // fixed in place: anything that moves the field closes it
    const away = (e: Event) => { if (!(e.target as Element)?.closest?.("[data-menu='model']")) setOpen(false); };
    const resize = () => setOpen(false);
    document.addEventListener("mousedown", outside, true);
    document.addEventListener("scroll", away, true);
    window.addEventListener("resize", resize);
    return () => {
      document.removeEventListener("mousedown", outside, true);
      document.removeEventListener("scroll", away, true);
      window.removeEventListener("resize", resize);
    };
  }, [open]);

  const models = list?.models ?? [];
  const known = models.find((m) => m.id === value);
  const needle = q.trim().toLowerCase();
  const shown: ApiModel[] = [
    ...(required ? [] : [{ id: "", name: t("pick.default", { name: engineName }) }]),
    ...(value && !known ? [{ id: value, name: t("pick.not_listed") }] : []),
    ...models,
  ].filter((m) => !needle || m.id.toLowerCase().includes(needle) || (m.name ?? "").toLowerCase().includes(needle));
  const pick = (m?: ApiModel) => { if (m) onChange(m.id, models.find((x) => x.id === m.id)); setOpen(false); setQ(""); };
  const key = (e: KeyboardEvent) => {
    if (e.key === "ArrowDown") { e.preventDefault(); setHi((i) => Math.min(i + 1, shown.length - 1)); }
    else if (e.key === "ArrowUp") { e.preventDefault(); setHi((i) => Math.max(i - 1, 0)); }
    else if (e.key === "Enter") { e.preventDefault(); pick(shown[hi]); }
    else if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); setOpen(false); trigger.current?.focus(); }
  };
  const label = value ? (known?.name ? known.name : value) : required ? t("pick.choose") : t("pick.default", { name: engineName });

  return (
    <div class="flex flex-col gap-[5px] relative min-w-0" ref={wrap}>
      <div class="flex gap-[6px] items-center">
        <button
          type="button"
          ref={trigger}
          aria-haspopup="listbox"
          aria-expanded={open}
          onClick={toggle}
          onKeyDown={(e) => { if (e.key === "Escape" && open) { e.preventDefault(); e.stopPropagation(); setOpen(false); } }}
          class={cx(INPUT_CLASS, "flex-1 min-w-0 flex items-center justify-between gap-2 text-left cursor-pointer @container")}
        >
          <span class="flex items-baseline gap-2 flex-1 min-w-0 whitespace-nowrap overflow-hidden">
            <span class="flex-[0_0_auto] max-w-full min-w-0 overflow-hidden text-ellipsis whitespace-nowrap">{label}</span>
            {value && known?.name && (
              <span class="text-text-2 font-mono text-[12px] flex-[0_1_auto] min-w-0 overflow-hidden text-ellipsis whitespace-nowrap @max-[320px]:hidden">
                {value}
              </span>
            )}
          </span>
          <svg
            width="12"
            height="12"
            viewBox="0 0 12 12"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
            class={cx("shrink-0 text-text-3 transition-transform duration-150 ease-ui", open && "rotate-180")}
          >
            <path d="M3 4.5L6 7.5L9 4.5" />
          </svg>
        </button>
        <IconButton
          label={t("pick.sync")}
          disabled={busy}
          onClick={() => sync()}
          class="w-8! h-8!"
        >
          {busy ? <Spinner /> : <Icon name="refresh" size={15} />}
        </IconButton>
      </div>
      {open && (
        <div
          data-menu="model"
          role="listbox"
          style={{ left: pos.left, width: pos.width, ...(pos.up ? { bottom: window.innerHeight - pos.top } : { top: pos.top }) }}
          class="fixed z-[60] p-[6px] max-w-[calc(100vw-16px)] bg-surface rounded-[9px] shadow-pop"
        >
          <input
            ref={search}
            value={q}
            placeholder={t("pick.search", { n: models.length })}
            onInput={(e) => { setQ((e.target as HTMLInputElement).value); setHi(0); }}
            onKeyDown={key}
            class={cx(INPUT_CLASS, "mb-1")}
          />
          <ul ref={listRef} class="m-0 p-0 list-none max-h-[300px] overflow-auto">
            {shown.map((m, i) => (
              <li
                key={m.id || "-"}
                role="option"
                data-hi={i === hi ? "true" : undefined}
                aria-selected={m.id === value}
                onMouseEnter={() => setHi(i)}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => pick(m)}
                class={cx(
                  "flex items-center gap-3 min-h-10 px-[9px] py-1 rounded-[6px] text-[13px] cursor-pointer",
                  i === hi && "bg-surface-2",
                  m.id === value ? "text-accent-fg font-medium" : "text-text",
                )}
              >
                <span class="flex flex-col flex-1 min-w-0 leading-[1.3]">
                  <span class="overflow-hidden text-ellipsis whitespace-nowrap block">{m.name || m.id}</span>
                  {m.id && m.name && <span class="text-text-2 font-mono text-[12px] overflow-hidden text-ellipsis whitespace-nowrap block">{m.id}</span>}
                </span>
                {m.context ? <span class="text-text-2 text-[12px]">{ctxLabel(m.context)}</span> : null}
                {m.id === value && <Icon name="check" size={14} class="shrink-0 text-accent-fg" />}
              </li>
            ))}
            {shown.length === 0 && <li class="flex items-center min-h-10 px-[9px] py-1 text-text-2">{t("pick.none")}</li>}
          </ul>
        </div>
      )}
      {(!quiet || list?.error) && (
        <span class={cx("text-[12px]", list?.error ? "text-bad" : "text-text-2")}>
          {busy && !list ? t("pick.syncing")
            : list?.error ? t(models.length ? "pick.failed" : "pick.failed_none", { e: list.error })
            : list ? t("pick.synced", { n: models.length, when: ago(list.at) })
            : ""}
        </span>
      )}
    </div>
  );
}
