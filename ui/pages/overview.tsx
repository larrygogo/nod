// The home pane (right of the review list while nothing is picked): health alerts, waiting items, week chart,
// engine comparison, and the active review pipeline strip.
import type { ApiEndpoint, ApiModel, Row } from "../api";
import { accounts, activeChannels, api, enabledEngines } from "../api";
import { useStore, stateLabel } from "../store";
import { Icon, Tile } from "../icons";
import { ago, cacheLabel, duration, lang, t, tokenCount } from "../i18n";
import { useEffect, useRef, useState } from "preact/hooks";
import { Fragment } from "preact";
import { Banner, Button, CARD_CLASS, Chip, Dialog, IconButton, LinkButton, Note, StatusDot, Switch, cx } from "../ui";
import { SEV, daily, dayStart, engineMetrics, failureReasons, needsYou, type EngineMetric, type FailureGroup } from "../derive";
import { healthOf, usePluginHealth } from "../health";
import { needWhy } from "../components/review-row";

const id = (r: Row) => `${r.account}/${r.key}`;
const short = (key: string) => key.split("/").pop() ?? key;

export function dayLabel(ts: number): string {
  const d = dayStart(ts), today = dayStart(Date.now() / 1000);
  if (d === today) return t("day.today");
  if (d === dayStart(Date.now() / 1000, 1)) return t("day.yesterday");
  return new Date(ts * 1000).toLocaleDateString(lang(), { month: "short", day: "numeric" });
}

const ENGINE_ROW_COLS = "grid-cols-[minmax(0,1fr)_56px_68px_56px_64px_84px] @max-[760px]:grid-cols-[minmax(0,1fr)_62px_52px_60px_58px] @max-[760px]:gap-[10px] @max-[440px]:grid-cols-[repeat(3,minmax(0,1fr))] @max-[440px]:gap-y-[10px] @max-[440px]:p-3";
const ENGINE_ROW_COLS_TOK = "grid-cols-[minmax(0,1fr)_56px_68px_56px_64px_84px_64px] @max-[760px]:grid-cols-[minmax(0,1fr)_60px_44px_54px_50px_52px] @max-[760px]:gap-2 @max-[440px]:grid-cols-[repeat(3,minmax(0,1fr))] @max-[440px]:gap-y-[10px] @max-[440px]:p-3";

export function OverviewPane() {
  const { ov, draft, catalog, go, refresh, loaded } = useStore();
  const engineKey = (pid: string) => `engine:${pid}`;
  const s = ov.status;
  const plugin = (pid: string) => catalog.find((p) => p.id === pid);
  const { health, ready } = usePluginHealth(loaded.config);
  const cfg = loaded.config;
  const on = enabledEngines(cfg);
  const engineBad = (e: string) => healthOf(health[`engine:${e}`]) === "bad";
  const broken = !ready ? [] : Object.entries(health).filter(([, r]) => healthOf(r) === "bad").flatMap(([k, r]) => {
    const bad = r.find((c) => !c.ok)!;
    const pid = k.slice(k.indexOf(":") + 1);
    const forge = k.startsWith("forge:") ? accounts(cfg).find((a) => a.id === pid) : undefined;
    if (!forge && !on.includes(pid)) return [];
    const x = forge ? (plugin(forge.kind)?.name ?? forge.kind) + (accounts(cfg).length > 1 ? ` (${forge.id})` : "") : plugin(pid)?.name ?? pid;
    const covered = !forge && on.some((e) => e !== pid && !engineBad(e));
    const title = forge ? t("ov.broken_forge", { x }) : covered ? t("ov.broken_covered", { x }) : t("ov.broken_engine", { x });
    return [{ k, tone: (covered ? "warn" : "bad") as "bad" | "warn", title, detail: [bad.detail, bad.fix].filter(Boolean).join(t("ov.broken_sep")) }];
  });
  const visibleBroken = s.state === "error" && s.action === "plugins"
    ? broken.filter((b) => !b.k.startsWith("forge:"))
    : broken;
  const visibleBrokenTone = visibleBroken.some((b) => b.tone === "bad") ? "bad" : "warn";
  const forgeIssue = broken.find((b) => b.k.startsWith("forge:"));
  const firstRunIssue = !ov.rows.length
    ? s.state === "error"
      ? { k: forgeIssue?.k ?? (s.action === "settings" || s.action === "plugins" ? s.action : "plugins"), tone: "bad" as const, title: stateLabel(s), detail: forgeIssue?.detail ?? "" }
      : broken[0] ?? null
    : null;
  const channels = activeChannels(draft);
  const activeForges = accounts(draft).filter((a) => a.enabled);
  const chainItem = (key: string, icon: string, name: string, h?: string) => (
    <span
      key={key}
      title={h ? `${name} · ${t(h === "bad" ? "pl.broken" : "pl.attention")}` : name}
      class="inline-flex items-center gap-[6px] p-0 bg-transparent leading-none font-medium"
    >
      <Tile icon={icon} size={16} class="rounded-[4px]" />
      <span class={cx("text-[12.5px] whitespace-nowrap", h === "bad" ? "text-bad" : h === "warn" ? "text-warn" : "text-text-2")}>
        {name}
      </span>
      {h && <Icon name="alert" size={12} class={h === "bad" ? "text-bad" : "text-warn"} />}
    </span>
  );

  return (
    <div
      data-home=""
      class="flex-1 min-h-0 min-w-0 flex flex-col gap-7 px-10 pt-8 pb-12 max-[760px]:px-5 max-[760px]:pt-4 max-[760px]:pb-12 overflow-y-auto gutter-stable @container [&>*]:w-full [&>*]:max-w-[740px]"
    >
      {ov.rows.length === 0 ? null : s.state === "error" && (
        <Banner tone="bad">
          <Icon name="alert" />
          <div class="flex-1 min-w-0">
            <div class="font-semibold text-balance">{stateLabel(s)}</div>
            {s.error && <details><summary>{t("status.detail")}</summary><code class="text-[12px] max-h-[120px] overflow-y-auto">{s.error}</code></details>}
          </div>
          {s.action && <Button kind="primary" small onClick={() => s.action === "settings" || s.action === "plugins" ? go(s.action === "plugins" ? "plugins" : "settings") : api.fix(s.action!)}>{t("btn.fix")}</Button>}
          <Button small icon="refresh" onClick={async () => { await api.restart(); setTimeout(refresh, 600); }}>{t("btn.retry")}</Button>
        </Banner>
      )}

      {ov.rows.length === 0 ? null : visibleBroken.length > 0 && (
        <Banner tone={visibleBrokenTone}>
          <Icon name="alert" />
          <div class="flex-1 min-w-0">
            <div class="font-semibold text-balance">{visibleBroken.map((b) => b.title).join(t("ov.broken_join"))}</div>
            <div class="text-[12px]">{visibleBroken.map((b) => b.detail).join(t("ov.broken_join"))}</div>
          </div>
          <Button kind="primary" small onClick={() => go("plugins", `__plugin:${visibleBroken[0].k}`)}>{t("ov.broken_go")}</Button>
        </Banner>
      )}

      {ov.legacy.length > 0 && <Note>{t("ov.legacy")} {ov.legacy.join("；")}</Note>}

      {ov.rows.length === 0
        ? <FirstRun issue={firstRunIssue} onFix={(key) => key === "settings" ? go("settings") : go("plugins", key === "plugins" ? undefined : `__plugin:${key}`)} onStart={() => go("reviews", "__hand__")} />
        : <Digest />}

      <EngineComparison />

      <section class="flex flex-col gap-2">
        <header class="flex items-center justify-between p-0">
          <div class="inline-flex items-center gap-[7px]">
            <h2 class="text-[13px] font-semibold text-text-3">{t("ov.chain_title")}</h2>
          </div>
        </header>
        <p class="-mt-1 mx-[2px] mb-0 text-text-3 text-[12px] leading-[1.5]">{t("ov.chain_sub")}</p>
        <button
          type="button"
          onClick={() => go("plugins")}
          aria-label={t("nav.plugins")}
          class="self-start flex items-center justify-start flex-wrap gap-[6px] p-[6px] -ml-[6px] border-0 shadow-none bg-transparent rounded-md cursor-pointer text-text-3 text-[12px] hover:bg-surface-2"
        >
          <span class="inline-flex items-center gap-[6px] flex-wrap">
            <span class="inline-flex items-center flex-wrap gap-x-[14px] gap-y-1 min-h-[30px] px-3 py-1 bg-surface-2 border border-border rounded-md">
              {activeForges.map((a, i) => { const p = plugin(a.kind); return chainItem(`${a.id}-${i}`, p?.icon ?? "plugin", p?.name ?? a.kind, healthOf(health[`forge:${a.id}`]) || undefined); })}
            </span>
          </span>
          <span class="inline-flex items-center gap-[6px] flex-wrap">
            <Icon name="arrow-right" size={12} class="text-text-3 shrink-0 mx-[2px]" />
            <span class="inline-flex items-center flex-wrap gap-x-[14px] gap-y-1 min-h-[30px] px-3 py-1 bg-surface-2 border border-border rounded-md">
              {enabledEngines(draft).map((pid) => { const p = plugin(pid); return chainItem(pid, p?.icon ?? "plugin", p?.name ?? pid, healthOf(health[engineKey(pid)]) || undefined); })}
            </span>
          </span>
          <span class="inline-flex items-center gap-[6px] flex-wrap">
            <Icon name="arrow-right" size={12} class="text-text-3 shrink-0 mx-[2px]" />
            <span class="inline-flex items-center flex-wrap gap-x-[14px] gap-y-1 min-h-[30px] px-3 py-1 bg-surface-2 border border-border rounded-md">
              {channels.length > 0 ? channels.map((c, i) => { const p = plugin(c); return chainItem(`${c}-${i}`, p?.icon ?? "plugin", p?.name ?? c); })
                : <span class="inline-flex items-center gap-[6px] text-text-3 font-normal px-1 py-[2px]" title={t("ov.no_channel")}><Icon name="bell" size={16} /></span>}
            </span>
          </span>
        </button>
      </section>
    </div>
  );
}

