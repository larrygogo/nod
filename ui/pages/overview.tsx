// Overview: is it working (and the fix if not); one sentence on whether anything waits on you and what Nod did this
// week, with the week drawn next to it; then the latest reviews by day, newest first, flagged in place.
import type { Row } from "../api";
import { accounts, activeChannels, api, enabledEngines } from "../api";
import { useStore, stateLabel } from "../store";
import { Icon, Tile } from "../icons";
import { ago, lang, t, type Key } from "../i18n";
import { useState } from "preact/hooks";
import { Button, Dialog, Note, Switch } from "../ui";
import { SEV, daily, dayStart, engineMetrics, needsYou, week, type EngineMetric } from "../derive";
import { ReviewRow } from "../components/review-row";
import { healthOf, usePluginHealth } from "../health";

/** Why a review waits on you, in words: Nod could not finish it, or it commented and did not approve (the first
 *  blocking reason says why), or an earlier approval still stands over a commit that did not pass. */
export function needWhy(r: Row): { text: string; hint: string } {
  if (r.status === "failed") return { text: t("ov.need_failed"), hint: t("ov.need_failed_hint") };
  if (r.earlier_approved) return { text: t("ov.need_stale"), hint: t("ov.need_stale_hint") + " " + r.reasons.join("；") };
  return {
    text: r.reasons[0] ?? t("ov.need_comment"),
    hint: r.reasons.length ? t("ov.need_comment_hint") + " " + r.reasons.join("；") : t("ov.need_comment_hint"),
  };
}

const id = (r: Row) => `${r.account}/${r.key}`;
/** "owner/repo#12" → "repo#12": enough to recognise a PR in a short line. */
const short = (key: string) => key.split("/").pop() ?? key;

export function dayLabel(ts: number): string {
  const d = dayStart(ts), today = dayStart(Date.now() / 1000);
  if (d === today) return t("day.today");
  if (d === dayStart(Date.now() / 1000, 1)) return t("day.yesterday");
  return new Date(ts * 1000).toLocaleDateString(lang(), { month: "short", day: "numeric" });
}

