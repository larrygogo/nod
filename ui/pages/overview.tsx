// The home pane (right of the review list while nothing is picked): is it working (and the fix if not), what waits on
// you, the week, the engines compared, and the chain a review runs through.
import type { ApiEndpoint, ApiModel, Row } from "../api";
import { accounts, activeChannels, api, enabledEngines } from "../api";
import { useStore, stateLabel } from "../store";
import { Icon, Tile } from "../icons";
import { ago, cacheLabel, duration, lang, t, tokenCount } from "../i18n";
import { useEffect, useRef, useState } from "preact/hooks";
import { Fragment } from "preact";
import { Button, Dialog, Note, Switch } from "../ui";
import { SEV, daily, dayStart, engineMetrics, failureReasons, needsYou, type EngineMetric, type FailureGroup } from "../derive";
import { healthOf, usePluginHealth } from "../health";
import { needWhy } from "../components/review-row";

const id = (r: Row) => `${r.account}/${r.key}`;
/** "owner/repo#12" → "repo#12": enough to recognise a PR in a short line. */
const short = (key: string) => key.split("/").pop() ?? key;

export function dayLabel(ts: number): string {
  const d = dayStart(ts), today = dayStart(Date.now() / 1000);
  if (d === today) return t("day.today");
  if (d === dayStart(Date.now() / 1000, 1)) return t("day.yesterday");
  return new Date(ts * 1000).toLocaleDateString(lang(), { month: "short", day: "numeric" });
}

/** The right side of the review list while no review is picked: what is wrong (with the fix), what waits on you,
 *  the week, the engines side by side, and the chain a review runs through. */
export function OverviewPane() {
  const { ov, draft, catalog, go, refresh, loaded } = useStore();
  const engineKey = (pid: string) => `engine:${pid}`;
  const s = ov.status;
  const plugin = (pid: string) => catalog.find((p) => p.id === pid);
  // A code host or engine switched on that does not work, said with what it means (decided once every check is back):
  //  - a code host: no review requests come in from that account;
  //  - an engine: reviews it draws go on to another engine switched on, when one of those works; when none does,
  //    reviews fail.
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
  // The worker banner already names the sign-in problem and points to Plugins. Keep the overview from repeating
  // the same GitHub account warning as a second banner, while retaining unrelated engine warnings.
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
    <span class={`chain-item${h ? " " + h : ""}`} key={key} title={h ? `${name} · ${t(h === "bad" ? "pl.broken" : "pl.attention")}` : name}>
      <Tile icon={icon} size={16} /><span class="chain-name">{name}</span>{h && <Icon name="alert" size={12} />}</span>
  );

  return (
    <div class="home scroll">
      {/* Paused needs no banner: the title bar's dot says so and its button resumes. */}
      {ov.rows.length === 0 ? null : s.state === "error" && (
        <div class="banner bad">
          <Icon name="alert" />
          <div class="grow">
            <div class="banner-title">{stateLabel(s)}</div>
            {s.error && <details><summary>{t("status.detail")}</summary><code class="small">{s.error}</code></details>}
          </div>
          {s.action && <Button kind="primary" small onClick={() => s.action === "settings" || s.action === "plugins" ? go(s.action === "plugins" ? "plugins" : "settings") : api.fix(s.action!)}>{t("btn.fix")}</Button>}
          <Button small icon="refresh" onClick={async () => { await api.restart(); setTimeout(refresh, 600); }}>{t("btn.retry")}</Button>
        </div>
      )}

      {ov.rows.length === 0 ? null : visibleBroken.length > 0 && (
        <div class={`banner ${visibleBrokenTone}`}>
          <Icon name="alert" />
          <div class="grow">
            <div class="banner-title">{visibleBroken.map((b) => b.title).join(t("ov.broken_join"))}</div>
            <div class="small">{visibleBroken.map((b) => b.detail).join(t("ov.broken_join"))}</div>
          </div>
          <Button kind="primary" small onClick={() => go("plugins", `__plugin:${visibleBroken[0].k}`)}>{t("ov.broken_go")}</Button>
        </div>
      )}

      {ov.legacy.length > 0 && <Note>{t("ov.legacy")} {ov.legacy.join("；")}</Note>}

      {ov.rows.length === 0
        ? <FirstRun issue={firstRunIssue} onFix={(key) => key === "settings" ? go("settings") : go("plugins", key === "plugins" ? undefined : `__plugin:${key}`)} onStart={() => go("reviews", "__hand__")} />
        : <Digest />}

      <EngineComparison />

      {/* the chain a review runs through, as marks: code hosts → engines (the next takes over when one fails) → channels.
          Titled like the blocks above, so the row of marks reads as "the plugins in use" without hovering. */}
      <section class="block chain-block">
      <header class="block-head"><div class="block-title-row"><h2 class="block-title">{t("ov.chain_title")}</h2></div></header>
      <p class="block-sub">{t("ov.chain_sub")}</p>
      <button class="chain" onClick={() => go("plugins")} aria-label={t("nav.plugins")}>
        {/* three stages; each arrow opens the stage after it, so a wrapped line never ends on a lone arrow */}
        <span class="chain-stage"><span class="chain-group">
          {activeForges.map((a, i) => { const p = plugin(a.kind); return chainItem(`${a.id}-${i}`, p?.icon ?? "plugin", p?.name ?? a.kind, healthOf(health[`forge:${a.id}`]) || undefined); })}
        </span></span>
        <span class="chain-stage">
          <Icon name="arrow-right" size={12} />
          <span class="chain-group">
            {enabledEngines(draft).map((pid) => { const p = plugin(pid); return chainItem(pid, p?.icon ?? "plugin", p?.name ?? pid, healthOf(health[engineKey(pid)]) || undefined); })}
          </span>
        </span>
        <span class="chain-stage">
          <Icon name="arrow-right" size={12} />
          <span class="chain-group">
            {channels.length > 0 ? channels.map((c, i) => { const p = plugin(c); return chainItem(`${c}-${i}`, p?.icon ?? "plugin", p?.name ?? c); })
              : <span class="chain-item muted" title={t("ov.no_channel")}><Icon name="bell" size={16} /></span>}
          </span>
        </span>
      </button>
      </section>
    </div>
  );
}