function FirstRun({ issue, onFix, onStart }: { issue: { k: string; tone: "bad" | "warn"; title: string; detail: string } | null; onFix: (key: string) => void; onStart: () => void }) {
  return (
    <section class="flex flex-col gap-[22px] px-[30px] pt-7 pb-6 max-[760px]:px-5 max-[760px]:pt-[22px] max-[760px]:pb-5 border border-border rounded-[18px] max-[760px]:rounded-[14px] first-run-surface shadow-card">
      <div class="max-w-[620px]">
        <div class="inline-grid place-items-center w-12 h-12 mb-[18px] rounded-[14px] bg-accent-bg text-accent-fg">
          <Icon name="pr" size={28} />
        </div>
        <div class="mb-[6px] text-accent-fg text-[12px] font-semibold tracking-[0.04em]">{t("ov.first_run_label")}</div>
        <h1 class="m-0 text-[28px] max-[760px]:text-[24px] leading-[1.2] tracking-[-0.025em]">{t("ov.first_run_title")}</h1>
        <p class="max-w-[560px] mt-[10px] mb-0 text-text-2 text-[14px] leading-[1.7]">{t("ov.first_run_sub")}</p>
        <div class="flex items-center flex-wrap gap-3 mt-5">
          <Button kind="primary" icon="pr-add" onClick={onStart}>{t("ov.first_run_action")}</Button>
          <span class="text-text-3 font-mono text-[12px]">{t("ov.first_run_example")}</span>
        </div>
      </div>
      {issue ? (
        <div
          class={cx(
            "flex items-start gap-[10px] px-[14px] py-[13px] rounded-[11px] text-[13px] leading-[1.5] border max-[760px]:flex-wrap",
            issue.tone === "warn" ? "border-warn/24 bg-warn-bg" : "border-bad/22 bg-bad-bg",
          )}
        >
          <Icon name="alert" size={18} class={cx("shrink-0 mt-[2px]", issue.tone === "warn" ? "text-warn" : "text-bad")} />
          <div class="flex-1 min-w-0">
            <strong class="block mb-[2px] font-semibold">{t("ov.first_run_fix_label")}</strong>
            <div>{issue.title}</div>
            {issue.detail && <p class="mt-[3px] mb-0 text-text-2">{issue.detail}</p>}
          </div>
          <Button small kind="quiet" class="shrink-0 ml-auto max-[760px]:ml-7" onClick={() => onFix(issue.k)}>{t("ov.first_run_fix")}</Button>
        </div>
      ) : (
        <div class="flex items-center gap-[10px] px-[14px] py-[13px] rounded-[11px] text-[13px] leading-[1.5] text-text-2 bg-[color-mix(in_srgb,var(--surface-2)_72%,transparent)] border border-border">
          <Icon name="check-circle" size={18} class="shrink-0 text-good" />
          <span>{t("ov.first_run_ready")}</span>
        </div>
      )}
    </section>
  );
}