export function OverviewPage() {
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
  const brokenTone = broken.some((b) => b.tone === "bad") ? "bad" : "warn";
  const channels = activeChannels(draft);
  const problem = s.state === "error" || s.state === "paused";

  // One list, newest first, by day: rows that need you are flagged in place, never pinned above newer reviews.
  const latest = ov.rows.slice(0, 12);
  const groups: { label: string; rows: Row[] }[] = [];
  for (const r of latest) {
    const label = dayLabel(r.at);
    if (groups[groups.length - 1]?.label === label) groups[groups.length - 1].rows.push(r);
    else groups.push({ label, rows: [r] });
  }

  const activeForges = accounts(draft).filter((a) => a.enabled);

  return (
    <div class="page overview-page">
      <div class="page-inner">
        <header class="page-head">
          <div>
            <h1>{t("ov.title")}</h1>
            <div class={`status-line ${s.state}`}>
              <span class="dot" /><span>{problem ? t(`state.${s.state}` as Key) : stateLabel(s)}</span>
              {s.state !== "error" && <span class="muted">· {t("status.last_poll", { t: ago(s.last_poll) })}</span>}
            </div>
          </div>
          <Button icon="pr-add" onClick={() => go("reviews", "__hand__")}>{t("btn.by_hand")}</Button>
        </header>

        {/* Paused needs no banner: the status line says so, and the title bar's status button resumes. */}
        {s.state === "error" && (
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

        {broken.length > 0 && (
          <div class={`banner ${brokenTone}`}>
            <Icon name="alert" />
            <div class="grow">
              <div class="banner-title">{broken.map((b) => b.title).join(t("ov.broken_join"))}</div>
              <div class="small">{broken.map((b) => b.detail).join(t("ov.broken_join"))}</div>
            </div>
            <Button kind="primary" small onClick={() => go("plugins", `__plugin:${broken[0].k}`)}>{t("ov.broken_go")}</Button>
          </div>
        )}

        {ov.legacy.length > 0 && <Note>{t("ov.legacy")} {ov.legacy.join("；")}</Note>}

        <Digest />

        <div class="chain">
          <div class="chain-stages">
            <div class="chain-stage">
              {activeForges.map((a, i) => {
                const p = plugin(a.kind);
                const h = healthOf(health[`forge:${a.id}`]);
                return <span class={`chain-item${h ? " " + h : ""}`} key={`${a.id}-${i}`} title={h ? t(h === "bad" ? "pl.broken" : "pl.attention") : undefined}>
                  <Tile icon={p?.icon ?? "plugin"} size={16} /><span>{p?.name ?? a.kind}</span>{h && <Icon name="alert" size={12} />}</span>;
              })}
            </div>
            <Icon name="arrow-right" size={12} />
            <div class="chain-stage">
              {/* every engine switched on: each review draws one, the next takes over when it fails */}
              {enabledEngines(draft).map((pid) => {
                const p = plugin(pid);
                const h = healthOf(health[engineKey(pid)]);
                return <span class={`chain-item${h ? " " + h : ""}`} key={pid} title={h ? t(h === "bad" ? "pl.broken" : "pl.attention") : undefined}>
                  <Tile icon={p?.icon ?? "plugin"} size={16} /><span>{p?.name ?? pid}</span>{h && <Icon name="alert" size={12} />}</span>;
              })}
            </div>
            <Icon name="arrow-right" size={12} />
            <div class="chain-stage">
              {channels.length > 0 ? channels.map((c, i) => {
                const p = plugin(c);
                return <span class="chain-item" key={`${c}-${i}`}><Tile icon={p?.icon ?? "plugin"} size={16} /><span>{p?.name ?? c}</span></span>;
              }) : <span class="chain-item muted">{t("ov.no_channel")}</span>}
            </div>
          </div>
          <button class="link small chain-edit" onClick={() => go("plugins")}>{t("ov.change")}<Icon name="chevron" size={13} /></button>
        </div>

        <EngineComparison />

        {groups.map((g, i) => (
          <section class="block" key={g.label}>
            <header class="block-head">
              <div class="block-title-row">
                <h2 class="block-title">{g.label}</h2>
                <span class="block-count">{g.rows.length}</span>
              </div>
              {i === 0 && <button class="link small" onClick={() => go("reviews")}>{t("btn.all_reviews")} <Icon name="chevron" size={13} /></button>}
            </header>
            <div class="list-card">{g.rows.map((r) => <ReviewRow key={id(r)} r={r} flag={needsYou(r) ? needWhy(r) : undefined} onClick={() => go("reviews", id(r))} />)}</div>
          </section>
        ))}
      </div>
    </div>
  );
}

/** The first thing on the page: does anything wait on you (and which), what is happening now, and the week in one
 *  sentence with the days drawn next to it. */
function Digest() {
  const { ov, go } = useStore();
  const needs = ov.rows.filter(needsYou);
  const reviewing = ov.rows.filter((r) => r.status === "reviewing" || r.status === "queued");
  // after an error the rows may be stale: do not claim that nothing waits on you
  const stale = ov.status.state === "error";
  const ci = ov.rows.filter((r) => r.status === "awaiting_ci");
  const w = week(ov.rows);
  // English needs the singular for one; Chinese counts the same either way
  const n = (k: number, one: string, many: string) => (lang() === "en" ? `${k} ${k === 1 ? one : many}` : String(k));
  // two clauses that wrap between each other, never leaving two characters alone on the last line
  const sentence = !w.prs ? t("ov.week_none") : <>
    <span class="clause">{t("ov.week", { prs: n(w.prs, "PR", "PRs"), rounds: n(w.rounds, "round", "rounds") })}</span>
    <span class="clause">{t("ov.week_ok", { ok: w.approved }) + (w.held ? t("ov.week_held", { n: w.held }) : "") + t("ov.week_end")}</span>
  </>;
  const lead = !ov.rows.length ? t("ov.lead_new") : needs.length ? t(needs.length === 1 ? "ov.lead_need_one" : "ov.lead_need", { n: needs.length })
    : stale ? t("ov.lead_stale") : t("ov.lead_clear");
  const tone = !ov.rows.length || (stale && !needs.length) ? "" : needs.length ? "warn" : "good";
  return (
    <section class="digest">
      <div class="digest-main grow">
        <div class={`digest-lead ${tone}`}>
          <span class={`digest-icon ${tone || "neutral"}`}>
            <Icon name={!ov.rows.length ? "pr" : needs.length ? "inbox" : stale ? "alert" : "check-circle"} size={16} />
          </span>
          <span>{lead}</span>
        </div>
        <p class="digest-sub">{ov.rows.length ? sentence : t("ov.lead_new_sub")}</p>
        {!ov.rows.length && <div class="digest-chips"><Button small kind="primary" icon="pr-add" onClick={() => go("reviews", "__hand__")}>{t("ov.first_review")}</Button></div>}
        {(needs.length > 0 || reviewing.length > 0 || ci.length > 0) && (
          <div class="digest-chips">
            {needs.slice(0, 3).map((r) => (
              <button key={id(r)} class="chip warn" title={needWhy(r).hint} onClick={() => go("reviews", id(r))}>
                <b class="mono">{short(r.key)}</b><span class="ellipsis">{needWhy(r).text}</span>
              </button>
            ))}
            {needs.length > 3 && <button class="chip" onClick={() => go("reviews", "__filter:needs")}>{t("ov.more_needs", { n: needs.length - 3 })}</button>}
            {reviewing.slice(0, 2).map((r) => (
              <button key={id(r)} class="chip busy" onClick={() => go("reviews", id(r))}><span class="spinner" />
                <span class="ellipsis">{t(r.status === "queued" ? "ov.now_queued" : "ov.now_reviewing", { k: short(r.key) })}</span></button>
            ))}
            {reviewing.length > 2 && <button class="chip busy" onClick={() => go("reviews", "__filter:active")}><span class="ellipsis">{t("ov.more_active", { n: reviewing.length - 2 })}</span></button>}
            {ci.length > 0 && <button class="chip busy" onClick={() => go("reviews", id(ci[0]))}><Icon name="check" size={12} />
              <span class="ellipsis">{t("ov.now_ci", { n: ci.length })}</span></button>}
          </div>
        )}
      </div>
      {ov.rows.length > 0 && <WeekBars rows={ov.rows} />}
    </section>
  );
}

/** Seven columns, one per day: reviews Nod approved (green) under the ones it only commented on (amber). */
function WeekBars({ rows }: { rows: Row[] }) {
  const d = daily(rows, 7);
  const max = Math.max(1, ...d.map((x) => x.approved + x.commented));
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
            <span class={`week-day${i === d.length - 1 ? " today" : ""}`}>{wd(x.day)}</span>
          </div>
        ))}
      </div>
      <figcaption class="week-legend">
        <span><i class="good" />{t("ov.legend_ok")}</span><span><i class="warn" />{t("ov.legend_no")}</span>
      </figcaption>
    </figure>
  );
}