function FirstRun({ issue, onFix, onStart }: { issue: { k: string; tone: "bad" | "warn"; title: string; detail: string } | null; onFix: (key: string) => void; onStart: () => void }) {
  return (
    <section class="first-run">
      <div class="first-run-main">
        <div class="first-run-icon"><Icon name="pr" size={28} /></div>
        <div class="first-run-eyebrow">{t("ov.first_run_label")}</div>
        <h1>{t("ov.first_run_title")}</h1>
        <p class="first-run-copy">{t("ov.first_run_sub")}</p>
        <div class="first-run-actions">
          <Button kind="primary" icon="pr-add" onClick={onStart}>{t("ov.first_run_action")}</Button>
          <span class="first-run-example mono">{t("ov.first_run_example")}</span>
        </div>
      </div>
      {issue ? (
        <div class={`first-run-issue ${issue.tone}`}>
          <Icon name="alert" size={18} />
          <div class="grow">
            <strong>{t("ov.first_run_fix_label")}</strong>
            <div>{issue.title}</div>
            {issue.detail && <p>{issue.detail}</p>}
          </div>
          <Button small kind="quiet" onClick={() => onFix(issue.k)}>{t("ov.first_run_fix")}</Button>
        </div>
      ) : (
        <div class="first-run-next">
          <Icon name="check-circle" size={18} />
          <span>{t("ov.first_run_ready")}</span>
        </div>
      )}
    </section>
  );
}

/** What waits on you, large, with each one as a chip that opens it; and the last seven days drawn. Reviews in progress
 *  are not repeated here: the list on the left shows them turning. */
