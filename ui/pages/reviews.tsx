// Reviews: search and filter on the left, the selected review on the right; "review a PR by hand" as a dialog.
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { ComponentChildren } from "preact";
import { api, type Account, type Config, type Row } from "../api";
import { useStore } from "../store";
import { Icon, Tile } from "../icons";
import { ago, cacheLabel, duration, t, type Key } from "../i18n";
import { Button, cleanRepo, Dialog, Empty, InfoTip, Note, TextInput, errText } from "../ui";
import { SEV, isApproved, isNotApproved, isOpen, needsYou, sevCounts } from "../derive";
import { EngineChoicePicker, type EngineChoice } from "../components/engine-choice";
import { FindingFeedback } from "../components/finding-feedback";
import { LinkedDialog, LinkedPanel } from "../components/linked-review";
import { ReviewRow, prState, statusLabel, tone } from "../components/review-row";
import { OverviewPane, dayLabel } from "./overview";

/** "15:30" today, "11-20 15:30" another day. */
export function clock(ts: number): string {
  const d = new Date(ts * 1000), now = new Date();
  const hm = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
  return d.toDateString() === now.toDateString() ? hm : `${d.getMonth() + 1}-${d.getDate()} ${hm}`;
}

// "needs" is the overview's "N more": open PRs that wait on you; not a tab, a removable bar above the list

type Filter = "all" | "approved" | "commented" | "active" | "failed" | "needs";
const taskRoles: Record<string, Key> = {
  quality: "qa.task",
  plan: "rv.plan", lead: "rv.lead", module: "rv.module", bugs: "rv.bugs",
  verify: "rv.verify", contract: "rv.contract", second: "rv.second",
};
const taskStates: Record<string, Key> = {
  running: "rv.running_task", succeeded: "rv.finished_task", waiting: "rv.waiting_task",
  failed: "rv.failed_task", cancelled: "rv.cancelled_task", partial: "rv.partial_task", interrupted: "rv.interrupted_task",
};

function TaskList({ execution }: { execution: Row["execution"] }) {
  if (!execution?.tasks?.length) return null;
  return <details class="review-tasks" open={execution.active}>
    <summary>{t("rv.task_details", { n: execution.tasks.length })}</summary>
    {execution.tasks.map((task) => {
      const [pass, id] = task.task.split("/");
      const [role, index] = id.split("_");
      const name = taskRoles[role] ? t(taskRoles[role]) : role;
      const state = taskStates[task.state] ? t(taskStates[task.state]) : task.state;
      return <div class="review-task small" key={task.task + "/" + task.attempt}>
        <span>{pass === "discussion" && t("rv.discussion_task")}{name}{index !== undefined && ` #${Number(index) + 1}`}</span>
        <span class="muted ellipsis" title={task.model}>{[task.engine, task.model].filter(Boolean).join(" · ")}</span>
        <span>{t("rv.requests", { n: task.requests })}</span>
        <span>{state}</span>
      </div>;
    })}
  </details>;
}
const match: Record<Filter, (r: Row) => boolean> = {
  all: () => true,
  approved: isApproved,
  // Once a PR is merged or closed it no longer needs attention, so "Not approved" focuses on open PRs only.
  commented: (r) => isOpen(r) && isNotApproved(r),
  active: (r) => ["queued", "reviewing", "awaiting_ci", "retry"].includes(r.status),
  failed: (r) => isOpen(r) && r.status === "failed",
  needs: needsYou,
};

/** An empty list says why: a search that found nothing names what was searched and offers to clear it; an empty
 *  filter says what it means ("no failed reviews" is good news, not "no matching reviews"). */
function NoRows({ q, filter, anything, onClear, onAll }: { q: string; filter: Filter; anything: boolean; onClear: () => void; onAll: () => void }) {
  if (!anything) return <Empty icon="pr">{t("ov.empty")}</Empty>;
  // searched inside a filter: the filter may be what hides it, so offer to search everything instead
  if (q && filter !== "all") return <Empty icon="search" action={<Button kind="quiet" small onClick={onAll}>{t("rv.search_all")}</Button>}>
    {t("rv.none_q_in", { q, f: filterName(filter) })}</Empty>;
  if (q) return <Empty icon="search" action={<Button kind="quiet" small onClick={onClear}>{t("rv.clear_search")}</Button>}>{t("rv.none_q", { q })}</Empty>;
  const icon = filter === "failed" || filter === "needs" ? "check" : "info";
  return <Empty icon={icon}>{t(`rv.none_${filter}` as "rv.none")}</Empty>;
}

const filterName = (f: Filter) => t(({ all: "rv.all", approved: "rv.f.approved", commented: "rv.f.commented", active: "rv.f.active",
  failed: "rv.f.failed", needs: "rv.f.needs" } as const)[f]);