const pct = (a: number, b: number) => (b > 0 ? `${Math.round((a / b) * 100)}%` : "—");

/** How the engine comparison is shown, kept on this computer: which engines, in what order, and from when on the
 *  reviews count (0 = all of them; a reset only moves this, no review is deleted). */
interface ComparePrefs { order: string[]; hidden: string[]; since: number }
const PREFS_KEY = "nod.engineCompare";
function loadPrefs(): ComparePrefs {
  try {
    const p = JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}");
    return { order: Array.isArray(p.order) ? p.order : [], hidden: Array.isArray(p.hidden) ? p.hidden : [], since: Number(p.since) || 0 };
  } catch { return { order: [], hidden: [], since: 0 }; }
}
function savePrefs(p: ComparePrefs) {
  try { localStorage.setItem(PREFS_KEY, JSON.stringify(p)); } catch { /* not kept */ }
}
/** Engines in the order picked; ones not placed yet keep their own order after them. */
function ordered<T>(items: T[], id: (x: T) => string, order: string[]): T[] {
  const at = (x: T) => { const i = order.indexOf(id(x)); return i < 0 ? order.length + items.indexOf(x) : i; };
  return [...items].sort((a, b) => at(a) - at(b));
}
const dateOf = (ts: number) => new Date(ts * 1000).toLocaleDateString(lang(), { month: "long", day: "numeric" });