function Digest() {
  const { ov, go } = useStore();
  const needs = ov.rows.filter(needsYou);
  const stale = ov.status.state === "error";
  if (!ov.rows.length) return (
    <section class="flex flex-col items-start gap-3 text-text-3">
      <Icon name="pr" size={28} />
      <div class="flex items-center gap-3 text-[18px] font-semibold tracking-[-0.015em] leading-[1.35] text-text">{t("ov.lead_new")}</div>
      <p class="max-w-[520px] -mt-[2px] mb-[2px] text-text-2 leading-[1.6]">{t("ov.lead_new_sub")}</p>
      <Button kind="primary" icon="pr-add" onClick={() => go("reviews", "__hand__")}>{t("ov.first_review")}</Button>
    </section>
  );
  const tone = needs.length ? "warn" : stale ? "" : "good";
  return (
    <section class="flex flex-col gap-[18px]">
      <div class="flex items-baseline gap-3 text-[18px] font-semibold tracking-[-0.015em] leading-[1.35]">
        {needs.length > 0 ? (
          <>
            <b class="text-[44px] leading-none font-bold tracking-[-0.03em] text-text tabular-nums">{needs.length}</b>
            <span class="text-text-2 font-medium">{t(needs.length === 1 ? "ov.lead_need_one_unit" : "ov.lead_need_unit")}</span>
          </>
        ) : (
          <>
            <Icon name={stale ? "alert" : "check-circle"} size={22} class={cx("self-center", tone === "good" && "text-good")} />
            <span>{t(stale ? "ov.lead_stale" : "ov.lead_clear")}</span>
          </>
        )}
      </div>
      {needs.length > 0 && (
        <div class="flex flex-wrap gap-2">
          {needs.slice(0, 4).map((r) => {
            const [repo, number] = short(r.key).split(/(?=#\d+$)/);
            const { text, hint } = needWhy(r);
            return (
              <Chip
                key={id(r)}
                tone="warn"
                title={`${r.key}\n${hint}`}
                onClick={() => go("reviews", id(r))}
                class="h-[30px] px-3 gap-[7px] text-[13px] inline-grid! grid-cols-[auto_minmax(0,max-content)_minmax(0,1fr)]"
              >
                <StatusDot tone={r.status === "failed" && !r.disputed && !r.manual_review ? "bad" : "warn"} size="xs" />
                <b class="font-mono font-semibold flex whitespace-nowrap">
                  <span class="overflow-hidden text-ellipsis whitespace-nowrap block">{repo}</span>{number}
                </b>
                <span class="text-text-2 overflow-hidden text-ellipsis whitespace-nowrap block">{text}</span>
              </Chip>
            );
          })}
          {needs.length > 4 && (
            <Chip onClick={() => go("reviews", "__filter:needs")} class="h-[30px] px-3 gap-[7px] text-[13px]">
              {t("ov.more_needs", { n: needs.length - 4 })}
            </Chip>
          )}
        </div>
      )}
      <WeekBars rows={ov.rows} />
    </section>
  );
}

function WeekBars({ rows }: { rows: Row[] }) {
  const d = daily(rows, 7);
  const timed = d.reduce((sum, day) => sum + day.timed, 0);
  const seconds = d.reduce((sum, day) => sum + day.seconds, 0);
  const max = Math.max(1, ...d.map((x) => x.approved + x.commented));
  const ok = d.reduce((a, x) => a + x.approved, 0), no = d.reduce((a, x) => a + x.commented, 0);
  const wd = (ts: number) => new Date(ts * 1000).toLocaleDateString(lang(), { weekday: "short" });
  return (
    <figure class="m-0 flex flex-row @max-[440px]:flex-col items-end @max-[440px]:items-stretch justify-start gap-7 @max-[440px]:gap-3" aria-label={t("ov.week_chart")}>
      <div class="grid grid-cols-7 gap-[6px] @max-[440px]:gap-0 w-[300px] @max-[440px]:w-full h-[92px] pb-[2px]">
        {d.map((x, i) => (
          <div key={x.day} class="flex flex-col items-center gap-[5px] min-w-0" title={t("ov.week_tip", { d: dayLabel(x.day), ok: x.approved, no: x.commented })}>
            <div class="flex-1 w-full max-w-4 flex flex-col-reverse gap-[2px]">
              {x.commented > 0 && <span class="block rounded-[3px] min-h-[3px] bg-warn-fill" style={{ height: `${(x.commented / max) * 100}%` }} />}
              {x.approved > 0 && <span class="block rounded-[3px] min-h-[3px] bg-good-fill" style={{ height: `${(x.approved / max) * 100}%` }} />}
              {x.approved + x.commented === 0 && <span class="block h-[2px] bg-border-strong rounded-[1px]" />}
            </div>
            <span class={cx("text-[10.5px] leading-none whitespace-nowrap", i === d.length - 1 ? "text-accent-fg font-semibold" : "text-text-3")}>
              {i === d.length - 1 ? t("day.today") : wd(x.day)}
            </span>
          </div>
        ))}
      </div>
      <figcaption class="flex flex-col items-start gap-[6px] text-[13px] text-text-2 pb-[18px] whitespace-nowrap @max-[440px]:grid @max-[440px]:grid-cols-[repeat(auto-fit,minmax(min(100%,152px),1fr))] @max-[440px]:gap-x-3 @max-[440px]:gap-y-1 @max-[440px]:pb-0">
        <span class="inline-flex items-center gap-[5px]" title={t("ov.legend_ok")}><i class="w-2 h-2 rounded-full bg-good-fill" />{t("ov.legend_ok_n", { n: ok })}</span>
        <span class="inline-flex items-center gap-[5px]" title={t("ov.legend_no")}><i class="w-2 h-2 rounded-full bg-warn-fill" />{t("ov.legend_no_n", { n: no })}</span>
        {timed > 0 && <>
          <span class="inline-flex items-center gap-[5px]" title={t("ov.time_tip", { n: timed })}>{t("ov.time_total", { time: duration(seconds) })}</span>
          <span class="inline-flex items-center gap-[5px]" title={t("ov.time_tip", { n: timed })}>{t("ov.time_avg", { time: duration(Math.round(seconds / timed)) })}</span>
        </>}
      </figcaption>
    </figure>
  );
}

const pct = (a: number, b: number) => (b > 0 ? `${Math.round((a / b) * 100)}%` : "—");

interface ComparePrefs { order: string[]; hidden: string[]; since: number; resets: Record<string, number> }
const PREFS_KEY = "nod.engineCompare";
function loadPrefs(): ComparePrefs {
  try {
    const p = JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}");
    const resets = p.resets && typeof p.resets === "object" ? Object.fromEntries(Object.entries(p.resets).filter(([, v]) => Number(v) > 0).map(([k, v]) => [k, Number(v)])) : {};
    return { order: Array.isArray(p.order) ? p.order : [], hidden: Array.isArray(p.hidden) ? p.hidden : [], since: Number(p.since) || 0, resets };
  } catch { return { order: [], hidden: [], since: 0, resets: {} }; }
}
function savePrefs(p: ComparePrefs) {
  try { localStorage.setItem(PREFS_KEY, JSON.stringify(p)); } catch { /* not kept */ }
}
const modelKey = (engine: string, model: string) => `${engine}|${model}`;
const cutoff = (p: ComparePrefs) => (engine: string, model: string) =>
  Math.max(p.since, p.resets[engine] ?? 0, p.resets[modelKey(engine, model)] ?? 0);
const wasCleared = (p: ComparePrefs, engine: string) =>
  Object.entries(p.resets).some(([k, at]) => (k === engine || k.startsWith(`${engine}|`)) && at > p.since);
function ordered<T>(items: T[], id: (x: T) => string, order: string[]): T[] {
  const at = (x: T) => { const i = order.indexOf(id(x)); return i < 0 ? order.length + items.indexOf(x) : i; };
  return [...items].sort((a, b) => at(a) - at(b));
}
const dateOf = (ts: number) => new Date(ts * 1000).toLocaleDateString(lang(), { month: "long", day: "numeric" });

function useModelName(engines: string[]) {
  const { draft } = useStore();
  const [listed, setListed] = useState<Record<string, ApiModel[]>>({});
  const want = engines.filter((e) => !(e in listed)).join(",");
  useEffect(() => {
    if (!want) return;
    let live = true;
    Promise.all(want.split(",").map((e) => api.engineModelsCached(e).then((l) => [e, l?.models ?? []] as const).catch(() => [e, []] as const)))
      .then((got) => { if (live) setListed((x) => ({ ...x, ...Object.fromEntries(got) })); });
    return () => { live = false; };
  }, [want]);
  const names = new Map<string, string>();
  for (const [e, ms] of Object.entries(listed)) for (const m of ms) if (m.name) names.set(modelKey(e, m.id), m.name);
  for (const a of [draft.review.api, ...((draft.review.apis ?? []) as ApiEndpoint[])] as (ApiEndpoint | undefined)[]) {
    const engine = !a ? "" : a === draft.review.api ? "api" : `api:${a.id}`;
    for (const m of a?.models ?? []) if (m.name) names.set(modelKey(engine, m.id), m.name);
  }
  return (engine: string, model: string) => (model ? names.get(modelKey(engine, model)) ?? model : t("ov.eng.default_model"));
}

const emptyMetric = (engine: string, model: string): EngineMetric => ({
  engine, model, rounds: 0, prs: 0, approved: 0, commented: 0, failed: 0, sev: { high: 0, medium: 0, low: 0, nit: 0 },
  ownFindings: 0, oldFindings: 0, followUps: 0, fixed: 0, heldSettled: 0, overridden: 0, input: 0, cached: 0,
  tokIn: 0, tokOut: 0, metered: 0, complete: 0, completeTokens: 0,
});

function EngineComparison() {
  const { ov, catalog, go } = useStore();
  const [prefs, setPrefs] = useState(loadPrefs);
  const [managing, setManaging] = useState(false);
  const [why, setWhy] = useState<string | null>(null);
  const [open, setOpen] = useState<string[]>([]);
  const everything = engineMetrics(ov.rows);
  const modelName = useModelName(everything.map((m) => m.engine));
  if (everything.length === 0) return null;
  const from = cutoff(prefs);
  const counted = engineMetrics(ov.rows, from);
  const byModel = engineMetrics(ov.rows, from, true);
  const allModels = engineMetrics(ov.rows, 0, true);
  const kept = everything.map((m) => counted.find((x) => x.engine === m.engine) ?? (wasCleared(prefs, m.engine) ? emptyMetric(m.engine, "") : null))
    .filter((m): m is EngineMetric => !!m);
  const metrics = ordered(kept, (m) => m.engine, prefs.order).filter((m) => !prefs.hidden.includes(m.engine));
  const plugin = (pid: string) => catalog.find((p) => p.id === pid);
  const withTokens = allModels.some((m) => m.metered > 0);
  const hiddenN = everything.filter((m) => prefs.hidden.includes(m.engine)).length;
  const anyReset = prefs.since > 0 || Object.keys(prefs.resets).length > 0;
  return (
    <section class="flex flex-col gap-2">
      <header class="flex items-center justify-between p-0">
        <div class="inline-flex items-center gap-[7px]">
          <h2 class="text-[13px] font-semibold text-text-3">{t("ov.engines_title")}</h2>
        </div>
        <span class="inline-flex items-center gap-3 min-w-0">
          {prefs.since > 0 && <span class="text-text-2 text-[12px] overflow-hidden text-ellipsis whitespace-nowrap">{t("ov.eng.since_short", { d: dateOf(prefs.since) })}</span>}
          <IconButton icon="settings" size={15} label={t("ov.eng.manage_title")} onClick={() => setManaging(true)} />
        </span>
      </header>
      {managing && <ManageEngines all={everything.map((m) => m.engine)} models={allModels} modelName={modelName} prefs={prefs} plugin={plugin}
        onClose={(p) => { setManaging(false); if (p) { setPrefs(p); savePrefs(p); } }} />}
      {metrics.length === 0 ? (
        <div class={cx(CARD_CLASS, "px-4 py-[18px] text-center text-text-2 text-[12px]")}>
          {anyReset && counted.length === 0 ? t("ov.eng.none_since", { d: dateOf(Math.max(prefs.since, ...Object.values(prefs.resets))) }) : t("ov.eng.all_hidden", { n: hiddenN })}
        </div>
      ) : (
        <div
          class={cx(CARD_CLASS, "p-1 flex flex-col")}
          onKeyDown={(e) => {
            if (e.key !== "Escape" || !why) return;
            e.preventDefault(); e.stopPropagation();
            (e.currentTarget.querySelector('[data-engine-fail][aria-expanded="true"]') as HTMLElement | null)?.focus();
            setWhy(null);
          }}
        >
          <div
            class={cx(
              "grid gap-3 items-center w-full px-3 pt-[6px] pb-[7px] text-[11.5px] font-medium text-text-3 cursor-default border-b border-border tabular-nums",
              "@max-[440px]:hidden [&>span:not(:first-child)]:text-right [&>span:not(:first-child)]:whitespace-nowrap",
              "[&>span:nth-child(2)]:@max-[760px]:hidden",
              "[&_span[title]]:cursor-help [&_span[title]]:underline [&_span[title]]:decoration-dotted [&_span[title]]:decoration-border-strong [&_span[title]]:underline-offset-[3px]",
              withTokens ? ENGINE_ROW_COLS_TOK : ENGINE_ROW_COLS,
            )}
          >
            <span>{t("ov.eng.col_engine")}</span>
            <span>{t("ov.eng.col_volume")}</span>
            <span title={t("ov.eng.tip_approve")}>{t("ov.eng.col_approve")}</span>
            <span title={t("ov.eng.tip_fix")}>{t("ov.eng.col_fix")}</span>
            <span title={t("ov.eng.tip_override")}>{t("ov.eng.col_override")}</span>
            <span title={t("ov.eng.tip_findings")}>{t("ov.eng.col_findings")}</span>
            {withTokens && <span title={t("ov.eng.tip_tokens")}>{t("ov.eng.col_tokens")}</span>}
          </div>
          {metrics.map((m, idx) => {
            const models = allModels.filter((x) => x.engine === m.engine)
              .map((x) => byModel.find((y) => y.engine === x.engine && y.model === x.model) ?? emptyMetric(x.engine, x.model ?? ""));
            const since = Math.max(prefs.since, prefs.resets[m.engine] ?? 0);
            const reasons = (k: string, model?: string) => why === k &&
              <FailureReasons groups={failureReasons(ov.rows, m.engine, model, from)} onPr={(pr) => go("reviews", pr)} indent={model !== undefined} />;
            const prev = idx > 0 ? metrics[idx - 1] : undefined;
            const prevOpen = prev && open.includes(prev.engine);
            const prevHasWhy = !!prev && (why === prev.engine || (!!prevOpen && allModels.some((x) => x.engine === prev.engine && why === modelKey(x.engine, x.model ?? ""))));
            return (
              <Fragment key={m.engine}>
                <EngineRow
                  m={m}
                  p={plugin(m.engine)}
                  since={since > prefs.since ? since : 0}
                  onClick={() => go("reviews", `__engine:${m.engine}`)}
                  whyOpen={why === m.engine}
                  onWhy={() => setWhy((w) => (w === m.engine ? null : m.engine))}
                  withTokens={withTokens}
                  showDivider={idx > 0 && !prevHasWhy}
                  models={models.length > 1 ? models.length : 0}
                  modelsOpen={open.includes(m.engine)}
                  onModels={() => setOpen((o) => (o.includes(m.engine) ? o.filter((x) => x !== m.engine) : [...o, m.engine]))}
                />
                {reasons(m.engine)}
                {models.length > 1 && open.includes(m.engine) && models.map((x) => {
                  const k = modelKey(x.engine, x.model ?? "");
                  const own = prefs.resets[k] ?? 0;
                  return (
                    <Fragment key={k}>
                      <EngineRow
                        m={x}
                        label={modelName(x.engine, x.model ?? "")}
                        since={own > since ? own : 0}
                        withTokens={withTokens}
                        onClick={() => go("reviews", `__model:${m.engine}\n${x.model ?? ""}`)}
                        whyOpen={why === k}
                        onWhy={() => setWhy((w) => (w === k ? null : k))}
                      />
                      {reasons(k, x.model ?? "")}
                    </Fragment>
                  );
                })}
              </Fragment>
            );
          })}
          {metrics.length > 1 && <TotalRow ms={metrics} withTokens={withTokens} />}
        </div>
      )}
    </section>
  );
}

function ManageEngines({ all, models, modelName, prefs, plugin, onClose }: {
  all: string[]; models: EngineMetric[]; modelName: (engine: string, model: string) => string;
  prefs: ComparePrefs; plugin: (id: string) => { name: string; icon: string } | undefined;
  onClose: (p: ComparePrefs | null) => void;
}) {
  const [order, setOrder] = useState(() => ordered(all, (x) => x, prefs.order));
  const [hidden, setHidden] = useState(prefs.hidden.filter((x) => all.includes(x)));
  const [since, setSince] = useState(prefs.since);
  const [resets, setResets] = useState(prefs.resets);
  const [dragging, setDragging] = useState<string | null>(null);
  const move = (id: string, to: number) => setOrder((o) => {
    const from = o.indexOf(id);
    if (from < 0 || to < 0 || to >= o.length || from === to) return o;
    const n = [...o]; n.splice(from, 1); n.splice(to, 0, id); return n;
  });
  const name = (id: string) => plugin(id)?.name ?? id;
  const now = () => Date.now() / 1000;
  const setReset = (key: string, at: number | undefined) => setResets((r) => {
    const n = { ...r };
    if (at) n[key] = at; else delete n[key];
    return n;
  });
  const reset = (k: string, x: string) => resets[k] !== prefs.resets[k]
    ? <span class="inline-flex items-center gap-2 whitespace-nowrap"><span class="text-text-2 text-[12px]">{resets[k] ? t("ov.eng.cleared", { d: dateOf(resets[k]) }) : t("ov.eng.restored")}</span>
        <LinkButton small onClick={() => setReset(k, prefs.resets[k])}>{t("ov.eng.undo_change")}</LinkButton></span>
    : <span class="inline-flex items-center gap-2 whitespace-nowrap">
        {!!resets[k] && <><span class="text-text-2 text-[12px]">{t("ov.eng.cleared", { d: dateOf(resets[k]) })}</span>
          <LinkButton small aria-label={t("ov.eng.undo_x", { x })} onClick={() => setReset(k, 0)}>{t("ov.eng.undo")}</LinkButton></>}
        <LinkButton small class="whitespace-nowrap text-text-3 hover:text-accent-fg" aria-label={t("ov.eng.clear_x", { x })} onClick={() => setReset(k, now())}>{t("ov.eng.clear")}</LinkButton>
      </span>;
  return (
    <Dialog title={t("ov.eng.manage_title")} onClose={() => onClose(null)}
      footer={<>
        <Button kind="quiet" onClick={() => onClose(null)}>{t("btn.cancel")}</Button>
        <Button kind="primary" onClick={() => onClose({ order, hidden, since, resets })}>{t("btn.save")}</Button>
      </>}>
      <p class="text-text-2 text-[12px] mt-0 mb-3">{t("ov.eng.manage_help")}</p>
      <ol class="list-none m-0 p-0 flex flex-col gap-[6px]">
        {order.map((id, i) => {
          const own = models.filter((m) => m.engine === id);
          const off = hidden.includes(id);
          const isDrag = dragging === id;
          return (
            <li
              key={id}
              data-id={id}
              data-manage-item=""
              class={cx(
                "flex flex-col items-stretch py-2 pl-1 pr-[10px] rounded-[9px] border transition-[background-color,opacity] duration-120",
                isDrag ? "bg-accent-bg border-accent-ring shadow-pop relative z-[1]" : "bg-surface-2 border-transparent",
                off && "[&_img]:opacity-50",
              )}
            >
              <div class="flex items-center gap-[10px]">
                <button
                  type="button"
                  data-manage-grip=""
                  aria-label={t("ov.eng.move", { x: name(id) })}
                  title={t("ov.eng.move_tip")}
                  class={cx(
                    "grid place-items-center w-6 h-7 p-0 border-0 rounded-[6px] bg-transparent text-text-3 touch-none hover:text-text hover:bg-surface-3 focus-visible:text-text focus-visible:bg-surface-3",
                    isDrag ? "cursor-grabbing" : "cursor-grab",
                  )}
                  onPointerDown={(e) => { e.preventDefault(); (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId); setDragging(id); }}
                  onPointerMove={(e) => {
                    if (dragging !== id) return;
                    const over = [...document.querySelectorAll<HTMLElement>("[data-manage-item]")].findIndex((el) => {
                      const r = el.getBoundingClientRect(); return e.clientY >= r.top && e.clientY <= r.bottom;
                    });
                    if (over >= 0) move(id, over);
                  }}
                  onPointerUp={() => setDragging(null)}
                  onPointerCancel={() => setDragging(null)}
                  onKeyDown={(e) => {
                    if (e.key === "ArrowUp" || e.key === "ArrowDown") {
                      e.preventDefault(); move(id, i + (e.key === "ArrowUp" ? -1 : 1));
                      setTimeout(() => (document.querySelectorAll("[data-manage-grip]")[Math.max(0, Math.min(order.length - 1, i + (e.key === "ArrowUp" ? -1 : 1)))] as HTMLElement)?.focus(), 0);
                    }
                  }}
                >
                  <Icon name="grip" size={16} />
                </button>
                <span class={off ? "opacity-50 shrink-0" : "shrink-0"}><Tile icon={plugin(id)?.icon ?? "plugin"} size={20} /></span>
                <span class={cx("flex-1 min-w-0 overflow-hidden text-ellipsis whitespace-nowrap block", off && "opacity-50")}>{name(id)}</span>
                {reset(id, name(id))}
                <Switch on={!off} label={t("ov.eng.show", { x: name(id) })}
                  onChange={(on) => setHidden((h) => on ? h.filter((x) => x !== id) : [...h, id])} />
              </div>
              {own.length > 1 && (
                <ul class="list-none mt-[6px] mb-0 ml-[34px] p-0 flex flex-col">
                  {own.map((m) => {
                    const k = modelKey(id, m.model ?? "");
                    const label = modelName(id, m.model ?? "");
                    return (
                      <li key={k} class="flex items-center gap-[10px] py-[6px] pl-[10px] border-t border-border text-[12.5px]">
                        <span class="flex-1 min-w-0 overflow-hidden text-ellipsis whitespace-nowrap block">{label}</span>
                        <span class="text-text-2 text-[12px] whitespace-nowrap">{t("ov.eng.rounds", { n: m.rounds, prs: m.prs })}</span>
                        {reset(k, `${name(id)} · ${label}`)}
                      </li>
                    );
                  })}
                </ul>
              )}
            </li>
          );
        })}
      </ol>
      <div class="flex items-center gap-3 mt-4 pt-[14px] border-t border-border">
        <div class="flex-1 min-w-0">
          <div class="font-medium mb-[2px]">{t("ov.eng.data")}</div>
          <div class="text-text-2 text-[12px]">
            {since !== prefs.since ? t(since ? "ov.eng.data_reset" : "ov.eng.data_restore")
              : since ? t("ov.eng.data_since", { d: dateOf(since) }) : t("ov.eng.data_all")}
          </div>
        </div>
        {since !== prefs.since
          ? <Button small onClick={() => setSince(prefs.since)}>{t("ov.eng.undo_change")}</Button>
          : <>
              {since > 0 && <Button small onClick={() => setSince(0)}>{t("ov.eng.restore")}</Button>}
              <Button small kind="danger" icon="refresh" onClick={() => setSince(now())}>{t("ov.eng.reset")}</Button>
            </>}
      </div>
    </Dialog>
  );
}

const FEW = 5;

const CELL_CLS =
  "flex flex-col items-end gap-[1px] text-[12.5px] leading-[1.25] text-right " +
  "@max-[440px]:items-start @max-[440px]:text-left " +
  "@max-[440px]:before:content-[attr(data-label)] @max-[440px]:before:block @max-[440px]:before:mb-[2px] @max-[440px]:before:text-[11px] @max-[440px]:before:font-normal @max-[440px]:before:text-text-3 @max-[440px]:before:whitespace-nowrap";

function RateCell({ a, b, tone, label, tip, cases, isModel }: {
  a: number; b: number; tone: string; label: string; tip: string; cases: string; isModel?: boolean;
}) {
  const few = b > 0 && b < FEW;
  const color = few ? "text-text-3 font-normal!" : tone === "good" ? "text-good" : tone === "warn" ? "text-warn" : tone === "bad" ? "text-bad" : "";
  return (
    <span class={CELL_CLS} data-label={label} title={b > 0 ? `${cases}${few ? ` · ${t("ov.eng.few")}` : ""}\n${tip}` : tip}>
      <b class={cx(isModel ? "font-medium" : "font-semibold", color)}>{pct(a, b)}</b>
    </span>
  );
}

function EngineRow({ m, p, label, since, onClick, whyOpen, onWhy, models, modelsOpen, onModels, withTokens, showDivider }: {
  m: EngineMetric; p?: { name: string; icon: string }; label?: string; since?: number; onClick: () => void;
  whyOpen: boolean; onWhy: () => void; models?: number; modelsOpen?: boolean; onModels?: () => void; withTokens: boolean; showDivider?: boolean;
}) {
  const isModel = label !== undefined;
  const decided = m.approved + m.commented;
  const avg = m.rounds > 0 ? (m.ownFindings / m.rounds).toFixed(1) : "—";
  const fixTone = m.followUps < FEW ? "" : m.fixed / m.followUps >= 0.5 ? "good" : m.fixed / m.followUps <= 0.25 ? "warn" : "";
  const ov = m.heldSettled < FEW ? null : m.overridden / m.heldSettled;
  const ovTone = ov === null ? "" : ov >= 0.35 ? "bad" : ov >= 0.15 ? "warn" : "good";
  const totalOwn = Math.max(1, m.ownFindings);
  const sevColors: Record<string, string> = {
    high: "bg-bad-fill",
    medium: "bg-warn-fill",
    low: "bg-[color-mix(in_srgb,var(--busy)_75%,var(--surface))]",
    nit: "bg-border-strong",
  };
  return (
    <div
      onClick={onClick}
      class={cx(
        "relative grid gap-3 items-center w-full px-3 border-0 rounded-sm bg-transparent text-inherit font-sans text-left cursor-pointer tabular-nums hover:bg-surface-2",
        isModel ? "py-[5px]" : "py-[9px]",
        showDivider && "before:content-[''] before:absolute before:top-0 before:left-3 before:right-3 before:h-px before:bg-border hover:before:hidden",
        withTokens ? ENGINE_ROW_COLS_TOK : ENGINE_ROW_COLS,
      )}
    >
      <span
        class={cx(
          "inline-flex items-center flex-wrap gap-x-2 gap-y-[2px] min-w-0 @max-[440px]:col-span-full",
          isModel
            ? "pl-7 font-normal text-text-2 text-[12.5px] relative before:content-[''] before:absolute before:left-[9px] before:top-[-6px] before:bottom-1/2 before:w-[10px] before:border-l before:border-b before:border-border-strong before:rounded-bl-[4px]"
            : "font-medium",
        )}
      >
        {!isModel && <Tile icon={p?.icon ?? "plugin"} size={20} />}
        <span class="flex flex-col gap-[1px] min-w-0 flex-1">
          <button
            type="button"
            onClick={(e) => { e.stopPropagation(); onClick(); }}
            title={`${label ?? p?.name ?? m.engine} · ${t("ov.eng.rounds", { n: m.rounds, prs: m.prs })}`}
            class="block p-0 border-0 rounded-[4px] bg-transparent text-inherit [font:inherit] text-left cursor-pointer min-w-0 max-w-full overflow-visible whitespace-nowrap focus-visible:outline-2 focus-visible:outline-accent focus-visible:outline-offset-[1px]"
          >
            {label ?? p?.name ?? m.engine}
          </button>
          {(!!models || m.failed > 0 || !!since) && (
            <span class="flex flex-wrap items-center gap-x-[10px]">
              {!!models && (
                <button
                  type="button"
                  aria-expanded={!!modelsOpen}
                  onClick={(e) => { e.stopPropagation(); onModels?.(); }}
                  class="inline-flex items-center gap-[2px] px-[2px] -mx-[2px] border-0 rounded-[4px] bg-transparent font-sans text-[11px] font-normal text-text-3 cursor-pointer hover:bg-surface-2 hover:text-text-2 [&_[data-icon]]:transition-transform [&_[data-icon]]:duration-120 aria-expanded:[&_[data-icon]]:rotate-90"
                >
                  {t("ov.eng.models", { n: models })}<Icon name="chevron" size={11} />
                </button>
              )}
              {m.failed > 0 && (
                <button
                  type="button"
                  data-engine-fail=""
                  aria-expanded={whyOpen}
                  onClick={(e) => { e.stopPropagation(); onWhy(); }}
                  class="inline-flex items-center gap-[2px] self-start px-[2px] -mx-[2px] border-0 rounded-[4px] bg-transparent font-sans text-[11px] font-normal text-bad cursor-pointer hover:bg-bad-bg [&_[data-icon]]:transition-transform [&_[data-icon]]:duration-120 aria-expanded:[&_[data-icon]]:rotate-90"
                >
                  {t("ov.eng.failed", { n: m.failed })}<Icon name="chevron" size={11} />
                </button>
              )}
              {!!since && <span class="text-[11px] font-normal text-text-3 whitespace-nowrap">{t("ov.eng.cleared", { d: dateOf(since) })}</span>}
            </span>
          )}
        </span>
      </span>
      <span class={cx(CELL_CLS, "text-text-2 @max-[760px]:hidden @max-[440px]:flex")} data-label={t("ov.eng.col_volume")} title={t("ov.eng.prs", { n: m.prs })}>{t("ov.eng.rounds_n", { n: m.rounds })}</span>
      <RateCell a={m.approved} b={decided} tone="" label={t("ov.eng.col_approve")} tip={t("ov.eng.tip_approve")} cases={`${m.approved}/${decided}`} isModel={isModel} />
      <RateCell a={m.fixed} b={m.followUps} tone={fixTone} label={t("ov.eng.col_fix")} tip={t("ov.eng.tip_fix")} cases={`${m.fixed}/${m.followUps}`} isModel={isModel} />
      <RateCell a={m.overridden} b={m.heldSettled} tone={ovTone} label={t("ov.eng.col_override")} tip={t("ov.eng.tip_override")} cases={t("ov.eng.by_direct", { n: m.overridden, of: m.heldSettled })} isModel={isModel} />
      <span
        class={cx(CELL_CLS, "flex-row! items-center! justify-end! gap-2 @max-[440px]:flex-col! @max-[440px]:items-start! @max-[440px]:gap-0")}
        data-label={t("ov.eng.col_findings")}
        title={`${t("ov.eng.tip_findings")}${m.oldFindings > 0 ? `\n${t("ov.eng.old_noise", { n: m.oldFindings })}` : ""}`}
      >
        <b class={isModel ? "font-medium" : "font-semibold"}>{avg}</b>
        <span class="flex h-[5px] w-9 shrink-0 max-w-[110px] rounded-full overflow-hidden bg-surface-2 gap-[1px] @max-[760px]:hidden" aria-hidden="true">
          {m.ownFindings > 0
            ? SEV.map((s) => m.sev[s] > 0 && <i key={s} class={cx("block h-full", sevColors[s])} style={{ width: `${(m.sev[s] / totalOwn) * 100}%` }} />)
            : <i class="block h-full w-full bg-border" />}
        </span>
      </span>
      {withTokens && <TokenCell m={m} />}
    </div>
  );
}

function TokenCell({ m }: { m: EngineMetric }) {
  const cache = cacheLabel(m.input, m.cached);
  const tip = [
    m.metered > 0 && (m.tokOut > 0
      ? t("ov.eng.tok_split", { in: tokenCount(m.tokIn), out: tokenCount(m.tokOut) })
      : t("ov.eng.tok_in", { in: tokenCount(m.tokIn) })),
    m.complete > 0 && t("ov.eng.tok_avg", { n: tokenCount(Math.round(m.completeTokens / m.complete)), count: m.complete }),
    m.complete < m.metered && t("ov.eng.tok_partial", { n: m.metered - m.complete }),
    m.metered < m.rounds && t("ov.eng.tok_unknown", { n: m.rounds - m.metered }),
    t("ov.eng.tip_tokens"),
  ].filter(Boolean).join("\n");
  return (
    <span class={cx(CELL_CLS, "text-text-2")} data-label={t("ov.eng.col_tokens")} title={tip}>
      {m.metered > 0 ? (m.complete < m.metered ? "≥" : "") + tokenCount(m.tokIn + m.tokOut) : "—"}
      {cache && <small class="text-[11px] text-text-3 whitespace-nowrap">{cache.text}</small>}
    </span>
  );
}

function TotalRow({ ms, withTokens }: { ms: EngineMetric[]; withTokens: boolean }) {
  const sum = (f: (m: EngineMetric) => number) => ms.reduce((a, m) => a + f(m), 0);
  const all = {
    ...emptyMetric("", ""), rounds: sum((m) => m.rounds), input: sum((m) => m.input),
    cached: sum((m) => m.cached), tokIn: sum((m) => m.tokIn), tokOut: sum((m) => m.tokOut), metered: sum((m) => m.metered),
    complete: sum((m) => m.complete), completeTokens: sum((m) => m.completeTokens),
  };
  return (
    <div
      class={cx(
        "grid gap-3 items-center w-full px-3 py-[9px] border-t border-border rounded-none font-medium tabular-nums cursor-default",
        withTokens ? ENGINE_ROW_COLS_TOK : ENGINE_ROW_COLS,
      )}
    >
      <span class="inline-flex items-center gap-2 min-w-0 font-medium @max-[440px]:col-span-full">{t("ov.eng.total")}</span>
      <span class={cx(CELL_CLS, "text-text-2 @max-[760px]:hidden @max-[440px]:flex")} data-label={t("ov.eng.col_volume")}>{t("ov.eng.rounds_n", { n: all.rounds })}</span>
      <span class="@max-[440px]:hidden" /><span class="@max-[440px]:hidden" /><span class="@max-[440px]:hidden" /><span class="@max-[440px]:hidden" />
      {withTokens && <TokenCell m={all} />}
    </div>
  );
}

function FailureReasons({ groups, onPr, indent }: { groups: FailureGroup[]; onPr: (id: string) => void; indent?: boolean }) {
  const [all, setAll] = useState(false);
  const shown = all ? groups : groups.slice(0, 4);
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => { if (all) (list.current?.querySelectorAll(":scope > ul > li")[4]?.querySelector("button") as HTMLElement | null)?.focus(); }, [all]);
  return (
    <div class={cx("mb-[6px] mr-2 py-1 rounded-[8px] bg-surface-2", indent ? "ml-9" : "ml-2")} ref={list}>
      <ul class="list-none m-0 p-0">{shown.map((g) => <FailureLine key={g.cause} g={g} onPr={onPr} />)}</ul>
      {shown.length < groups.length && (
        <LinkButton small class="my-[2px] ml-[60px]" onClick={() => setAll(true)}>
          {t("ov.eng.why_kinds", { n: groups.length - shown.length })}
        </LinkButton>
      )}
    </div>
  );
}