export function ReviewsPage() {
  const { ov, review, go, catalog, refresh } = useStore();
  const [q, setQ] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [engineFilter, setEngineFilter] = useState<string | null>(null);
  const [hand, setHand] = useState(review === "__hand__");
  // a PR just sent for review by hand: opened as soon as its row is there (it may take a poll to appear)
  const [want, setWant] = useState<string | null>(null);
  useEffect(() => {
    const r = want && ov.rows.find((x) => x.key === want || `${x.account}/${x.key}` === want);
    if (r) {
      setWant(null); setQ(""); setFilter("all"); setEngineFilter(null); go("reviews", `${r.account}/${r.key}`);
      // it may sit far down the list
      setTimeout(() => document.querySelector(".split-list .review-row.selected")?.scrollIntoView({ block: "nearest" }), 50);
    }
  }, [want, ov.rows]);
  useEffect(() => {
    if (review === "__hand__") { setHand(true); go("reviews", null as unknown as string); }
    // the overview's "N more" opens the list filtered
    if (review?.startsWith("__filter:")) { setFilter(review.slice(9) as Filter); setEngineFilter(null); go("reviews", null as unknown as string); }
    // the overview's engine comparison row opens the list filtered to that engine
    if (review?.startsWith("__engine:")) { setEngineFilter(review.slice(9)); setFilter("all"); go("reviews", null as unknown as string); }
    // a review's repository or author menu: "only this repository / this person", the review stays open
    if (review?.startsWith("__search:")) {
      const [needle, keep] = review.slice(9).split("\n");
      setQ(needle); setFilter("all"); setEngineFilter(null); go("reviews", keep);
    }
  }, [review]);

  const rows = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return ov.rows.filter((r) => match[filter](r)
      && (!engineFilter || r.engine === engineFilter || r.rounds.some((x) => x.engine === engineFilter))
      && (!needle || [r.title, r.key, r.author].some((x) => x.toLowerCase().includes(needle))));
  }, [ov.rows, q, filter, engineFilter]);
  const id = (r: Row) => `${r.account}/${r.key}`;
  // nothing picked: the right side is home (what waits on you, the week, the engines), not the first review
  const picked = ov.rows.find((r) => id(r) === review) ?? null;
  const selected = picked;
  // narrow windows have no room beside the list: the overview opens like a review, with the same way back
  const home = review === "__home";
  // Esc goes back home, unless a field, menu or dialog has it. Whether one was open is read before any handler runs
  // (capture): the menu's own Esc handler re-renders it away before this listener would look.
  useEffect(() => {
    if (!picked && !home) return;
    let taken = false;
    const before = (e: KeyboardEvent) => {
      taken = e.key === "Escape" && !!document.querySelector(".dialog, .more-menu, .select-menu, .model-menu, .tags-menu, .info-tip.open");
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || taken) return;
      if (e.target instanceof Element && e.target.closest("input, textarea, select")) return;
      go("reviews", null as unknown as string);
    };
    window.addEventListener("keydown", before, true);
    window.addEventListener("keydown", onKey);
    return () => { window.removeEventListener("keydown", before, true); window.removeEventListener("keydown", onKey); };
  }, [picked, home]);

  const listW = useListWidth();
  const filters: [Filter, Key][] = [["all", "rv.all"], ["needs", "rv.f.needs"], ["commented", "rv.f.commented"], ["active", "rv.f.active"],
    ["failed", "rv.f.failed"], ["approved", "rv.f.approved"]];
  // newest first, by day; rows that need you are flagged in place, never pinned
  const groups: { label: string; rows: Row[] }[] = [];
  for (const r of rows) {
    const label = dayLabel(r.at);
    if (groups[groups.length - 1]?.label === label) groups[groups.length - 1].rows.push(r);
    else groups.push({ label, rows: [r] });
  }

  return (
    <div class={`split reviews-split${picked || home ? " has-sel" : ""}`} style={{ "--list-w": `${listW.w}px` }}>
      <div class="split-list">
        <Sash {...listW} />
        <div class="toolbar">
          <div class="toolbar-row">
            {/* Esc or the × clears it, like a system search field */}
            <div class="search" onKeyDown={(e) => { if (e.key === "Escape" && q) { e.stopPropagation(); setQ(""); } }}>
              <Icon name="search" size={14} /><TextInput value={q} onInput={setQ} placeholder={t("rv.search")} />
              {q && <button class="search-clear" aria-label={t("rv.clear_search")} title={t("rv.clear_search")}
                onClick={(e) => { setQ(""); (e.currentTarget.closest(".search")?.querySelector("input") as HTMLInputElement | null)?.focus(); }}><Icon name="x" size={12} /></button>}
              <PopMenu label={t("rv.filter")} triggerClass={`icon-btn filter-btn${filter !== "all" ? " on" : ""}`} trigger={<Icon name="filter" size={15} />}
                items={filters.map(([f, k]) => ({ label: t(k), icon: filter === f ? "check" : "blank", onClick: () => setFilter(f) }))} />
            </div>
            <button class="icon-btn new-review home-btn" aria-label={t("rv.home")} title={t("rv.home")} onClick={() => go("reviews", "__home")}><Icon name="home" size={17} /></button>
            <Button icon="pr-add" onClick={() => setHand(true)}>{t("btn.by_hand")}</Button>
          </div>
          {/* paused is something to know before trusting the list: said in words, with the way back (I14) */}
          {ov.status.state === "paused" && (
            <div class="filter-bar paused-bar"><Icon name="pause" size={14} /><span class="grow">{t("state.paused")}</span>
              <Button small kind="quiet" icon="play" onClick={async () => { await api.pause(false); setTimeout(refresh, 500); }}>{t("btn.resume")}</Button></div>
          )}
          {want && (
            <div class="filter-bar"><Icon name="refresh" size={14} /><span class="grow">{t(ov.status.state === "paused" ? "rv.want_paused" : "rv.want", { k: want })}</span>
              <button class="icon-btn" aria-label={t("btn.cancel")} title={t("btn.cancel")} onClick={() => setWant(null)}><Icon name="x" size={14} /></button></div>
          )}
          {filter !== "all" && (
            <div class="filter-bar"><Icon name="filter" size={14} /><span class="grow">{filter === "needs" ? t("rv.f.needs_n", { n: ov.rows.filter(needsYou).length }) : filterName(filter)}</span>
              <button class="icon-btn" aria-label={t("rv.f.clear")} title={t("rv.f.clear")} onClick={() => setFilter("all")}><Icon name="x" size={14} /></button></div>
          )}
          {engineFilter && (
            <div class="filter-bar info"><Tile icon={catalog.find((p) => p.id === engineFilter)?.icon ?? "plugin"} size={15} />
              <span class="grow ellipsis">{t("rv.f.engine", { e: catalog.find((p) => p.id === engineFilter)?.name ?? engineFilter })}</span>
              <button class="icon-btn" aria-label={t("rv.f.clear")} title={t("rv.f.clear")} onClick={() => setEngineFilter(null)}><Icon name="x" size={14} /></button></div>
          )}
        </div>
        <div class="list scroll">
          {rows.length === 0 ? <NoRows q={q.trim()} filter={filter} anything={ov.rows.length > 0} onClear={() => setQ("")} onAll={() => setFilter("all")} />
            : groups.map((g) => <section class="day-group" key={g.label}>
              <h3 class="day-head">{g.label}</h3>
              {g.rows.map((r) => <ReviewRow key={id(r)} r={r} selected={!!selected && id(r) === id(selected)} onClick={() => go("reviews", id(r))} />)}
            </section>)}
        </div>
      </div>
      <div class="split-detail detail-surface">
        {selected ? <><button class="icon-btn back" aria-label={t("rv.title")} title={t("rv.title")} onClick={() => go("reviews", null as unknown as string)}><Icon name="chevron" size={16} /></button><SelectedReview key={id(selected)} selected={selected} revision={ov.revision} /></> : <>{home && <button class="icon-btn back" aria-label={t("rv.title")} title={t("rv.title")} onClick={() => go("reviews", null as unknown as string)}><Icon name="chevron" size={16} /></button>}<OverviewPane /></>}
      </div>
      {hand && <HandDialog onClose={(k) => { setHand(false); if (typeof k === "string" && k) setWant(k); }} />}
    </div>
  );
}

