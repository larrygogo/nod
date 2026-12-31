// The models of one engine that take part in the draw, each with a weight and the chance it comes out first
// (src-tauri/src/reviewer/draw.rs does the drawing).
import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { api, enabledEngines, getPath, poolOf, setPath, setPool, type ApiEndpoint, type Config, type PoolModel } from "../api";
import { useStore } from "../store";
import { Icon } from "../icons";
import { t } from "../i18n";
import { INPUT_CLASS, IconButton, InfoTip, LinkButton, Spinner, cx } from "../ui";
import { MODEL_FIELDS, ModelPicker } from "./engine-choice";

/** Where `engine` keeps the model it is set to use. */
export function modelPathOf(c: Config, engine: string): string | null {
  const builtin = Object.entries(MODEL_FIELDS).find(([, e]) => e === engine)?.[0];
  if (builtin) return builtin;
  if (engine === "api") return "review.api.model";
  const i = ((c.review.apis ?? []) as ApiEndpoint[]).findIndex((a) => `api:${a.id}` === engine);
  return i >= 0 ? `review.apis.${i}.model` : null;
}

/** The models of `engine` in the draw, as the drawing sees them: the listed ones with a weight (each once), or else
 *  the one it is set to use, weight 1. */
export function drawOf(c: Config, engine: string): PoolModel[] {
  const out: PoolModel[] = [];
  for (const m of poolOf(c, engine)) if (m.weight > 0 && !out.some((x) => x.model === m.model)) out.push(m);
  if (out.length) return out;
  const path = modelPathOf(c, engine);
  return [{ model: path ? String(getPath(c, path) ?? "") : "", weight: 1 }];
}

/** "38%": how often `w` of `engine` reviews first, against every model of the engines switched on; "" when the engine
 *  is off (it is not drawn at all). */
export function chanceOf(c: Config, engine: string, w: number): string {
  const on = enabledEngines(c);
  if (!on.includes(engine) || w <= 0) return "";
  const total = on.reduce((n, e) => n + drawOf(c, e).reduce((k, m) => k + m.weight, 0), 0);
  if (!total) return "";
  const p = (w / total) * 100;
  return p >= 1 ? `${Math.round(p)}%` : "<1%";
}

/** Keep `list` as the models of `engine` in the draw. One model at weight 1 is what an engine does without a pool:
 *  then only its model setting is written, so the settings file stays as it was. */
export function savePool(c: Config, engine: string, list: PoolModel[]) {
  const path = modelPathOf(c, engine);
  if (list.length === 1 && list[0].weight === 1) {
    setPool(c, engine, [], path);
    if (path) setPath(c, path, list[0].model);
  } else setPool(c, engine, list, path);
}

/** A weight field: whole numbers `min`–100 (min 1 for the last model with a weight, which cannot sit out). A value
 *  below the floor is put back in the field at once, so it never shows a number that is not kept. */
export function WeightInput({ value, onChange, disabled, label, min = 0, title }: {
  value: number; onChange: (n: number) => void; disabled?: boolean; label: string; min?: number; title?: string;
}) {
  return <input class={cx(INPUT_CLASS, "text-right tabular-nums")} type="number" min={min} max={100} value={value} disabled={disabled} aria-label={label} title={title}
    onInput={(e) => {
      const el = e.target as HTMLInputElement;
      if (el.value === "") return; // typing over the number: wait for a digit
      const n = Math.max(min, Math.min(100, Math.round(Number(el.value) || 0)));
      if (String(n) !== el.value) el.value = String(n);
      onChange(n);
    }}
    onBlur={(e) => { const el = e.target as HTMLInputElement; if (el.value === "") el.value = String(value); }} />;
}