function Digest() {
  const { ov, go } = useStore();
  const needs = ov.rows.filter(needsYou);
  // after an error the rows may be stale: do not claim that nothing waits on you
  const stale = ov.status.state === "error";
  if (!ov.rows.length) return (
    <section class="digest empty">
      <Icon name="pr" size={28} />
      <div class="digest-lead">{t("ov.lead_new")}</div>
      <p class="digest-empty-sub">{t("ov.lead_new_sub")}</p>
      <Button kind="primary" icon="pr-add" onClick={() => go("reviews", "__hand__")}>{t("ov.first_review")}</Button>
    </section>
  );
  const tone = needs.length ? "warn" : stale ? "" : "good";
  return (
    <section class="digest">
      <div class={`digest-lead ${tone}`}>
        {needs.length > 0 ? <><b class="digest-n">{needs.length}</b><span>{t(needs.length === 1 ? "ov.lead_need_one_unit" : "ov.lead_need_unit")}</span></>
          : <><Icon name={stale ? "alert" : "check-circle"} size={22} /><span>{t(stale ? "ov.lead_stale" : "ov.lead_clear")}</span></>}
      </div>
      {needs.length > 0 && (
        <div class="digest-chips">
          {needs.slice(0, 4).map((r) => {
            const [repo, number] = short(r.key).split(/(?=#\d+$)/);
            const { text, hint } = needWhy(r);
            return (
              <button key={id(r)} class="chip warn" title={`${r.key}\n${hint}`} onClick={() => go("reviews", id(r))}>
                <span class={`state-dot ${r.status === "failed" && !r.disputed && !r.manual_review ? "bad" : "warn"}`} />
                <b class="mono"><span class="ellipsis">{repo}</span>{number}</b>
                <span class="ellipsis">{text}</span>
              </button>
            );
          })}
          {needs.length > 4 && <button class="chip" onClick={() => go("reviews", "__filter:needs")}>{t("ov.more_needs", { n: needs.length - 4 })}</button>}
        </div>
      )}
      <WeekBars rows={ov.rows} />
    </section>
  );
}

/** Seven columns, one per day: reviews Nod approved (green) under the ones it only commented on (amber); the legend
 *  carries the week's totals. */
function WeekBars({ rows }: { rows: Row[] }) {
  const d = daily(rows, 7);
  const timed = d.reduce((sum, day) => sum + day.timed, 0);
  const seconds = d.reduce((sum, day) => sum + day.seconds, 0);
  const max = Math.max(1, ...d.map((x) => x.approved + x.commented));
  const ok = d.reduce((a, x) => a + x.approved, 0), no = d.reduce((a, x) => a + x.commented, 0);
  // "周一" / "Mon", not the one-letter form: a lone "一" reads as a dash
  const wd = (ts: number) => new Date(ts * 1000).toLocaleDateString(lang(), { weekday: "short" });
  return (
    <figure class="week" aria-label={t("ov.week_chart")}>
      <div class="week-bars">
        {d.map((x, i) => (
          <div class="week-col" title={t("ov.week_tip", { d: dayLabel(x.day), ok: x.approved, no: x.commented })}>
            <div class="week-stack">
              {x.commented > 0 && <span class="seg warn" style={{ height: `${(x.commented / max) * 100}%` }} />}
              {x.approved > 0 && <span class="seg good" style={{ height: `${(x.approved / max) * 100}%` }} />}
              {x.approved + x.commented === 0 && <span class="seg none" />}
            </div>
            <span class={`week-day${i === d.length - 1 ? " today" : ""}`}>{i === d.length - 1 ? t("day.today") : wd(x.day)}</span>
          </div>
        ))}
      </div>
      <figcaption class="week-legend">
        <span title={t("ov.legend_ok")}><i class="good" />{t("ov.legend_ok_n", { n: ok })}</span>
        <span title={t("ov.legend_no")}><i class="warn" />{t("ov.legend_no_n", { n: no })}</span>
        {timed > 0 && <>
          <span title={t("ov.time_tip", { n: timed })}>{t("ov.time_total", { time: duration(seconds) })}</span>
          <span title={t("ov.time_tip", { n: timed })}>{t("ov.time_avg", { time: duration(Math.round(seconds / timed)) })}</span>
        </>}
      </figcaption>
    </figure>
  );
}

const pct = (a: number, b: number) => (b > 0 ? `${Math.round((a / b) * 100)}%` : "—");

/** How the engine comparison is shown, kept on this computer: which engines, in what order, and from when on the
 *  reviews count — for all of them (`since`), one engine (`resets[engine]`) or one model (`resets[engine|model]`);
 *  0 / missing = all reviews. A reset only moves these, no review is deleted. */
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
/** From when on the reviews of `engine` with `model` count: the latest of the resets that cover it. */
const cutoff = (p: ComparePrefs) => (engine: string, model: string) =>
  Math.max(p.since, p.resets[engine] ?? 0, p.resets[modelKey(engine, model)] ?? 0);
/** Whether the stats of `engine`, or of any of its models, were cleared after the last reset of everything. */
const wasCleared = (p: ComparePrefs, engine: string) =>
  Object.entries(p.resets).some(([k, at]) => (k === engine || k.startsWith(`${engine}|`)) && at > p.since);
/** Engines in the order picked; ones not placed yet keep their own order after them. */
function ordered<T>(items: T[], id: (x: T) => string, order: string[]): T[] {
  const at = (x: T) => { const i = order.indexOf(id(x)); return i < 0 ? order.length + items.indexOf(x) : i; };
  return [...items].sort((a, b) => at(a) - at(b));
}
const dateOf = (ts: number) => new Date(ts * 1000).toLocaleDateString(lang(), { month: "long", day: "numeric" });

/** A model as people know it: the name its engine's model list gives it (an API engine's table, or the list last
 *  synced from the engine), or its id; "" = the engine's default. */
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

/** A line with nothing counted yet (a model whose stats were just cleared). */
const emptyMetric = (engine: string, model: string): EngineMetric => ({
  engine, model, rounds: 0, prs: 0, approved: 0, commented: 0, failed: 0, sev: { high: 0, medium: 0, low: 0, nit: 0 },
  ownFindings: 0, oldFindings: 0, followUps: 0, fixed: 0, heldSettled: 0, overridden: 0, input: 0, cached: 0,
  tokIn: 0, tokOut: 0, metered: 0, complete: 0, completeTokens: 0,
});

/** Side-by-side quality comparison across AI engines based on historical review outcomes; an engine that reviewed
 *  with more than one model also shows each model under it. */
function EngineComparison() {
  const { ov, catalog, go } = useStore();
  const [prefs, setPrefs] = useState(loadPrefs);
  const [managing, setManaging] = useState(false);
  // the line whose failures are shown under it: the engine, or modelKey(engine, model) for one of its models
  const [why, setWhy] = useState<string | null>(null);
  // engines whose models are listed under them (folded by default: the engine's line is the comparison)
  const [open, setOpen] = useState<string[]>([]);
  const everything = engineMetrics(ov.rows);
  const modelName = useModelName(everything.map((m) => m.engine));
  if (everything.length === 0) return null;
  const from = cutoff(prefs);
  const counted = engineMetrics(ov.rows, from);
  const byModel = engineMetrics(ov.rows, from, true);
  const allModels = engineMetrics(ov.rows, 0, true);
  // an engine whose stats were cleared (as a whole or model by model) keeps its line (empty, with the date) until new reviews come in; only "hide"
  // takes a line away
  const kept = everything.map((m) => counted.find((x) => x.engine === m.engine) ?? (wasCleared(prefs, m.engine) ? emptyMetric(m.engine, "") : null))
    .filter((m): m is EngineMetric => !!m);
  const metrics = ordered(kept, (m) => m.engine, prefs.order).filter((m) => !prefs.hidden.includes(m.engine));
  const plugin = (pid: string) => catalog.find((p) => p.id === pid);
  // the token column only once some engine said what it used
  const withTokens = allModels.some((m) => m.metered > 0);
  const hiddenN = everything.filter((m) => prefs.hidden.includes(m.engine)).length;
  const anyReset = prefs.since > 0 || Object.keys(prefs.resets).length > 0;
  return (
    <section class="block">
      <header class="block-head">
        <div class="block-title-row">
          <h2 class="block-title">{t("ov.engines_title")}</h2>
        </div>
        <span class="engine-tools">
          {prefs.since > 0 && <span class="muted small">{t("ov.eng.since_short", { d: dateOf(prefs.since) })}</span>}
          <button class="icon-btn" aria-label={t("ov.eng.manage_title")} title={t("ov.eng.manage_title")} onClick={() => setManaging(true)}><Icon name="settings" size={15} /></button>
        </span>
      </header>
      {managing && <ManageEngines all={everything.map((m) => m.engine)} models={allModels} modelName={modelName} prefs={prefs} plugin={plugin}
        onClose={(p) => { setManaging(false); if (p) { setPrefs(p); savePrefs(p); } }} />}
      {metrics.length === 0 ? (
        <div class="engine-card engine-empty muted small">
          {anyReset && counted.length === 0 ? t("ov.eng.none_since", { d: dateOf(Math.max(prefs.since, ...Object.values(prefs.resets))) }) : t("ov.eng.all_hidden", { n: hiddenN })}
        </div>
      ) : <div class={`engine-card${withTokens ? " with-tokens" : ""}`} onKeyDown={(e) => {
        if (e.key !== "Escape" || !why) return;
        e.preventDefault(); e.stopPropagation();
        // focus may sit in the list that is about to go: hand it back to the button that opened it
        (e.currentTarget.querySelector('.engine-fail[aria-expanded="true"]') as HTMLElement | null)?.focus();
        setWhy(null);
      }}>
        <div class="engine-row engine-head">
          <span>{t("ov.eng.col_engine")}</span>
          <span>{t("ov.eng.col_volume")}</span>
          <span title={t("ov.eng.tip_approve")}>{t("ov.eng.col_approve")}</span>
          <span title={t("ov.eng.tip_fix")}>{t("ov.eng.col_fix")}</span>
          <span title={t("ov.eng.tip_override")}>{t("ov.eng.col_override")}</span>
          <span title={t("ov.eng.tip_findings")}>{t("ov.eng.col_findings")}</span>
          {withTokens && <span title={t("ov.eng.tip_tokens")}>{t("ov.eng.col_tokens")}</span>}
        </div>
        {metrics.map((m) => {
          // every model the engine reviewed with, also one whose stats were just cleared (shown empty, with the date)
          const models = allModels.filter((x) => x.engine === m.engine)
            .map((x) => byModel.find((y) => y.engine === x.engine && y.model === x.model) ?? emptyMetric(x.engine, x.model ?? ""));
          const since = Math.max(prefs.since, prefs.resets[m.engine] ?? 0);
          const reasons = (k: string, model?: string) => why === k &&
            <FailureReasons groups={failureReasons(ov.rows, m.engine, model, from)} onPr={(pr) => go("reviews", pr)} />;
          return <Fragment key={m.engine}>
            <EngineRow m={m} p={plugin(m.engine)} since={since > prefs.since ? since : 0} onClick={() => go("reviews", `__engine:${m.engine}`)}
              whyOpen={why === m.engine} onWhy={() => setWhy((w) => (w === m.engine ? null : m.engine))} withTokens={withTokens}
              models={models.length > 1 ? models.length : 0} modelsOpen={open.includes(m.engine)}
              onModels={() => setOpen((o) => (o.includes(m.engine) ? o.filter((x) => x !== m.engine) : [...o, m.engine]))} />
            {reasons(m.engine)}
            {/* one line per model, when there is more than one to compare and they were asked for */}
            {models.length > 1 && open.includes(m.engine) && models.map((x) => {
              const k = modelKey(x.engine, x.model ?? "");
              const own = prefs.resets[k] ?? 0;
              return <Fragment key={k}>
                <EngineRow m={x} label={modelName(x.engine, x.model ?? "")} since={own > since ? own : 0} withTokens={withTokens}
                  onClick={() => go("reviews", `__model:${m.engine}\n${x.model ?? ""}`)} whyOpen={why === k} onWhy={() => setWhy((w) => (w === k ? null : k))} />
                {reasons(k, x.model ?? "")}
              </Fragment>;
            })}
          </Fragment>;
        })}
        {metrics.length > 1 && <TotalRow ms={metrics} withTokens={withTokens} />}
      </div>}
    </section>
  );
}

/** Which engines the comparison shows and in what order (drag, or the arrow keys on the handle), and from when on it
 *  counts: for everything, one engine or one model. Nothing changes until it is saved. */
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
  /** Counted from `at` on (0: every review) — `at` is never a deletion, so any of these can be taken back. */
  const setReset = (key: string, at: number | undefined) => setResets((r) => {
    const n = { ...r };
    if (at) n[key] = at; else delete n[key];
    return n;
  });
  /** Changed since the dialog opened: only "Undo", back to what was saved. Otherwise "Count afresh" — always, so it can
   *  be moved up to now again — and, once it counts from a date, that date and "Restore". */
  const reset = (k: string, x: string) => resets[k] !== prefs.resets[k]
    ? <span class="manage-reset"><span class="muted small">{resets[k] ? t("ov.eng.cleared", { d: dateOf(resets[k]) }) : t("ov.eng.restored")}</span>
        <button class="link small" onClick={() => setReset(k, prefs.resets[k])}>{t("ov.eng.undo_change")}</button></span>
    : <span class="manage-reset">
        {!!resets[k] && <><span class="muted small">{t("ov.eng.cleared", { d: dateOf(resets[k]) })}</span>
          <button class="link small" aria-label={t("ov.eng.undo_x", { x })} onClick={() => setReset(k, 0)}>{t("ov.eng.undo")}</button></>}
        <button class="link small manage-clear" aria-label={t("ov.eng.clear_x", { x })} onClick={() => setReset(k, now())}>{t("ov.eng.clear")}</button>
      </span>;
  return (
    <Dialog title={t("ov.eng.manage_title")} onClose={() => onClose(null)}
      footer={<>
        <Button kind="quiet" onClick={() => onClose(null)}>{t("btn.cancel")}</Button>
        <Button kind="primary" onClick={() => onClose({ order, hidden, since, resets })}>{t("btn.save")}</Button>
      </>}>
      <p class="muted small manage-help">{t("ov.eng.manage_help")}</p>
      <ol class="manage-list">
        {order.map((id, i) => {
          const own = models.filter((m) => m.engine === id);
          return (
          <li key={id} data-id={id} class={`manage-item${dragging === id ? " dragging" : ""}${hidden.includes(id) ? " off" : ""}`}>
            <div class="manage-main">
            {/* pointer events, not HTML drag and drop: the webview's own file drop handling swallows the latter on Windows */}
            <button class="manage-grip" aria-label={t("ov.eng.move", { x: name(id) })} title={t("ov.eng.move_tip")}
              onPointerDown={(e) => { e.preventDefault(); (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId); setDragging(id); }}
              onPointerMove={(e) => {
                if (dragging !== id) return;
                // the row under the pointer takes this one's place
                const over = [...document.querySelectorAll<HTMLElement>(".manage-item")].findIndex((el) => {
                  const r = el.getBoundingClientRect(); return e.clientY >= r.top && e.clientY <= r.bottom;
                });
                if (over >= 0) move(id, over);
              }}
              onPointerUp={() => setDragging(null)} onPointerCancel={() => setDragging(null)}
              onKeyDown={(e) => {
                if (e.key === "ArrowUp" || e.key === "ArrowDown") {
                  e.preventDefault(); move(id, i + (e.key === "ArrowUp" ? -1 : 1));
                  setTimeout(() => (document.querySelectorAll(".manage-grip")[Math.max(0, Math.min(order.length - 1, i + (e.key === "ArrowUp" ? -1 : 1)))] as HTMLElement)?.focus(), 0);
                }
              }}><Icon name="grip" size={16} /></button>
            <Tile icon={plugin(id)?.icon ?? "plugin"} size={20} />
            <span class="grow ellipsis">{name(id)}</span>
            {reset(id, name(id))}
            <Switch on={!hidden.includes(id)} label={t("ov.eng.show", { x: name(id) })}
              onChange={(on) => setHidden((h) => on ? h.filter((x) => x !== id) : [...h, id])} />
            </div>
            {own.length > 1 && <ul class="manage-models">
              {own.map((m) => {
                const k = modelKey(id, m.model ?? "");
                const label = modelName(id, m.model ?? "");
                return <li key={k}><span class="grow ellipsis">{label}</span><span class="muted small">{t("ov.eng.rounds", { n: m.rounds, prs: m.prs })}</span>{reset(k, `${name(id)} · ${label}`)}</li>;
              })}
            </ul>}
          </li>
          );
        })}
      </ol>
      <div class="manage-data">
        <div class="grow">
          <div class="manage-data-title">{t("ov.eng.data")}</div>
          <div class="muted small">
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

/** Fewer cases than this behind a rate: it is shown, quietly and without a colour, as not enough to go on. */
const FEW = 5;

/** A rate in its column: the figure alone, the cases behind it on hover. */
function RateCell({ a, b, tone, label, tip, cases }: { a: number; b: number; tone: string; label: string; tip: string; cases: string }) {
  const few = b > 0 && b < FEW;
  return (
    <span class={`engine-cell${few ? " few" : tone}`} data-label={label} title={b > 0 ? `${cases}${few ? ` · ${t("ov.eng.few")}` : ""}\n${tip}` : tip}>
      <b>{pct(a, b)}</b>
    </span>
  );
}

/** One engine — or, with `label`, one of its models, drawn under it. `since`: counted only from then (a reset of this
 *  line alone). */
function EngineRow({ m, p, label, since, onClick, whyOpen, onWhy, models, modelsOpen, onModels, withTokens }: {
  m: EngineMetric; p?: { name: string; icon: string }; label?: string; since?: number; onClick: () => void;
  whyOpen: boolean; onWhy: () => void; models?: number; modelsOpen?: boolean; onModels?: () => void; withTokens: boolean;
}) {
  const decided = m.approved + m.commented;
  const avg = m.rounds > 0 ? (m.ownFindings / m.rounds).toFixed(1) : "—";
  // a colour only once there are enough cases behind the rate
  const fixTone = m.followUps < FEW ? "" : m.fixed / m.followUps >= 0.5 ? " good" : m.fixed / m.followUps <= 0.25 ? " warn" : "";
  const ov = m.heldSettled < FEW ? null : m.overridden / m.heldSettled;
  const ovTone = ov === null ? "" : ov >= 0.35 ? " bad" : ov >= 0.15 ? " warn" : " good";
  const totalOwn = Math.max(1, m.ownFindings);
  return (
    // The whole line opens the engine's reviews; the name is that same action as a real button, for the keyboard, and
    // the buttons under it (its models, its failures) are buttons of their own (a button cannot hold another).
    <div class={`engine-row${label !== undefined ? " engine-model" : ""}${whyOpen ? " why-open" : ""}`} onClick={onClick}>
      <span class="engine-name">
        {label === undefined && <Tile icon={p?.icon ?? "plugin"} size={20} />}
        <span class="engine-who">
          <button class="engine-open" title={`${label ?? p?.name ?? m.engine} · ${t("ov.eng.rounds", { n: m.rounds, prs: m.prs })}`} onClick={(e) => { e.stopPropagation(); onClick(); }}>{label ?? p?.name ?? m.engine}</button>
          {(!!models || m.failed > 0 || !!since) && <span class="engine-meta">
            {!!models && <button class="engine-models" aria-expanded={!!modelsOpen} onClick={(e) => { e.stopPropagation(); onModels?.(); }}>
              {t("ov.eng.models", { n: models })}<Icon name="chevron" size={11} />
            </button>}
            {m.failed > 0 && <button class="engine-fail" aria-expanded={whyOpen} onClick={(e) => { e.stopPropagation(); onWhy(); }}>
              {t("ov.eng.failed", { n: m.failed })}<Icon name="chevron" size={11} />
            </button>}
            {!!since && <span class="engine-since">{t("ov.eng.cleared", { d: dateOf(since) })}</span>}
          </span>}
        </span>
      </span>
      <span class="engine-cell dim" data-label={t("ov.eng.col_volume")} title={t("ov.eng.prs", { n: m.prs })}>{t("ov.eng.rounds_n", { n: m.rounds })}</span>
      <RateCell a={m.approved} b={decided} tone="" label={t("ov.eng.col_approve")} tip={t("ov.eng.tip_approve")} cases={`${m.approved}/${decided}`} />
      <RateCell a={m.fixed} b={m.followUps} tone={fixTone}
        label={t("ov.eng.col_fix")} tip={t("ov.eng.tip_fix")} cases={`${m.fixed}/${m.followUps}`} />
      <RateCell a={m.overridden} b={m.heldSettled} tone={ovTone}
        label={t("ov.eng.col_override")} tip={t("ov.eng.tip_override")} cases={t("ov.eng.by_direct", { n: m.overridden, of: m.heldSettled })} />
      <span class="engine-cell engine-find" data-label={t("ov.eng.col_findings")}
        title={`${t("ov.eng.tip_findings")}${m.oldFindings > 0 ? `\n${t("ov.eng.old_noise", { n: m.oldFindings })}` : ""}`}>
        <b>{avg}</b>
        <span class="sev-bar" aria-hidden="true">
          {m.ownFindings > 0
            ? SEV.map((s) => m.sev[s] > 0 && <i key={s} class={s} style={{ width: `${(m.sev[s] / totalOwn) * 100}%` }} />)
            : <i class="none" />}
        </span>
      </span>
      {withTokens && <TokenCell m={m} />}
    </div>
  );
}

/** The tokens a line used, input and output together, with the share its endpoint read from the prompt cache under
 *  it; the split and the rounds that never said what they used are on hover. */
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
    <span class="engine-cell dim engine-tok" data-label={t("ov.eng.col_tokens")} title={tip}>
      {m.metered > 0 ? (m.complete < m.metered ? "≥" : "") + tokenCount(m.tokIn + m.tokOut) : "—"}
      {cache && <small>{cache.text}</small>}
    </span>
  );
}

/** All the lines shown, added up: how many rounds and how many tokens. */
function TotalRow({ ms, withTokens }: { ms: EngineMetric[]; withTokens: boolean }) {
  const sum = (f: (m: EngineMetric) => number) => ms.reduce((a, m) => a + f(m), 0);
  const all = {
    ...emptyMetric("", ""), rounds: sum((m) => m.rounds), input: sum((m) => m.input),
    cached: sum((m) => m.cached), tokIn: sum((m) => m.tokIn), tokOut: sum((m) => m.tokOut), metered: sum((m) => m.metered),
    complete: sum((m) => m.complete), completeTokens: sum((m) => m.completeTokens),
  };
  return (
    <div class="engine-row engine-total">
      <span class="engine-name">{t("ov.eng.total")}</span>
      <span class="engine-cell dim" data-label={t("ov.eng.col_volume")}>{t("ov.eng.rounds_n", { n: all.rounds })}</span>
      <span /><span /><span /><span />
      {withTokens && <TokenCell m={all} />}
    </div>
  );
}

/** Why one line failed, under it: one row per kind of trouble (a short fixed list, however many messages there were),
 *  the most frequent first; four at most, the rest behind "+N more kinds". */
function FailureReasons({ groups, onPr }: { groups: FailureGroup[]; onPr: (id: string) => void }) {
  const [all, setAll] = useState(false);
  const shown = all ? groups : groups.slice(0, 4);
  // "+N more kinds" goes away once pressed: the keyboard goes on to the first kind it brought in
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => { if (all) (list.current?.querySelectorAll(":scope > ul > li")[4]?.querySelector("button") as HTMLElement | null)?.focus(); }, [all]);
  return (
    <div class="engine-why" ref={list}>
      <ul>{shown.map((g) => <FailureLine key={g.cause} g={g} onPr={onPr} />)}</ul>
      {shown.length < groups.length &&
        <button class="link small engine-why-rest" onClick={() => setAll(true)}>{t("ov.eng.why_kinds", { n: groups.length - shown.length })}</button>}
    </div>
  );
}