/** The review prompt (src-tauri/assets/review.*.md) marks an issue already raised in the PR's discussion by a fixed
 *  suffix on its title; shown as a tag instead, so titles stay readable. */
// the same marks review.rs raised_before() accepts: either kind of brackets, a full stop after
const RAISED = /\s*[（(]\s*(已有评论提过|raised in (the )?discussion)\s*[)）][\s。.]*$/i;
export function splitRaised(title: string): [string, boolean] {
  return RAISED.test(title) ? [title.replace(RAISED, ""), true] : [title, false];
}

/** The findings of one review: the PR's own worst first, then the pre-existing ones as a group of their own. */
function FindingList({ findings }: { findings: Row["findings"] }) {
  if (findings.length === 0) return <p class="muted">{t("rv.no_findings")}</p>;
  const own = findings.filter((f) => f.introduced_by_pr);
  const old = findings.filter((f) => !f.introduced_by_pr);
  return (
    <>
      {own.length > 0 ? <FindingItems findings={own} /> : <p class="muted">{t("rv.no_own")}</p>}
      {/* issues that were there before the PR: their own heading saying they do not hold the approval, and each one
          tagged, so none reads as the author's */}
      {old.length > 0 && (
        <div class="old-group">
          <h4 class="old-head title-line">{t("rv.old")}&nbsp;<span class="muted">{old.length}</span><InfoTip text={t("rv.old_note")} /></h4>
          <FindingItems findings={old} />
        </div>
      )}
    </>
  );
}

function FindingItems({ findings }: { findings: Row["findings"] }) {
  return (
    <ul class="findings">
      {[...findings].sort((a, b) => SEV.indexOf(a.severity as never) - SEV.indexOf(b.severity as never)).map((f) => (
        <li class={f.introduced_by_pr ? "" : "old"}>
          <span class={`sev ${f.severity}`}>{t(`sev.${f.severity}` as Key)}</span>
          <div class="grow">
            <div>{splitRaised(f.title)[0]}{splitRaised(f.title)[1] && <span class="raised">{t("rv.raised")}</span>}</div>
            {/* a long path is cut from the left, so the file name and line stay in view */}
            {f.path && <div class="find-path mono small muted" title={`${f.path}${f.line ? `:${f.line}` : ""}`}>
              <bdi>{f.path}{f.line ? `:${f.line}` : ""}</bdi></div>}
            {f.feedback && <FindingFeedback key={f.feedback.run + f.feedback.issue} value={f.feedback} title={f.title} />}
          </div>
        </li>
      ))}
    </ul>
  );
}

type Round = Row["rounds"][number];

/** Several reviews of one PR, drawn: one column per review, oldest first, stacked by severity, so "fewer issues each
 *  round" (or not) is seen at a glance. The sentence says the same in words, counting high and medium. */
function RoundTrend({ rounds }: { rounds: Round[] }) {
  // a round with no summary was not reviewed (e.g. approved directly before Nod got to it): it says nothing about issues
  const xs = [...rounds].reverse().filter((x) => x.summary || x.findings.length > 0);
  if (xs.length < 2) return null;
  const max = Math.max(1, ...xs.map((x) => x.findings.length));
  // the sentence follows the PR's own issues; old ones do not change with its commits
  const serious = (x: Round) => { const c = sevCounts(x.findings.filter((f) => f.introduced_by_pr)); return c.high + c.medium; };
  const first = serious(xs[0]), last = serious(xs[xs.length - 1]);
  const line = last < first ? t("rd.trend_down", { n: xs.length, a: first, b: last })
    : last > first ? t("rd.trend_up", { n: xs.length, a: first, b: last }) : t("rd.trend_same", { n: xs.length, a: last });
  return (
    <figure class="trend">
      <figcaption>{line}</figcaption>
      <div class="trend-bars" style={{ gridTemplateColumns: `repeat(${xs.length}, minmax(0, 28px))` }}>
        {xs.map((x, i) => {
          const c = sevCounts(x.findings);
          const o = roundOutcome(x);
          return (
            <div class="trend-col" title={`${x.sha} · ${clock(x.at)} · ${o.text} · ${x.findings.length ? t("rd.n_findings", { n: x.findings.length }) : t("rd.no_findings")}`}>
              <div class="trend-stack">
                {SEV.slice().reverse().map((s) => c[s] > 0 && <span class={`seg ${s}`} style={{ height: `${(c[s] / max) * 100}%` }} />)}
                {x.findings.length === 0 && <span class="seg none" />}
              </div>
              <span class={`trend-n ${o.tone}`}>{x.event === "APPROVE" && !x.withdrawn ? <Icon name="check" size={11} /> : i + 1}</span>
            </div>
          );
        })}
      </div>
      <div class="trend-legend">{(["high", "medium", "low", "nit"] as const).map((s) => <span><i class={s} />{t(`sev.${s}` as Key)}</span>)}
        <span><Icon name="check" size={11} />{t("rd.approved")}</span></div>
    </figure>
  );
}

/** What went up to GitHub for one review. */
function roundOutcome(x: Round): { text: string; tone: string } {
  if (x.error) return { text: (x.tries ?? 1) > 1 ? t("rd.failed_n", { n: x.tries! }) : t("rd.failed"), tone: "bad" };
  if (x.event === "APPROVE") {
    if (x.withdrawn) return { text: t("rd.withdrawn"), tone: "muted" };
    if (x.comments_pending) return { text: t("rd.comments_pending"), tone: "warn" };
    return { text: t(x.direct ? "rd.direct" : "rd.approved"), tone: "good" };
  }
  if (x.event === "COMMENT") return { text: t("rd.commented"), tone: "warn" };
  if (x.comment_url) return { text: t("rd.commented_waiting"), tone: "warn" };
  return { text: t("rd.not_posted"), tone: "muted" };
}

const LIST_W = { def: 376, min: 340, store: "reviews.listW" };
// the right side keeps at least 420 px: the overview (week chart, engine cards) is drawn for that
const HOME_MIN = 420;
const maxListW = () => Math.max(LIST_W.min, Math.min(760, Math.round(window.innerWidth * 0.6), window.innerWidth - HOME_MIN));