/** A manual call belongs to this row, independently of the engine's health and the draw. */
export function ModelTest({ engine, model, endpoint, children }: {
  engine: string; model: string; endpoint?: ApiEndpoint; children?: preact.ComponentChildren;
}) {
  const { draft, cleared } = useStore();
  const run = useRef(0);
  const [result, setResult] = useState<{ ms: number; error?: string } | "pending" | null>(null);
  // A row can be renamed or replaced while the old request is still running.
  useLayoutEffect(() => {
    run.current++;
    setResult(null);
  }, [engine, model, cleared, endpoint?.base_url, endpoint?.protocol, endpoint?.key, endpoint?.params,
    draft.review[engine]?.exe, draft.review.claude, draft.review.claude_config_dir]);
  const test = async () => {
    const id = ++run.current;
    setResult("pending");
    const start = performance.now();
    let error: string | undefined;
    try { await api.testModel(draft, engine, model, cleared); }
    catch (e) { error = String(e); }
    if (id === run.current) setResult({ ms: Math.round(performance.now() - start), error });
  };
  const busy = result === "pending";
  const missing = endpoint && (!model.trim() || !endpoint.base_url?.trim());
  const name = model || t("ov.eng.default_model");
  const title = missing ? t("pool.test_missing") : t("pool.test_help", { model: name });
  return <>
    <div class="flex items-center gap-[2px] h-8">
      <LinkButton small class="w-9 h-7 justify-center" disabled={busy || missing} onClick={test} title={title}
        aria-label={busy ? t("pool.testing", { model: name }) : title} aria-busy={busy}>
        {busy ? <Spinner /> : t("pool.test")}
      </LinkButton>
      {children}
    </div>
    {result && !busy && (
      <div class={cx("col-span-full flex items-center gap-[6px] wrap-anywhere pb-1 text-[12px]", result.error === undefined ? "text-good" : "text-bad")} role="status">
        <Icon name={result.error === undefined ? "check-circle" : "alert"} size={14} />
        {result.error === undefined ? t("pool.test_ok", { ms: result.ms }) : t("pool.test_failed", { ms: result.ms, error: result.error })}
      </div>
    )}
  </>;
}

/** The pool of a command-line engine (Claude Code, Codex, Kimi, Antigravity): one row per model. */
export function ModelPool({ engine, engineName }: { engine: string; engineName: string }) {
  const { draft, edit } = useStore();
  const path = modelPathOf(draft, engine);
  const listed = poolOf(draft, engine);
  const rows: PoolModel[] = listed.length ? listed : [{ model: path ? String(getPath(draft, path) ?? "") : "", weight: 1 }];
  const off = !enabledEngines(draft).includes(engine);
  // at least one model keeps a weight: an engine switched on with every weight at 0 would still review with its own model
  const put = (list: PoolModel[]) => { if (list.some((m) => m.weight > 0)) edit((c) => savePool(c, engine, list)); };
  return (
    <div class="relative col-span-full flex flex-col gap-[6px] min-w-0">
      <span class="text-text-2 text-[12px] font-medium">{t("pool.title")}</span>
      <InfoTip text={t("pool.help")} class="absolute! top-[1px] right-0 ml-0" />
      <div class="grid grid-cols-[minmax(0,1fr)_64px_44px_auto] gap-x-2 gap-y-[6px] items-start">
        <span class="text-text-2 text-[12px]">{t("pick.model")}</span>
        <span class="text-text-2 text-[12px]">{t("pool.weight")}</span>
        <span class="text-text-2 text-[12px]" title={t("pool.chance_help")}>{t("pool.chance")}</span>
        <span />
        {rows.map((r, i) => {
          const last = r.weight > 0 && rows.filter((x) => x.weight > 0).length === 1;
          return (
          <div class="contents" key={`${i}`}>
            <ModelPicker engine={engine} engineName={engineName} value={r.model} quiet
              onChange={(v) => put(rows.map((x, j) => (j === i ? { ...x, model: v } : x)))} />
            <WeightInput value={r.weight} label={t("pool.weight")} min={last ? 1 : 0} title={last ? t("pool.last") : undefined}
              onChange={(w) => put(rows.map((x, j) => (j === i ? { ...x, weight: w } : x)))} />
            <span class={cx("h-[30px] inline-flex items-center justify-end tabular-nums text-[12.5px]", !r.weight && "text-text-2")} title={off ? t("pool.off") : t("pool.chance_help")}>{off ? "—" : chanceOf(draft, engine, r.weight) || "—"}</span>
            <ModelTest engine={engine} model={r.model}>
              {rows.length > 1 && <IconButton icon="trash" label={t("btn.remove")} title={last ? t("pool.last") : t("btn.remove")} disabled={last}
                onClick={() => put(rows.filter((_, j) => j !== i))} />}
            </ModelTest>
          </div>
          );
        })}
      </div>
      <LinkButton small class="gap-1! self-start mt-[2px]" onClick={() => put([...rows, { model: "", weight: 1 }])}><Icon name="plus" size={13} />{t("pool.add")}</LinkButton>
    </div>
  );
}