/** One kind: what it is, how often and when last, the PRs (three, the rest behind "+N more"), and what the engine
 *  said the last time, in two lines (pressed: all of it); every distinct message, when there were several, behind
 *  their count. */
function FailureLine({ g, onPr }: { g: FailureGroup; onPr: (id: string) => void }) {
  const [allPrs, setAllPrs] = useState(false);
  const [texts, setTexts] = useState(false);
  const [full, setFull] = useState(false);
  const prs = allPrs ? g.prs : g.prs.slice(0, 3);
  // "+N more" goes away once pressed: keep the keyboard where it was, on the first PR it brought in
  const meta = useRef<HTMLParagraphElement>(null);
  useEffect(() => { if (allPrs) (meta.current?.querySelectorAll("button")[3] as HTMLElement | undefined)?.focus(); }, [allPrs]);
  const latest = g.latest;
  return (
    <li>
      <b class="engine-why-n">{t("ov.eng.why_n", { n: g.count })}</b>
      <div class="engine-why-body">
        <p class="engine-why-cause">{t(`ov.eng.cause.${g.cause}` as "ov.eng.cause.other")}</p>
        <p class="engine-why-meta" ref={meta}>
          <span>{ago(g.last)}</span>
          {prs.map((pr) => (
            <button key={`${pr.account}/${pr.key}`} class="link small" title={pr.title} onClick={() => onPr(`${pr.account}/${pr.key}`)}>{short(pr.key)}</button>
          ))}
          {!allPrs && g.prs.length > 3 && <button class="link small engine-why-more" onClick={() => setAllPrs(true)}>{t("ov.eng.why_more", { n: g.prs.length - 3 })}</button>}
          {g.texts.length > 1 && <button class="link small engine-why-more" aria-expanded={texts} onClick={() => setTexts((x) => !x)}>{t("ov.eng.why_texts", { n: g.texts.length })}</button>}
        </p>
        {texts
          ? <ul class="engine-why-texts">{g.texts.map((x) => <li key={x.text}><span class="engine-why-tn">{t("ov.eng.why_n", { n: x.count })}</span><span class="engine-why-text">{x.text || t("ov.eng.why_none")}</span></li>)}</ul>
          : <button class={`engine-why-text engine-why-latest${full ? "" : " clamp"}`} aria-expanded={full} onClick={() => setFull((x) => !x)}>
              {latest || t("ov.eng.why_none")}
            </button>}
      </div>
    </li>
  );
}