function FailureLine({ g, onPr }: { g: FailureGroup; onPr: (id: string) => void }) {
  const [allPrs, setAllPrs] = useState(false);
  const [texts, setTexts] = useState(false);
  const [full, setFull] = useState(false);
  const prs = allPrs ? g.prs : g.prs.slice(0, 3);
  const meta = useRef<HTMLParagraphElement>(null);
  useEffect(() => { if (allPrs) (meta.current?.querySelectorAll("button")[3] as HTMLElement | undefined)?.focus(); }, [allPrs]);
  const latest = g.latest;
  return (
    <li class="grid grid-cols-[44px_minmax(0,1fr)] gap-2 py-[7px] pr-3 pl-2 border-t border-border first:border-t-0">
      <b class="text-[12.5px] font-semibold text-text text-right tabular-nums">{t("ov.eng.why_n", { n: g.count })}</b>
      <div class="min-w-0">
        <p class="m-0 text-[12.5px] font-medium text-text">{t(`ov.eng.cause.${g.cause}` as "ov.eng.cause.other")}</p>
        <p class="flex flex-wrap items-center gap-x-[10px] gap-y-[2px] mt-[2px] mb-0 text-[11px] text-text-2" ref={meta}>
          <span>{ago(g.last)}</span>
          {prs.map((pr) => (
            <LinkButton key={`${pr.account}/${pr.key}`} small class="text-[11px]! px-[2px]! py-0! -mx-[2px]" title={pr.title} onClick={() => onPr(`${pr.account}/${pr.key}`)}>{short(pr.key)}</LinkButton>
          ))}
          {!allPrs && g.prs.length > 3 && <LinkButton small class="text-[11px]! px-[2px]! py-0! -mx-[2px] text-text-2! font-normal!" onClick={() => setAllPrs(true)}>{t("ov.eng.why_more", { n: g.prs.length - 3 })}</LinkButton>}
          {g.texts.length > 1 && <LinkButton small class="text-[11px]! px-[2px]! py-0! -mx-[2px] text-text-2! font-normal!" aria-expanded={texts} onClick={() => setTexts((x) => !x)}>{t("ov.eng.why_texts", { n: g.texts.length })}</LinkButton>}
        </p>
        {texts
          ? <ul class="list-none mt-1 mb-0 p-0 flex flex-col gap-1">{g.texts.map((x) => (
              <li key={x.text} class="grid grid-cols-[36px_minmax(0,1fr)] gap-[6px] items-baseline">
                <span class="text-[11px] text-text-2 text-right tabular-nums">{t("ov.eng.why_n", { n: x.count })}</span>
                <span class="font-mono text-[11.5px] leading-[1.5] text-text-2 wrap-anywhere select-text">{x.text || t("ov.eng.why_none")}</span>
              </li>
            ))}</ul>
          : <button
              type="button"
              aria-expanded={full}
              onClick={() => setFull((x) => !x)}
              class={cx(
                "w-full mt-1 p-0 border-0 rounded-[4px] bg-transparent text-left cursor-pointer font-mono text-[11.5px] leading-[1.5] text-text-2 wrap-anywhere select-text hover:text-text",
                full ? "block" : "line-clamp-2",
              )}
            >
              {latest || t("ov.eng.why_none")}
            </button>}
      </div>
    </li>
  );
}