/** Side-by-side quality comparison across AI engines based on historical review outcomes. */
function EngineComparison() {
  const { ov, catalog, go } = useStore();
  const [prefs, setPrefs] = useState(loadPrefs);
  const [managing, setManaging] = useState(false);
  const everything = engineMetrics(ov.rows);
  if (everything.length === 0) return null;
  const counted = prefs.since ? engineMetrics(ov.rows, prefs.since) : everything;
  const metrics = ordered(counted, (m) => m.engine, prefs.order).filter((m) => !prefs.hidden.includes(m.engine));
  const plugin = (pid: string) => catalog.find((p) => p.id === pid);
  const hiddenN = everything.filter((m) => prefs.hidden.includes(m.engine)).length;
  return (
    <section class="block">
      <header class="block-head">
        <div class="block-title-row">
          <h2 class="block-title">{t("ov.engines_title")}</h2>
          <span class="block-count">{metrics.length}</span>
        </div>
        <span class="engine-tools">
          <span class="muted small">{prefs.since ? t("ov.eng.since", { d: dateOf(prefs.since) }) : t("ov.engines_sub")}</span>
          <button class="link small" onClick={() => setManaging(true)}>{t("ov.eng.manage")}</button>
        </span>
      </header>
      {managing && <ManageEngines all={everything.map((m) => m.engine)} prefs={prefs} plugin={plugin}
        onClose={(p) => { setManaging(false); if (p) { setPrefs(p); savePrefs(p); } }} />}
      {metrics.length === 0 ? (
        <div class="engine-card engine-empty muted small">
          {prefs.since && counted.length === 0 ? t("ov.eng.none_since", { d: dateOf(prefs.since) }) : t("ov.eng.all_hidden", { n: hiddenN })}
        </div>
      ) : <div class="engine-card">
        <div class="engine-row engine-head">
          <span>{t("ov.eng.col_engine")}</span>
          <span>{t("ov.eng.col_volume")}</span>
          <span title={t("ov.eng.tip_approve")}>{t("ov.eng.col_approve")}</span>
          <span title={t("ov.eng.tip_fix")}>{t("ov.eng.col_fix")}</span>
          <span title={t("ov.eng.tip_override")}>{t("ov.eng.col_override")}</span>
          <span title={t("ov.eng.tip_findings")}>{t("ov.eng.col_findings")}</span>
        </div>
        {metrics.map((m) => <EngineRow key={m.engine} m={m} p={plugin(m.engine)} onClick={() => go("reviews", `__engine:${m.engine}`)} />)}
      </div>}
    </section>
  );
}

/** Which engines the comparison shows and in what order (drag, or the arrow keys on the handle), and from when on it
 *  counts. Nothing changes until it is saved. */
function ManageEngines({ all, prefs, plugin, onClose }: {
  all: string[]; prefs: ComparePrefs; plugin: (id: string) => { name: string; icon: string } | undefined;
  onClose: (p: ComparePrefs | null) => void;
}) {
  const [order, setOrder] = useState(() => ordered(all, (x) => x, prefs.order));
  const [hidden, setHidden] = useState(prefs.hidden.filter((x) => all.includes(x)));
  const [since, setSince] = useState(prefs.since);
  const [dragging, setDragging] = useState<string | null>(null);
  const move = (id: string, to: number) => setOrder((o) => {
    const from = o.indexOf(id);
    if (from < 0 || to < 0 || to >= o.length || from === to) return o;
    const n = [...o]; n.splice(from, 1); n.splice(to, 0, id); return n;
  });
  const name = (id: string) => plugin(id)?.name ?? id;
  return (
    <Dialog title={t("ov.eng.manage_title")} onClose={() => onClose(null)}
      footer={<>
        <Button kind="quiet" onClick={() => onClose(null)}>{t("btn.cancel")}</Button>
        <Button kind="primary" onClick={() => onClose({ order, hidden, since })}>{t("btn.save")}</Button>
      </>}>
      <p class="muted small manage-help">{t("ov.eng.manage_help")}</p>
      <ol class="manage-list">
        {order.map((id, i) => (
          <li key={id} data-id={id} class={`manage-item${dragging === id ? " dragging" : ""}${hidden.includes(id) ? " off" : ""}`}>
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
            <Switch on={!hidden.includes(id)} label={t("ov.eng.show", { x: name(id) })}
              onChange={(on) => setHidden((h) => on ? h.filter((x) => x !== id) : [...h, id])} />
          </li>
        ))}
      </ol>
      <div class="manage-data">
        <div class="grow">
          <div class="manage-data-title">{t("ov.eng.data")}</div>
          <div class="muted small">
            {since ? t(since === prefs.since ? "ov.eng.data_since" : "ov.eng.data_reset", { d: dateOf(since) }) : t("ov.eng.data_all")}
          </div>
        </div>
        {since
          ? <Button small onClick={() => setSince(0)}>{t("ov.eng.restore")}</Button>
          : <Button small kind="danger" icon="refresh" onClick={() => setSince(Math.floor(Date.now() / 1000))}>{t("ov.eng.reset")}</Button>}
      </div>
    </Dialog>
  );
}

