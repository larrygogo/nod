// The models of one engine that take part in the draw, each with a weight and the chance it comes out first
// (src-tauri/src/reviewer/draw.rs does the drawing).
import { enabledEngines, getPath, poolOf, setPath, setPool, type ApiEndpoint, type Config, type PoolModel } from "../api";
import { useStore } from "../store";
import { Icon } from "../icons";
import { t } from "../i18n";
import { InfoTip, TextInput } from "../ui";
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

/** A weight field: whole numbers 0–100. */
export function WeightInput({ value, onChange, disabled, label }: { value: number; onChange: (n: number) => void; disabled?: boolean; label: string }) {
  return <TextInput type="number" value={value} disabled={disabled} aria-label={label}
    onInput={(v) => onChange(Math.max(0, Math.min(100, Math.round(Number(v) || 0))))} />;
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
    <div class="field pool">
      <span class="field-label">{t("pool.title")}</span>
      <InfoTip text={t("pool.help")} />
      <div class="pool-grid">
        <span class="muted small">{t("pick.model")}</span>
        <span class="muted small">{t("pool.weight")}</span>
        <span class="muted small" title={t("pool.chance_help")}>{t("pool.chance")}</span>
        <span />
        {rows.map((r, i) => (
          <div class="pool-row" key={`${i}`}>
            <ModelPicker engine={engine} engineName={engineName} value={r.model} quiet
              onChange={(v) => put(rows.map((x, j) => (j === i ? { ...x, model: v } : x)))} />
            <WeightInput value={r.weight} label={t("pool.weight")} onChange={(w) => put(rows.map((x, j) => (j === i ? { ...x, weight: w } : x)))} />
            <span class={`pool-chance${r.weight ? "" : " muted"}`} title={off ? t("pool.off") : t("pool.chance_help")}>{off ? "—" : chanceOf(draft, engine, r.weight) || "—"}</span>
            {rows.length > 1
              ? <button class="icon-btn" aria-label={t("btn.remove")} title={t("btn.remove")} onClick={() => put(rows.filter((_, j) => j !== i))}><Icon name="trash" /></button>
              : <span />}
          </div>
        ))}
      </div>
      <button class="link small api-add-model" onClick={() => put([...rows, { model: "", weight: 1 }])}><Icon name="plus" size={13} />{t("pool.add")}</button>
    </div>
  );
}