/** The review list's width: dragged by the sash, kept between visits. */
function useListWidth() {
  const [preferred, setPreferred] = useState(() => {
    try { const v = Number(localStorage.getItem(LIST_W.store)); return v > 0 ? v : LIST_W.def; } catch { return LIST_W.def; }
  });
  // Keep the preferred width so it comes back when the window grows again.
  const [max, setMax] = useState(maxListW);
  useEffect(() => {
    const resize = () => setMax(maxListW());
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, []);
  const clamp = (w: number) => Math.round(Math.min(max, Math.max(LIST_W.min, w)));
  const set = (v: number) => {
    const width = clamp(v);
    setPreferred(width);
    return width;
  };
  const save = (v: number) => {
    const width = set(v);
    try { localStorage.setItem(LIST_W.store, String(width)); } catch { /* not kept */ }
  };
  return { w: clamp(preferred), max, set, save };
}

/** The draggable edge between the list and the review: drag, arrow keys, or double-click to reset. */
function Sash({ w, max, set, save }: ReturnType<typeof useListWidth>) {
  const [drag, setDrag] = useState(false);
  const start = useRef({ x: 0, w: 0, last: 0 });
  return (
    <div class={`sash${drag ? " dragging" : ""}`} role="separator" aria-orientation="vertical" tabIndex={0}
      aria-valuenow={w} aria-valuemin={LIST_W.min} aria-valuemax={max} title={t("rv.sash")}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.preventDefault();
        (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
        start.current = { x: e.clientX, w, last: w };
        setDrag(true);
      }}
      onPointerMove={(e) => {
        if (!drag) return;
        start.current.last = set(start.current.w + e.clientX - start.current.x);
      }}
      onPointerUp={() => { if (drag) { setDrag(false); save(start.current.last); } }}
      onPointerCancel={() => { if (drag) { setDrag(false); save(start.current.last); } }}
      onDblClick={() => save(LIST_W.def)}
      onKeyDown={(e) => {
        const step = e.shiftKey ? 48 : 16;
        if (e.key === "ArrowLeft") { e.preventDefault(); save(w - step); }
        else if (e.key === "ArrowRight") { e.preventDefault(); save(w + step); }
        else if (e.key === "Home") { e.preventDefault(); save(LIST_W.def); }
      }} />
  );
}

type MenuItem = { label: string; icon: string; danger?: boolean; onClick: () => void } | "-";

/** "⋯": the less common actions, out of the way. */
function MoreMenu({ items }: { items: MenuItem[] }) {
  return <PopMenu items={items} label={t("btn.more")} trigger={<Icon name="more" />} triggerClass="btn ghost small icon-only" />;
}

/** A button that opens a short menu of actions; "-" draws a line between groups. Keyboard: opening puts focus on the
 *  first item, arrows move, Enter or Space picks, Esc closes and returns to the button. */