function EngineRow({ m, p, onClick }: { m: EngineMetric; p?: { name: string; icon: string }; onClick: () => void }) {
  const decided = m.approved + m.commented;
  const avg = m.rounds > 0 ? (m.ownFindings / m.rounds).toFixed(1) : "—";
  const fixRatio = m.followUps > 0 ? m.fixed / m.followUps : null;
  const overridden = m.overridden;
  const ovRatio = m.heldSettled > 0 ? overridden / m.heldSettled : null;
  const fixTone = fixRatio === null ? "" : fixRatio >= 0.5 ? " good" : fixRatio <= 0.25 ? " warn" : "";
  const ovTone = ovRatio === null ? "" : ovRatio >= 0.35 ? " bad" : ovRatio >= 0.15 ? " warn" : " good";
  const totalOwn = Math.max(1, m.ownFindings);
  return (
    <button class="engine-row" onClick={onClick}>
      <span class="engine-name">
        <Tile icon={p?.icon ?? "plugin"} size={20} />
        <span class="ellipsis">{p?.name ?? m.engine}</span>
        {m.failed > 0 && <span class="engine-fail">{t("ov.eng.failed", { n: m.failed })}</span>}
      </span>
      <span class="engine-cell muted">{t("ov.eng.rounds", { n: m.rounds, prs: m.prs })}</span>
      <span class="engine-cell" title={t("ov.eng.tip_approve")}>
        <b>{pct(m.approved, decided)}</b>
        {decided > 0 && <span class="engine-sub">{m.approved}/{decided}</span>}
      </span>
      <span class={`engine-cell${fixTone}`} title={t("ov.eng.tip_fix")}>
        <b>{pct(m.fixed, m.followUps)}</b>
        {m.followUps > 0 && <span class="engine-sub">{m.fixed}/{m.followUps}</span>}
      </span>
      <span class={`engine-cell${ovTone}`} title={t("ov.eng.tip_override")}>
        <b>{pct(overridden, m.heldSettled)}</b>
        {m.heldSettled > 0 && <span class="engine-sub">{t("ov.eng.by_direct", { n: overridden, of: m.heldSettled })}</span>}
      </span>
      <span class="engine-cell engine-find" title={`${t("ov.eng.tip_findings")}${m.oldFindings > 0 ? ` · ${t("ov.eng.old_noise", { n: m.oldFindings })}` : ""}`}>
        <span class="engine-find-top">
          <b>{avg}</b>
          {m.oldFindings > 0 && <span class="engine-sub">{t("ov.eng.old_noise", { n: m.oldFindings })}</span>}
        </span>
        <span class="sev-bar" aria-hidden="true">
          {m.ownFindings > 0
            ? SEV.map((s) => m.sev[s] > 0 && <i key={s} class={s} style={{ width: `${(m.sev[s] / totalOwn) * 100}%` }} />)
            : <i class="none" />}
        </span>
      </span>
    </button>
  );
}