function PopMenu({ items, label, trigger, triggerClass, left }: {
  items: MenuItem[]; label: string; trigger: ComponentChildren; triggerClass: string; left?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const wrap = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: Event) => { if (!wrap.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener("mousedown", away, true);
    wrap.current?.querySelector<HTMLElement>(".more-menu button")?.focus();
    return () => document.removeEventListener("mousedown", away, true);
  }, [open]);
  if (items.length === 0) return null;
  const close = () => { setOpen(false); wrap.current?.querySelector<HTMLElement>(":scope > button")?.focus(); };
  const onMenuKey = (e: KeyboardEvent) => {
    const all = [...(wrap.current?.querySelectorAll<HTMLElement>(".more-menu button") ?? [])];
    const i = all.indexOf(document.activeElement as HTMLElement);
    if (e.key === "Escape") { e.preventDefault(); close(); }
    else if (e.key === "ArrowDown") { e.preventDefault(); all[(i + 1) % all.length]?.focus(); }
    else if (e.key === "ArrowUp") { e.preventDefault(); all[(i - 1 + all.length) % all.length]?.focus(); }
    else if (e.key === "Home") { e.preventDefault(); all[0]?.focus(); }
    else if (e.key === "End") { e.preventDefault(); all[all.length - 1]?.focus(); }
    else if (e.key === "Tab") setOpen(false);
  };
  return (
    <div class="more" ref={wrap}>
      <button class={triggerClass} aria-label={label} title={label} aria-haspopup="menu" aria-expanded={open}
        onClick={() => setOpen(!open)} onKeyDown={(e) => {
          if (e.key === "Escape" && open) { e.preventDefault(); setOpen(false); }
          if (e.key === "ArrowDown" && !open) { e.preventDefault(); setOpen(true); }
        }}>{trigger}</button>
      {open && (
        <ul class={`select-menu more-menu${left ? " left" : ""}`} role="menu" onKeyDown={onMenuKey}>
          {items.map((it, i) => it === "-" ? <li key={i} class="menu-line" role="separator" /> : (
            <li key={i} role="none" class={it.danger ? "danger" : ""}>
              <button role="menuitem" class="menu-item" onMouseDown={(e) => e.preventDefault()}
                onClick={() => { close(); it.onClick(); }}><Icon name={it.icon} size={14} /><span>{it.label}</span></button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

const repoOf = (r: Row) => r.key.split("#")[0];
const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
const inList = (l: string[] | undefined, x: string) => (l ?? []).some((y) => same(y, x));
const toggled = (l: string[] | undefined, x: string, on: boolean) =>
  on ? [...(l ?? []).filter((y) => !same(y, x)), x] : (l ?? []).filter((y) => !same(y, x));

/** Change one rule and save it at once, keeping whatever is still unsaved in Settings as it is. */
function useRule() {
  const { loaded, draft, reloadConfig, edit, toast } = useStore();
  return async (change: (c: Config) => void, done: string) => {
    const saved = JSON.parse(JSON.stringify(loaded.config)) as Config;
    const pending = JSON.stringify(loaded.config) !== JSON.stringify(draft) ? JSON.parse(JSON.stringify(draft)) as Config : null;
    change(saved);
    try {
      await api.save(saved);
      await reloadConfig();
      if (pending) { change(pending); edit((c) => Object.assign(c, pending)); }
      toast(done);
    } catch (e) { toast(errText(e), "bad"); }
  };
}

/** The repository in a review's header: show only its reviews, open it, copy the PR, and the rules for it. */
function RepoMenu({ r }: { r: Row }) {
  const { loaded, go, toast } = useStore();
  const rule = useRule();
  const repo = repoOf(r);
  const c = loaded.config;
  const skipped = inList(c.scope.exclude_repos, repo);
  const noApprove = inList(c.approve.exclude_repos, repo);
  const web = r.url.replace(/\/(-\/)?(pull|merge_requests)\/\d+.*$/, "");
  const items: MenuItem[] = [
    { label: t("who.only_repo"), icon: "search", onClick: () => go("reviews", `__search:${repo}\n${r.account}/${r.key}`) },
    ...(web && web !== r.url ? [{ label: t("who.open_repo"), icon: "external", onClick: () => api.url(web) }] : []),
    { label: t("who.copy", { x: r.key }), icon: "copy", onClick: () => navigator.clipboard.writeText(r.key).then(() => toast(t("who.copied"))) },
    "-",
    { label: t(skipped ? "who.repo_review" : "who.repo_skip"), icon: skipped ? "eye" : "eye-off",
      onClick: () => rule((x) => { x.scope.exclude_repos = toggled(x.scope.exclude_repos, repo, !skipped); },
        t(skipped ? "who.repo_review_done" : "who.repo_skip_done", { x: repo })) },
    { label: t(noApprove ? "who.repo_approve" : "who.repo_no_approve"), icon: noApprove ? "check" : "x",
      onClick: () => rule((x) => { x.approve.exclude_repos = toggled(x.approve.exclude_repos, repo, !noApprove); },
        t(noApprove ? "who.repo_approve_done" : "who.repo_no_approve_done", { x: repo })) },
  ];
  return <PopMenu items={items} label={repo} left triggerClass="who-chip" trigger={<>{r.key}<Icon name="chevron" size={12} /></>} />;
}

/** The PR's author in a review's header: show only their PRs, open their profile, and the rules for them. */
function AuthorMenu({ r }: { r: Row }) {
  const { loaded, go } = useStore();
  const rule = useRule();
  const [trusting, setTrusting] = useState(false);
  const who = r.author;
  const c = loaded.config;
  if (!who) return null;
  const skipped = inList(c.scope.exclude_authors, who);
  const noApprove = inList(c.approve.exclude_authors, who);
  const always = (c.approve.always ?? []).some((a) => !a.repo && same(a.author, who));
  let host = "";
  try { host = new URL(r.url).origin; } catch { /* no link */ }
  const setAlways = (on: boolean) => rule((x) => {
    const rest = (x.approve.always ?? []).filter((a) => !(!a.repo && same(a.author, who)));
    x.approve.always = on ? [...rest, { repo: "", author: who }] : rest;
  }, t(on ? "who.always_done" : "who.always_off_done", { x: who }));
  const items: MenuItem[] = [
    { label: t("who.only_author", { x: who }), icon: "search", onClick: () => go("reviews", `__search:${who}\n${r.account}/${r.key}`) },
    ...(host ? [{ label: t("who.open_profile"), icon: "external", onClick: () => api.url(`${host}/${who.replace(/\[bot\]$/, "")}`) }] : []),
    "-",
    { label: t(skipped ? "who.author_review" : "who.author_skip", { x: who }), icon: skipped ? "eye" : "eye-off",
      onClick: () => rule((x) => { x.scope.exclude_authors = toggled(x.scope.exclude_authors, who, !skipped); },
        t(skipped ? "who.author_review_done" : "who.author_skip_done", { x: who })) },
    { label: t(noApprove ? "who.author_approve" : "who.author_no_approve", { x: who }), icon: noApprove ? "check" : "x",
      onClick: () => rule((x) => { x.approve.exclude_authors = toggled(x.approve.exclude_authors, who, !noApprove); },
        t(noApprove ? "who.author_approve_done" : "who.author_no_approve_done", { x: who })) },
    always
      ? { label: t("who.always_off", { x: who }), icon: "shield", onClick: () => setAlways(false) }
      : { label: t("who.always", { x: who }), icon: "shield", onClick: () => setTrusting(true) },
  ];
  return <>
    <PopMenu items={items} label={who} left triggerClass="who-chip" trigger={<>{who}<Icon name="chevron" size={12} /></>} />
    {trusting && (
      <Dialog title={t("who.always_title", { x: who })} onClose={() => setTrusting(false)}
        footer={<>
          <Button kind="quiet" onClick={() => setTrusting(false)}>{t("btn.cancel")}</Button>
          <Button kind="primary" onClick={() => { setTrusting(false); setAlways(true); }}>{t("who.always_confirm")}</Button>
        </>}>
        <p>{t("who.always_body", { x: who })}</p>
      </Dialog>
    )}
  </>;
}

function SelectedReview({ selected, revision }: { selected: Row; revision: string }) {
  const [detail, setDetail] = useState<Row | null>(null);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let active = true;
    setError("");
    api.reviewDetail(selected.account, selected.key).then(
      (row) => { if (active) setDetail(row); },
      (e) => { if (active) setError(errText(e)); },
    );
    return () => { active = false; };
  }, [selected.account, selected.key, revision, retry]);
  if (error) return <Empty icon="info" action={<Button onClick={() => setRetry((n) => n + 1)}>{t("btn.retry")}</Button>}>{error}</Empty>;
  if (!detail || detail.head !== selected.head) return <span class="spinner" />;
  return <Detail r={detail} />;
}

export function Detail({ r }: { r: Row }) {
  const { catalog, toast, refresh, go } = useStore();
  const waiting = r.status === "retry" && r.wait_until > 0;
  // not reviewed this time: reviewing again is the way forward, approving without a review is the exception
  const unreviewed = r.status === "failed" || waiting;
  const checkEngine = <Button small onClick={() => go("plugins", `__plugin:engine:${r.engine}`)}>{t("rv.check_engine")}</Button>;
  const [confirm, setConfirm] = useState<"" | "approve" | "withdraw">("");
  const [delivery, setDelivery] = useState<{ id: string; resume: boolean } | null>(null);
  const selectedDelivery = r.delivery_checks.find((x) => x.id === delivery?.id);
  const resolveDelivery = async () => {
    if (!delivery || !selectedDelivery) return;
    setDelivery(null);
    try {
      await api.resolveDelivery(r.account, r.key, selectedDelivery.id, delivery.resume);
      toast(t("rv.delivery_queued"));
      later();
    } catch (e) { toast(errText(e), "bad"); }
  };
  const [picking, setPicking] = useState(false);
  const [sent, setSent] = useState(false);
  useEffect(() => { setConfirm(""); setSent(false); setDelivery(null); }, [r.account, r.key, r.head, r.status]);
  const later = () => [800, 2500, 6000].forEach((ms) => setTimeout(refresh, ms));
  const open = r.pr_state !== "merged" && r.pr_state !== "closed";
  const canWithdraw = open && r.my_approvals;
  const canApprove = !!r.head && open && r.pr_state !== "draft"
    && r.status !== "direct_approved" && !(r.event === "APPROVE" && r.status === "posted");
  const canAgain = !r.linked && open && r.pr_state !== "draft" && !["queued", "reviewing"].includes(r.status);
  const again = async () => {
    try { await api.track(r.key, true, "", "", r.account); toast(t("rv.again_started")); later(); }
    catch (e) { toast(errText(e), "bad"); }
  };
  const act = async (what: "approve" | "withdraw") => {
    setConfirm("");
    try {
      if (what === "approve") await api.approve(r.account, r.key, r.head); else await api.withdraw(r.account, r.key);
      setSent(true);
      toast(t(what === "approve" ? "rv.approve_sent" : "rv.withdraw_sent"));
      later();
    } catch (e) { toast(errText(e), "bad"); }
  };
  const pname = (id: string) => catalog.find((p) => p.id === id)?.name ?? id;
  const engineIcon = catalog.find((p) => p.id === r.engine)?.icon ?? "plugin";
  // which engine and model ran a round (an approval given without a review has neither)
  const who = (x: Round) => [x.engine ? pname(x.engine) : x.summary ? pname(r.engine) : "", x.model].filter(Boolean).join(" · ");
  // how much of the round's input came from the prompt cache, when the engine said; the token counts on hover
  const cache = (x: Round) => { const c = cacheLabel(x.input_tokens, x.cached_tokens); return c && <> · <span title={c.tip}>{c.text}</span></>; };
  // the latest review that gave a verdict is shown in full; every other one, failed ones included, one line each
  const latest = r.rounds.find((x) => !x.error);
  const earlier = r.rounds.filter((x) => x !== latest);
  // the main button: approve when that is possible, else review again; the rest go in "⋯"
  const againFirst = unreviewed && canAgain;
  const more = [
    ...(againFirst && canApprove ? [{ label: t("rv.approve"), icon: "check", onClick: () => setConfirm("approve") }] : []),
    ...(!againFirst && canAgain && canApprove ? [{ label: t("rv.again"), icon: "refresh", onClick: again }] : []),
    ...(canAgain ? [{ label: t("rv.again_with"), icon: "refresh", onClick: () => setPicking(true) }] : []),
    ...(canWithdraw ? [{ label: t("rv.withdraw"), icon: "x", danger: true, onClick: () => setConfirm("withdraw") }] : []),
  ];
  return (
    <article class="detail">
      <header>
        <div class="detail-top">
          <h2>{r.title || r.key}</h2>
          <div class="detail-actions">
            {r.url && <Button small kind="quiet" icon="external" onClick={() => api.url(r.url)}>{t("btn.open_pr")}</Button>}
            {r.review_url && <Button small kind="quiet" icon="external" onClick={() => api.url(r.review_url!)}>
              {t(r.status === "closed" && !r.event ? "btn.open_last_review" : "btn.open_review")}</Button>}
            {canApprove && !againFirst && (
              <Button small kind="primary" icon="check" busy={r.direct_busy || (sent && !r.action_msg)} onClick={() => setConfirm("approve")}>{t("rv.approve")}</Button>
            )}
            {(againFirst || !canApprove) && canAgain && <Button small icon="refresh" onClick={again}>{t("rv.again")}</Button>}
            <MoreMenu items={more} />
          </div>
        </div>
        <div class="muted small detail-sub">
          {/* where it comes from first (I13): the code host's mark, then the PR, its author, when, and the engine */}
          <span class="detail-src" title={`${pname(r.platform)}${r.account.toLowerCase() !== r.platform.toLowerCase() && pname(r.platform).toLowerCase() !== r.account.toLowerCase() ? ` · ${r.account}` : ""}`}>
            <Tile icon={catalog.find((p) => p.id === r.platform)?.icon ?? "plugin"} size={16} /></span>
          <RepoMenu r={r} />
          {/* each later item carries its own "·", so a wrapped line never ends on a lone dot */}
          <span class="meta-item"><span class="sep">·</span><AuthorMenu r={r} /></span>
          {r.queued_at > 0 && (
            <span class="meta-item" title={new Date(r.queued_at * 1000).toLocaleString()}>
              <span class="sep">·</span>{t("rd.requested", { time: ago(r.queued_at) })}
            </span>
          )}
          {r.engine && <span class="meta-item detail-src" title={pname(r.engine)}><span class="sep">·</span><Tile icon={engineIcon} size={16} /><span>{pname(r.engine)}</span></span>}
          {r.execution && (
            <span class="meta-item" title={t("rv.request_help", { attempts: r.execution.attempts, interrupted: r.execution.interrupted })}>
              <span class="sep">·</span>
              {t("rv.requests", { n: r.execution.limit ? `${r.execution.requests}/${r.execution.limit}` : r.execution.requests })}
              {r.execution.attempts > 1 && <> · {t("rv.attempts", { n: r.execution.attempts })}</>}
              {r.execution.active && <> · {t("rv.deadline", { time: clock(r.execution.deadline) })}</>}
            </span>
          )}
          <span class="meta-item"><span class="sep">·</span><span class={`state-label ${tone(r)}`}>{statusLabel(r)}</span></span>
          {prState(r) && r.pr_state !== "open" && <span class="meta-item"><span class="sep">·</span><span class={`state-label ${prState(r)!.tone}`}>{prState(r)!.text}</span></span>}
        </div>
      </header>
      {picking && <AgainWithDialog r={r} onClose={(sent) => { setPicking(false); if (sent) later(); }} />}
      {confirm && (
        <Dialog title={t(confirm === "approve" ? "rv.approve_title" : "rv.withdraw_title")} onClose={() => setConfirm("")}
          footer={<>
            <Button kind="quiet" onClick={() => setConfirm("")}>{t("btn.cancel")}</Button>
            <Button kind={confirm === "approve" ? "primary" : "danger"} onClick={() => act(confirm as "approve" | "withdraw")}>
              {t(confirm === "approve" ? "rv.approve" : "rv.withdraw")}</Button>
          </>}>
          <p>{t(confirm === "approve" ? "rv.approve_body" : "rv.withdraw_body", { sha: r.sha, key: r.key })}</p>
        </Dialog>
      )}
      {r.linked && <LinkedPanel key={r.linked.id} row={r} />}
      {r.delivery_checks.map((item) => (
        <Note key={item.id} tone="warn">
          <p>{t("rv.delivery_attention", { sha: item.head.slice(0, 8), event: item.event })}</p>
          <Button small icon="refresh" onClick={() => setDelivery({ id: item.id, resume: true })}>{t("rv.delivery_resume")}</Button>{" "}
          <Button small kind="quiet" onClick={() => setDelivery({ id: item.id, resume: false })}>{t("rv.delivery_handled")}</Button>
        </Note>
      ))}
      {delivery && selectedDelivery && (
        <Dialog title={t(delivery.resume ? "rv.delivery_resume" : "rv.delivery_handled")} onClose={() => setDelivery(null)}
          footer={<>
            <Button kind="quiet" onClick={() => setDelivery(null)}>{t("btn.cancel")}</Button>
            <Button kind="primary" onClick={resolveDelivery}>{t(delivery.resume ? "rv.delivery_resume" : "rv.delivery_handled")}</Button>
          </>}>
          <p>{t(delivery.resume ? "rv.delivery_resume_body" : "rv.delivery_handled_body", { sha: selectedDelivery.head.slice(0, 8), key: r.key })}</p>
        </Dialog>
      )}
      {r.status === "posted" && r.event === "COMMENT" && r.earlier_approved && <Note>{t("rv.still_approved", { sha: r.sha })}</Note>}
      {r.status === "closed" && !r.event && r.summary && (
        <Note>{t(r.commented ? "rv.closed_commented" : r.earlier_approved ? "rv.not_posted_earlier" : "rv.not_posted", { sha: r.sha })}</Note>
      )}
      {r.action_msg && !r.direct_busy && <Note tone="warn">{r.action_msg}</Note>}
      <TaskList execution={r.execution} />
      {r.checks?.map((check, i) => <Note key={i}>{check}</Note>)}
      {waiting && <Note tone="warn">{r.wait_signin ? <><p>{t("rv.signin_wait")}</p>{checkEngine}</> : t("rv.quota_wait", { at: clock(r.wait_until) })}</Note>}
      {/* a new review is running: the last one's failure is history (it stays in the rounds below), not news */}
      {r.error && !["queued", "reviewing"].includes(r.status) && (waiting ? <p class="muted small" style={{ wordBreak: "break-word" }}>{r.error}</p> : (
        <Note tone="bad">
          <p>{t("rv.failed_note")}</p>
          <details class="err-detail"><summary>{t("rv.error_detail")}</summary><p class="mono small">{r.error}</p></details>
          {checkEngine}
        </Note>
      ))}

      {r.rounds.length >= 2 && <RoundTrend rounds={r.rounds} />}

      {(r.summary || r.findings.length > 0 || tone(r) === "busy") && (
        <section class="round current">
          <h3 class="round-meta">
            {latest && latest.sha === r.sha && <span class="muted small round-head">
              <span class="mono">{latest.sha}</span> · {ago(latest.at)}{who(latest) && <> · {who(latest)}</>} · <span class={`state-label ${roundOutcome(latest).tone}`}>{roundOutcome(latest).text}</span>
              {cache(latest)}{latest.duration_s != null && <> · {t("rd.duration", { time: duration(latest.duration_s) })}</>}
            </span>}
          </h3>
          {/* reviewing now: which engine and model are at it (the one before failed, when the next took over) */}
          {r.status === "reviewing" && r.running_engine ? (
            <p class="reviewing-with"><span class="spinner" />
              <span>{t("rv.reviewing_with", { e: pname(r.running_engine), m: r.running_model || t("rv.engine_default_model") })}</span></p>
          ) : !r.summary && !r.error && tone(r) === "busy" && <p class="muted">{t("rv.waiting")}</p>}
          {r.summary && r.status !== "reviewing" && <p class="summary">{r.summary}</p>}
          {r.reasons.length > 0 && !(r.status === "closed" && !r.event && r.summary) && (
            <div class={`reasons-box${r.direct ? " muted" : ""}`}><Icon name="alert" size={15} /><span><b>{t(r.direct ? "rv.direct_why" : r.status === "closed" ? "rv.closed_note" : "rv.blocked")}</b>{r.reasons.join(" · ")}</span></div>
          )}
          {(r.summary || r.findings.length > 0) && (
            <div class="sub"><FindingList findings={r.findings} /></div>
          )}
        </section>
      )}

      {earlier.length > 0 && (
        <section class="rounds">
          <h3>{t("rd.earlier")} <span class="muted">{earlier.length}</span></h3>
          {earlier.map((x) => {
            const o = roundOutcome(x);
            const n = x.findings.length;
            // the review marks issues already raised in the discussion: list the new ones, fold the rest
            const fresh = x.findings.filter((f) => !splitRaised(f.title)[1]);
            const again = x.findings.filter((f) => splitRaised(f.title)[1]);
            return (
              <details key={`${x.sha}|${x.at}`} class="round">
                <summary>
                  <span class="mono">{x.sha}</span>
                  <span class="muted">{ago(x.at)}</span>
                  {who(x) && <span class="muted round-who">{who(x)}</span>}
                  <span class={`state-label ${o.tone}`}>{o.text}</span>
                  <span class="muted grow">{x.error ? "" : n ? t("rd.n_findings", { n }) : t("rd.no_findings")}{again.length > 0 && fresh.length > 0 && <> · {t("rd.n_new", { n: fresh.length })}</>}{!x.error && cache(x)}{x.duration_s != null && <> · {t("rd.duration", { time: duration(x.duration_s) })}</>}</span>
                  <Icon name="chevron" size={14} />
                </summary>
                <div class="round-body">
                  {x.error && <p class="mono small round-error">{x.error}</p>}
                  {x.summary && <p class="summary">{x.summary}</p>}
                  {(x.summary || n > 0) && (again.length === 0 ? <FindingList findings={x.findings} /> : <>
                    {fresh.length > 0 && <FindingList findings={fresh} />}
                    <details class="raised-fold"><summary><Icon name="chevron" size={13} />{t(fresh.length ? "rd.more_raised" : "rd.all_raised", { n: again.length })}</summary>
                      <FindingList findings={again} /></details>
                  </>)}
                  <div class="round-links">
                    {x.comment_url && x.comment_url !== x.url && <button class="link small" onClick={() => api.url(x.comment_url!)}>{t("rd.open_comments")} <Icon name="external" size={12} /></button>}
                    {x.url && <button class="link small" onClick={() => api.url(x.url!)}>{t("btn.open_review")} <Icon name="external" size={12} /></button>}
                  </div>
                </div>
              </details>
            );
          })}
        </section>
      )}
    </article>
  );
}

/** What the backend will make of pasted text (src-tauri/src/forge/mod.rs clean_ref + parse_url), shown while
 *  typing so a wrong paste is obvious before anything runs. The backend stays the authority. */
export function recognizePr(text: string, accounts: Account[] = []): string | null {
  const t = text.trim();
  const m = t.match(/https?:\/\/[^\s"'`<>“”‘’「」（）【】《》，。；！？、]+/i) ?? (/^[\w.-]+\.\w+(?::\d+)?\//.test(t) && t.split("/").length >= 5 ? [`https://${t}`] : null);
  if (m) {
    const link = m[0].replace(/[)\].,]+$/, "");
    const rest = link.replace(/^https?:\/\//i, "").split(/[?#]/)[0];
    const parts = rest.split("/").filter(Boolean).slice(1);
    for (let i = parts.length - 2; i >= 0; i--) {
      if (parts[i] === "merge_requests" && /^\d+$/.test(parts[i + 1])) {
        const repo = cleanRepo(link, accounts);
        return repo ? `${repo}#${parts[i + 1]}` : null;
      }
      if ((parts[i] === "pull" || parts[i] === "pulls") && /^\d+$/.test(parts[i + 1]) && i >= 2) return `${parts.slice(0, i).join("/")}#${parts[i + 1]}`;
    }
    return null;
  }
  const k = t.replace(/^[`"'<(\[]+|[`"'>)\].,，。]+$/g, "").replace(/\s+/g, "");
  return /^[^/#!\s]+(\/[^/#!\s]+)+[#!]\d+$/.test(k) ? k.replace("!", "#") : null;
}

/** Review this PR's commit again with an engine and model picked for it. */
function AgainWithDialog({ r, onClose }: { r: Row; onClose: (sent: boolean) => void }) {
  const { toast } = useStore();
  const [choice, setChoice] = useState<EngineChoice>({ engine: r.engine || "", model: "" });
  const [busy, setBusy] = useState(false);
  const go = async () => {
    setBusy(true);
    try { await api.track(r.key, true, choice.engine, choice.model, r.account); toast(t("rv.again_started")); onClose(true); }
    catch (e) { toast(errText(e), "bad"); setBusy(false); }
  };
  return (
    <Dialog title={t("rv.again_with_title")} onClose={() => onClose(false)}
      footer={<><Button onClick={() => onClose(false)}>{t("btn.cancel")}</Button>
        <Button kind="primary" icon="refresh" busy={busy} onClick={go}>{t("rv.again")}</Button></>}>
      <p class="muted">{t("rv.again_with_hint")}</p>
      <EngineChoicePicker value={choice} onChange={setChoice} />
    </Dialog>
  );
}

/** `onClose(k)`: closed after starting a review of `k`, which the page then opens. */
function HandDialog({ onClose }: { onClose: (started?: string) => void }) {
  const [linked,setLinked] = useState(false);
  const { loaded } = useStore();
  const accounts = loaded.config.forges;
  const [pr, setPr] = useState("");
  const [msg, setMsg] = useState<{ tone: "info" | "good" | "bad"; text: string } | null>(null);
  const [running, setRunning] = useState(false);
  const [started, setStarted] = useState<string | null>(null);
  const [choice, setChoice] = useState<EngineChoice>({ engine: "", model: "" });
  const [choosing, setChoosing] = useState(false);
  const key = recognizePr(pr, accounts);
  if (linked) return <LinkedDialog initial={pr} onBack={() => setLinked(false)} onClose={onClose} />;
  const review = async () => {
    if (!key || running || started) return;
    setRunning(true); setMsg(null);
    try { const k = await api.track(pr, false, choice.engine, choice.model); setMsg({ tone: "good", text: t("hand.started", { k }) }); setStarted(k); }
    catch (e) { setMsg({ tone: "bad", text: errText(e) }); }
    finally { setRunning(false); }
  };
  return (
    // closing it (×, Esc, outside) opens nothing: only "Open this review" does
    <Dialog title={t("hand.title")} onClose={() => onClose()}>
      <p class="muted">{t("hand.intro")}</p>
      <button class="link small" disabled={running||!!started} onClick={() => setLinked(true)}>{t("link.title")}</button>
      <div onKeyDown={(e) => { if (e.key === "Enter") review(); }}>
        <TextInput value={pr} onInput={(v) => { setPr(v); setStarted(null); setMsg(null); }}
          placeholder={accounts?.find(a => a.enabled)?.kind === "gitlab" ? "group/project!123" : "https://github.com/owner/repo/pull/123"} mono autoFocus />
      </div>
      <p class={`small ${key ? "hand-key" : "muted"}`}>{pr.trim() ? (key ? t("hand.recognized", { k: key }) : t("hand.unrecognized")) : t("hand.formats")}</p>
      {/* optional: most reviews take an engine switched on at random */}
      {choosing ? <EngineChoicePicker value={choice} onChange={(c) => { setChoice(c); setStarted(null); }} />
        : <button class="link small hand-choose" onClick={() => setChoosing(true)}>{t("pick.choose_engine")}</button>}
      <div class="hand-main">
        {started ? <Button kind="primary" onClick={() => onClose(started)}>{t("hand.see_review")}</Button>
          : <Button kind="primary" icon="play" busy={running} disabled={!key} onClick={review}>{t("hand.review")}</Button>}
      </div>
      {msg && <Note tone={msg.tone}>{msg.text}</Note>}
    </Dialog>
  );
}
