// Reviews: search and filter on the left, the selected review on the right; "review a PR by hand" as a dialog.
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { createPortal } from "preact/compat";
import type { ComponentChildren } from "preact";
import { api, type Account, type Config, type Row } from "../api";
import { useStore } from "../store";
import { Icon, Tile } from "../icons";
import { ago, cacheLabel, duration, t, type Key } from "../i18n";
import { Button, cleanRepo, Dialog, Empty, InfoTip, Note, TextInput, errText } from "../ui";
import { SEV, isApproved, isNotApproved, isOpen, needsYou, sevCounts } from "../derive";
import { EngineChoicePicker, type EngineChoice } from "../components/engine-choice";
import { FindingFeedback } from "../components/finding-feedback";
import { AuthorAvatar } from "../components/author-avatar";
import { LinkedDialog, LinkedPanel } from "../components/linked-review";
import { displaySummary, disputeNotes, failedStage, failureKind, findingTrace, foundBy, hasProcess, needsSecondModel, reviewHistory, reviewMode, splitRaised, taskKey } from "../review-execution";
import { CheckList, ReviewProgress, failureExplanation, taskName } from "../components/review-execution";
import { ReviewRow, prState, statusLabel, tone } from "../components/review-row";
import { OverviewPane, dayLabel } from "./overview";

/** "15:30" today, "11-20 15:30" another day. */
export function clock(ts: number): string {
  const d = new Date(ts * 1000), now = new Date();
  const hm = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
  return d.toDateString() === now.toDateString() ? hm : `${d.getMonth() + 1}-${d.getDate()} ${hm}`;
}

type Filter = "all" | "approved" | "commented" | "active" | "failed" | "needs";
const quickFilters = ["all", "needs", "active"] as const;
const match: Record<Filter, (r: Row) => boolean> = {
  all: () => true,
  approved: isApproved,
  // Once a PR is merged or closed it no longer needs attention, so "Not approved" focuses on open PRs only.
  commented: (r) => isOpen(r) && isNotApproved(r),
  active: (r) => ["queued", "reviewing", "awaiting_ci", "retry"].includes(r.status),
  failed: (r) => isOpen(r) && r.status === "failed" && !r.disputed && !r.manual_review,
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

// A historical failed round is useful inside a review's details, but it should not make the list look broken after
// the PR has completed. Only current, unresolved review failures belong in this notice. The provider route and HTTP
// response remain in the review details.
function currentServiceFailure(r: Row): boolean {
  if (!isOpen(r) || r.status !== "failed" || r.disputed || r.manual_review) return false;
  return /\bHTTP\s+(?:502|503|504)\b/i.test(r.error ?? "");
}

function sharedServiceFailure(rows: Row[]) {
  const now = Date.now() / 1000;
  const affected = rows.filter((r) => now - r.at <= 7 * 86400 && currentServiceFailure(r));
  return affected.length >= 2 ? affected.length : 0;
}

export function ReviewsPage() {
  const { ov, review, go, catalog, refresh } = useStore();
  const [q, setQ] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [engineFilter, setEngineFilter] = useState<{ engine: string; model?: string } | null>(null);
  const [hand, setHand] = useState(review === "__hand__");
  // a PR just sent for review by hand: opened as soon as its row is there (it may take a poll to appear)
  const [want, setWant] = useState<string | null>(null);
  const scrollTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { if (scrollTimer.current) clearTimeout(scrollTimer.current); }, []);
  useEffect(() => {
    const r = want && ov.rows.find((x) => x.key === want || `${x.account}/${x.key}` === want);
    if (r) {
      setWant(null); setQ(""); setFilter("all"); setEngineFilter(null); go("reviews", `${r.account}/${r.key}`);
      // it may sit far down the list
      if (scrollTimer.current) clearTimeout(scrollTimer.current);
      scrollTimer.current = setTimeout(() => {
        scrollTimer.current = null;
        document.querySelector(".split-list .review-row.selected")?.scrollIntoView({ block: "nearest" });
      }, 50);
    }
  }, [want, ov.rows]);
  useEffect(() => {
    if (review === "__hand__") { setHand(true); go("reviews", null as unknown as string); }
    // the overview's "N more" opens the list filtered
    if (review?.startsWith("__filter:")) { setFilter(review.slice(9) as Filter); setEngineFilter(null); go("reviews", null as unknown as string); }
    // the overview's engine comparison row opens the list filtered to that engine or model
    if (review?.startsWith("__engine:")) { setEngineFilter({ engine: review.slice(9) }); setFilter("all"); go("reviews", null as unknown as string); }
    if (review?.startsWith("__model:")) {
      const [engine, model = ""] = review.slice(8).split("\n");
      setEngineFilter({ engine, model }); setFilter("all"); go("reviews", null as unknown as string);
    }
    // a review's repository or author menu: "only this repository / this person", the review stays open
    if (review?.startsWith("__search:")) {
      const [needle, keep] = review.slice(9).split("\n");
      setQ(needle); setFilter("all"); setEngineFilter(null); go("reviews", keep);
    }
  }, [review]);

  const candidates = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return ov.rows.filter((r) => {
      if (engineFilter) {
        const { engine, model } = engineFilter;
        const ok = model === undefined
          ? r.engine === engine || r.rounds.some((x) => x.engine === engine)
          : r.rounds.some((x) => (x.engine || r.engine) === engine && (x.model ?? "") === model)
            || (r.rounds.length === 0 && r.engine === engine && model === "");
        if (!ok) return false;
      }
      return !needle || [r.title, r.key, r.author].some((x) => x.toLowerCase().includes(needle));
    });
  }, [ov.rows, q, engineFilter]);
  const rows = useMemo(() => candidates.filter(match[filter]), [candidates, filter]);
  const serviceFailureCount = useMemo(() => sharedServiceFailure(ov.rows), [ov.rows]);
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
          <div class="segmented review-filters" role="group" aria-label={t("run.toggle_filters")}>
            {quickFilters.map((f) => <button key={f} aria-pressed={filter === f} class={filter === f ? "on" : ""}
              onClick={() => setFilter(f)}>
              {f === "needs" ? t("run.quick") : filterName(f)} <span>{candidates.filter(match[f]).length}</span>
            </button>)}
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
          {!quickFilters.some((f) => f === filter) && (
            <div class="filter-bar"><Icon name="filter" size={14} /><span class="grow">{filterName(filter)}</span>
              <button class="icon-btn" aria-label={t("rv.f.clear")} title={t("rv.f.clear")} onClick={() => setFilter("all")}><Icon name="x" size={14} /></button></div>
          )}
          {serviceFailureCount > 0 && (
            <div class="filter-bar incident-bar">
              <Icon name="alert" size={14} />
              <span class="grow"><b>{t("rv.shared_failure_title", { n: serviceFailureCount })}</b><span class="small">{t("rv.shared_failure_body")}</span></span>
              {filter !== "failed" && <Button small kind="quiet" onClick={() => setFilter("failed")}>{t("rv.shared_failure_action")}</Button>}
              <Button small kind="quiet" onClick={() => go("plugins")}>{t("rv.shared_failure_settings")}</Button>
            </div>
          )}
          {engineFilter && (
            <div class="filter-bar info"><Tile icon={catalog.find((p) => p.id === engineFilter.engine)?.icon ?? "plugin"} size={15} />
              <span class="grow ellipsis">{t("rv.f.engine", { e: `${catalog.find((p) => p.id === engineFilter.engine)?.name ?? engineFilter.engine}${engineFilter.model !== undefined ? ` · ${engineFilter.model || t("ov.eng.default_model")}` : ""}` })}</span>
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

export { splitRaised };

type RoundProps = { rounds: Round[]; round?: Round; onOpenRound?: (round: Round) => void };

/** The findings of one review: the PR's own worst first, then the pre-existing ones as a group of their own. */
function FindingList({ findings, run, rounds, round, onOpenRound }: { findings: Row["findings"]; run: Row["execution"] } & RoundProps) {
  if (findings.length === 0) return <p class="muted">{t("rv.no_findings")}</p>;
  const own = findings.filter((f) => f.introduced_by_pr);
  const old = findings.filter((f) => !f.introduced_by_pr);
  return (
    <>
      {own.length > 0 ? <FindingItems findings={own} run={run} rounds={rounds} round={round} onOpenRound={onOpenRound} /> : <p class="muted">{t("rv.no_own")}</p>}
      {/* issues that were there before the PR: their own heading saying they do not hold the approval, and each one
          tagged, so none reads as the author's */}
      {old.length > 0 && (
        <div class="old-group">
          <h4 class="old-head title-line">{t("rv.old")}&nbsp;<span class="muted">{old.length}</span><InfoTip text={t("rv.old_note")} /></h4>
          <FindingItems findings={old} run={run} rounds={rounds} round={round} onOpenRound={onOpenRound} />
        </div>
      )}
    </>
  );
}

function FindingRow({ f, trace, path, initialOpen, run, onOpenRound }: {
  f: Row["findings"][number];
  trace: ReturnType<typeof findingTrace>;
  path: string;
  initialOpen: boolean;
  run: Row["execution"];
  onOpenRound?: (round: Round) => void;
}) {
  const [open, setOpen] = useState(initialOpen);
  const { title, raised, status, earlier, renamed } = trace;
  const tag = status === "partially_fixed" ? { cls: "raised partial", label: t("rv.partially_fixed"), tip: t("rv.partially_fixed_tip") }
    : status === "disputed" ? { cls: "raised disputed", label: t("rv.disputed"), tip: t("rv.disputed_tip") }
      : status === "still_open" ? { cls: "raised", label: t("rv.still_open"), tip: t("rv.still_open_tip") }
        : raised ? { cls: "raised", label: t("rv.raised"), tip: t("rv.raised_tip") } : undefined;
  const prev = earlier[0];
  const by = foundBy(run, f.found_by).map(taskName);
  const label = <span class="finding-heading">
    <span class={`sev ${f.severity}`}>{t(`sev.${f.severity}` as Key)}</span>
    <span class="grow">{title}{tag && <span class={tag.cls} title={tag.tip}>{tag.label}</span>}
      {path && <span class="find-path mono small muted" title={path}><bdi>{path}</bdi></span>}
      {renamed && prev && <span class="find-trace small muted">
        {onOpenRound
          ? <button type="button" class="link mono" onClick={(e) => { e.preventDefault(); e.stopPropagation(); onOpenRound(prev.round); }}>
            {t("rv.continued_from", { sha: prev.round.sha })}
          </button>
          : t("rv.continued_from", { sha: prev.round.sha })}
        {prev.title}
      </span>}
      {by.length > 0 && <span class="find-source small muted">{t("run.found_by", { x: by.join(t("run.found_by_sep")) })}</span>}
    </span>
  </span>;
  return <li class={f.introduced_by_pr ? "" : "old"}>
    {f.body || f.verification || earlier.length > 0 ? <details open={open}
      onToggle={(e) => setOpen((e.currentTarget as HTMLDetailsElement).open)}>
      <summary>{label}<Icon name="chevron" size={14} /></summary>
      <div class="finding-body">
        {f.body && <p>{f.body}</p>}
        {f.verification && f.verification !== f.body && <>
          <h4>{t("run.verification")}</h4><p>{f.verification}</p>
        </>}
        {earlier.length > 0 && <>
          <h4>{t("rv.related_history")}</h4>
          <ul class="finding-history">
            {earlier.map((h, j) => {
              const hPath = h.finding.path && (h.finding.line ? `${h.finding.path}:${h.finding.line}` : h.finding.path);
              return <li key={`${h.round.run_id}|${h.round.sha}|${h.round.at}|${j}`}>
                {onOpenRound
                  ? <button type="button" class="link mono" onClick={() => onOpenRound(h.round)}>{h.round.sha}</button>
                  : <span class="mono">{h.round.sha}</span>}
                {hPath && <span class="mono muted"><bdi>{hPath}</bdi></span>}
                <span>{h.title}</span>
              </li>;
            })}
          </ul>
        </>}
      </div>
    </details> : label}
    {f.feedback && <FindingFeedback key={f.feedback.run + f.feedback.issue} value={f.feedback} title={f.title} />}
  </li>;
}

function FindingItems({ findings, run, rounds, round, onOpenRound }: { findings: Row["findings"]; run: Row["execution"] } & RoundProps) {
  const seen = new Map<string, number>();
  const rows = [...findings]
    .sort((a, b) => SEV.indexOf(a.severity as never) - SEV.indexOf(b.severity as never))
    .map((f, i) => {
      const trace = findingTrace(f, rounds, round);
      const path = f.path ? (f.line ? `${f.path}:${f.line}` : f.path) : "";
      const base = `${f.issue_id || path}|${trace.title}|${f.line ?? ""}`;
      const count = seen.get(base) ?? 0;
      seen.set(base, count + 1);
      const key = count === 0 ? base : `${base}#${count}`;
      return { f, i, trace, path, key };
    });
  return (
    <ul class="findings">
      {rows.map(({ f, i, trace, path, key }) => (
        <FindingRow key={key} f={f} trace={trace} path={path} initialOpen={i === 0 && f.introduced_by_pr} run={run} onOpenRound={onOpenRound} />
      ))}
    </ul>
  );
}

function CurrentFindings({ findings, run, rounds, round, onOpenRound }: { findings: Row["findings"]; run: Row["execution"] } & RoundProps) {
  const [filter, setFilter] = useState("");
  const levels = SEV.filter(s => findings.some(f => f.severity === s));
  const active = levels.some(s => s === filter) ? filter : "";
  if (findings.length === 0) return <p class="muted">{t("rv.no_findings")}</p>;
  return <section>
    <div class="review-section-title">
      <h3>{t("run.findings")} <span class="muted small">{findings.length}</span></h3>
      {levels.length > 1 && <div class="segmented severity-filter">
        {["", ...levels].map(s => <button key={s} class={active === s ? "on" : ""} aria-pressed={active === s}
          onClick={() => setFilter(s)}>{s ? t(`sev.${s}` as Key) : t("rv.all")}</button>)}
      </div>}
    </div>
    <FindingList findings={active ? findings.filter(f => f.severity === active) : findings} run={run} rounds={rounds} round={round} onOpenRound={onOpenRound} />
  </section>;
}

type Round = Row["rounds"][number];

/** One round's issues by severity, in the same tags as the list below. Issues older than the PR are counted apart. */
function IssueCounts({ findings }: { findings: Row["findings"] }) {
  const own = findings.filter((f) => f.introduced_by_pr);
  const c = sevCounts(own);
  const old = findings.length - own.length;
  if (!findings.length) return <span class="muted">{t("rd.no_findings")}</span>;
  return <>
    {SEV.filter((k) => c[k] > 0).map((k) => {
      const full = t(`rv.n_${k}` as Key, { n: c[k] });
      return <span key={k} class={`sev ${k}`} title={full} aria-label={full} role="img">{t(`sev.${k}` as Key)} <b>{c[k]}</b></span>;
    })}
    {old > 0 && <span class="muted small">{t("rv.n_old", { n: old })}</span>}
  </>;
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

const LIST_W = { def: 324, min: 300, store: "reviews.listW" };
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
  const [pos, setPos] = useState({ left: -9999, top: -9999 });
  const wrap = useRef<HTMLDivElement>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLUListElement>(null);
  useLayoutEffect(() => {
    if (!open) { setPos({ left: -9999, top: -9999 }); return; }
    if (!btn.current || !menu.current) return;
    const r = btn.current.getBoundingClientRect();
    const m = menu.current.getBoundingClientRect();
    const pad = 8;
    const wantLeft = left ? r.left : r.right - m.width;
    const x = Math.max(pad, Math.min(wantLeft, window.innerWidth - m.width - pad));
    const below = r.bottom + 4;
    const above = r.top - 4 - m.height;
    const y = below + m.height > window.innerHeight - pad && above >= pad
      ? above
      : Math.max(pad, Math.min(below, window.innerHeight - m.height - pad));
    setPos({ left: x, top: y });
  }, [open, left]);
  useEffect(() => {
    if (!open) return;
    const away = (e: Event) => {
      const target = e.target as Node;
      if (!wrap.current?.contains(target) && !menu.current?.contains(target)) setOpen(false);
    };
    // The menu is portaled with position: fixed, so anything scrolling outside it closes it.
    const onScroll = (e: Event) => {
      if (!menu.current?.contains(e.target as Node)) setOpen(false);
    };
    const onResize = () => setOpen(false);
    document.addEventListener("mousedown", away, true);
    document.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onResize);
    menu.current?.querySelector<HTMLElement>("button")?.focus({ preventScroll: true });
    return () => {
      document.removeEventListener("mousedown", away, true);
      document.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onResize);
    };
  }, [open]);
  if (items.length === 0) return null;
  const close = () => { setOpen(false); btn.current?.focus(); };
  const onMenuKey = (e: KeyboardEvent) => {
    const all = [...(menu.current?.querySelectorAll<HTMLElement>("button") ?? [])];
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
      <button ref={btn} class={triggerClass} aria-label={label} title={label} aria-haspopup="menu" aria-expanded={open}
        onClick={() => setOpen(!open)} onKeyDown={(e) => {
          if (e.key === "Escape" && open) { e.preventDefault(); setOpen(false); }
          if (e.key === "ArrowDown" && !open) { e.preventDefault(); setOpen(true); }
        }}>{trigger}</button>
      {open && createPortal(
        <ul ref={menu} class={`select-menu more-menu${left ? " left" : ""}`} role="menu"
          style={{ left: pos.left, top: pos.top }} onKeyDown={onMenuKey}>
          {items.map((it, i) => it === "-" ? <li key={i} class="menu-line" role="separator" /> : (
            <li key={i} role="none" class={it.danger ? "danger" : ""}>
              <button role="menuitem" class="menu-item" onMouseDown={(e) => e.preventDefault()}
                onClick={() => { close(); it.onClick(); }}><Icon name={it.icon} size={14} /><span>{it.label}</span></button>
            </li>
          ))}
        </ul>,
        document.body,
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
  return <PopMenu items={items} label={r.key} left triggerClass="who-chip"
    trigger={<><span class="ellipsis">{repo}</span><span>{r.key.slice(repo.length)}</span><Icon name="chevron" size={12} /></>} />;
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
    <PopMenu items={items} label={who} left triggerClass="who-chip" trigger={<><AuthorAvatar account={r.account} author={who} size={16} /><span class="ellipsis">{who}</span><Icon name="chevron" size={12} /></>} />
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
  if (!detail && error) return <Empty icon="info" action={<Button onClick={() => setRetry((n) => n + 1)}>{t("btn.retry")}</Button>}>{error}</Empty>;
  if (!detail) return <span class="spinner" />;
  return <>
    {error && <Note tone="warn">{error} <Button small onClick={() => setRetry((n) => n + 1)}>{t("btn.retry")}</Button></Note>}
    <Detail key={detail.head} r={detail} />
  </>;
}

export function Detail({ r }: { r: Row }) {
  const { catalog, toast, refresh, go } = useStore();
  const waiting = r.status === "retry" && r.wait_until > 0;
  const issue = r.status === "failed" && !r.event && r.error ? failedStage(r.execution) : undefined;
  const checkId = issue?.failed.engine || r.engine;
  const checkEngine = <Button small onClick={() => go("plugins", `__plugin:engine:${checkId}`)}>{t("rv.check_engine")}</Button>;
  const summaryText = (s: string) => displaySummary(s, t("rv.full_bugs"), t("rv.full_second"));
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
  const [pendingAction, setPendingAction] = useState<"" | "approve" | "withdraw">("");
  const prevBusy = useRef(r.direct_busy);
  const timers = useRef<ReturnType<typeof setTimeout>[]>([]);
  useEffect(() => () => { timers.current.forEach(clearTimeout); timers.current = []; }, []);
  useEffect(() => { setConfirm(""); setPendingAction(""); setDelivery(null); }, [r.account, r.key, r.head, r.status]);
  useEffect(() => {
    if (prevBusy.current && !r.direct_busy) setPendingAction("");
    prevBusy.current = r.direct_busy;
  }, [r.direct_busy]);
  useEffect(() => { setPendingAction(""); }, [r.action_msg, r.my_approvals]);
  const later = () => {
    for (const ms of [800, 2500, 6000]) timers.current.push(setTimeout(refresh, ms));
  };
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
    setPendingAction(what);
    try {
      if (what === "approve") await api.approve(r.account, r.key, r.head); else await api.withdraw(r.account, r.key);
      toast(t(what === "approve" ? "rv.approve_sent" : "rv.withdraw_sent"));
      later();
    } catch (e) { setPendingAction(""); toast(errText(e), "bad"); }
  };
  const pname = (id: string) => catalog.find((p) => p.id === id)?.name ?? id;
  const humanPname = (id: string) => {
    const name = pname(id);
    return id.startsWith("api:") && name === id ? t("rv.ai_service") : name;
  };
  // which engine and model ran a round (an approval given without a review has neither)
  // Provider internals and model ids remain available in the execution details. The result header stays human-readable.
  const who = (x: Round) => reviewMode(x.execution) ? t(`run.mode_${reviewMode(x.execution)!}`) : x.engine ? humanPname(x.engine) : x.summary ? humanPname(r.engine) : "";
  // how much of the round's input came from the prompt cache, when the engine said; the token counts on hover
  const cache = (x: Round) => { const c = cacheLabel(x.input_tokens, x.cached_tokens); return c && <> · <span title={c.tip}>{c.text}</span></>; };
  // a single agent's review has no process tab: its model and calls go on the result line
  const singleUsage = (x: Round) => x.execution && !hasProcess(x.execution) && <>
    {x.model && <> · {x.model}</>}{x.execution.requests > 0 && <> · {t("run.request_count", { n: x.execution.requests })}</>}</>;
  const { pending, current: latest, previous } = reviewHistory(r);
  const currentRound = latest ?? (!pending && r.head
    ? r.rounds.find((x) => (!!r.sha && x.sha === r.sha) || (x.sha.length >= 4 && r.head.startsWith(x.sha)))
    : undefined);
  const [tab, setTab] = useState<"summary" | "history">("summary");
  const [prior, setPrior] = useState<{ round: Round; seq: number } | undefined>();
  const [openRounds, setOpenRounds] = useState<Set<string>>(() => new Set());
  const openSeq = useRef(0);
  const root = useRef<HTMLElement>(null);
  const roundId = (x: Round) => `${x.run_id}|${x.sha}|${x.at}`;
  const showCheck = (task: string) => {
    const row = Array.from(root.current?.querySelectorAll<HTMLDetailsElement>("[data-task]") ?? []).find((x) => x.dataset.task === task);
    if (row) { row.open = true; row.scrollIntoView({ block: "nearest" }); }
  };
  const show = (value: typeof tab, round?: Round) => {
    if (round) {
      const rid = roundId(round);
      setOpenRounds((prev) => {
        if (prev.has(rid)) return prev;
        const next = new Set(prev);
        next.add(rid);
        return next;
      });
      setPrior({ round, seq: ++openSeq.current });
    } else {
      setPrior(undefined);
    }
    setTab(value);
  };
  useEffect(() => {
    const pane = root.current?.closest(".split-detail");
    if (pane && !prior) pane.scrollTop = 0;
    if (prior) {
      const rid = roundId(prior.round);
      const target = Array.from(root.current?.querySelectorAll<HTMLDetailsElement>("details.round[data-round]") ?? [])
        .find((el) => el.dataset.round === rid);
      if (target) {
        target.open = true;
        target.scrollIntoView({ block: "nearest" });
      }
    }
  }, [tab, prior]);
  const execution = r.execution;
  const risks = (findings: Row["findings"]) => {
    const counts = sevCounts(findings.filter(f => f.introduced_by_pr));
    return [counts.high && t("rv.n_high", { n: counts.high }), counts.medium && t("rv.n_medium", { n: counts.medium })]
      .filter(Boolean).join(" · ");
  };
  const risk = risks(r.findings);
  const busyAction = r.direct_busy || !!pendingAction;
  const canConfirm = canApprove && !busyAction;
  const more: MenuItem[] = [
    ...(canConfirm ? [{ label: t("rv.approve"), icon: "check", onClick: () => setConfirm("approve") }] : []),
    ...(canAgain ? [{ label: t("rv.again_with"), icon: "refresh", onClick: () => setPicking(true) }] : []),
    ...(canWithdraw ? [{ label: t("rv.withdraw"), icon: "x", danger: true, onClick: () => setConfirm("withdraw") }] : []),
  ];
  return (
    <article class="detail" ref={root}>
      <header>
        <div class="review-source">
          <div class="detail-src" title={`${pname(r.platform)} · ${r.account}`}>
            <Tile icon={catalog.find((p) => p.id === r.platform)?.icon ?? "plugin"} size={16} />
            <RepoMenu r={r} />
          </div>
          <div class="detail-actions">
            {r.url && <Button small kind="quiet" icon="external" onClick={() => api.url(r.url)}>{t("btn.open_pr")}</Button>}
            {r.review_url && <Button small kind="quiet" icon="external" onClick={() => api.url(r.review_url!)}>
              {t(pending || !r.event ? "btn.open_last_review" : "btn.open_review")}</Button>}
            {canAgain && <Button small icon="refresh" onClick={again}>{t("rv.again")}</Button>}
            <MoreMenu items={more} />
          </div>
        </div>
        <h2>{r.title || r.key}</h2>
        <div class="muted small detail-sub">
          <AuthorMenu r={r} />
          {r.sha && <span class="meta-item mono" title={r.head}><span class="sep">·</span>{r.sha}</span>}
          {r.queued_at > 0 && <span class="meta-item" title={new Date(r.queued_at * 1000).toLocaleString()}>
            <span class="sep">·</span>{t("rd.requested", { time: ago(r.queued_at) })}
          </span>}
          {prState(r) && r.pr_state !== "open" && <span class="meta-item"><span class="sep">·</span><span class={`state-label ${prState(r)!.tone}`}>{prState(r)!.text}</span></span>}
          {busyAction && <span class="meta-item"><span class="spinner" />{t("run.approving")}</span>}
        </div>
        <div class="review-tabs" role="group" aria-label={t("rv.title")}>
          <button aria-pressed={tab === "summary"} onClick={() => show("summary")}>
            {t(pending ? "run.progress" : "run.latest_review")}
          </button>
          <button aria-pressed={tab === "history"} onClick={() => show("history")}>
            {t("run.history")}{r.rounds.length > 0 && <small>{r.rounds.length}</small>}
          </button>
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
          {confirm === "approve" && pending && <Note tone="warn">{t("run.ongoing")}</Note>}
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
      {tab === "summary" && <>
        {pending ? <ReviewProgress r={r} engine={r.running_engine ? humanPname(r.running_engine) : ""}
          deadline={execution ? clock(execution.deadline) : ""} />
          : <div class="review-box run-status">
            <div class="run-title">
              <span class={`run-symbol ${tone(r)}`}>
                <Icon name={tone(r) === "good" ? "check-circle" : ["bad", "warn"].includes(tone(r)) ? "alert" : "info"} size={20} />
              </span>
              <div class="grow">
                <h3>{issue && latest?.has_summary ? t("rv.partial_result") : statusLabel(r)}{risk && <> · {risk}</>}</h3>
                {latest && <div class="muted small">
                  {ago(latest.at)}{who(latest) && <> · {who(latest)}</>}
                  {roundOutcome(latest).text !== statusLabel(r) && <> · {roundOutcome(latest).text}</>}
                  {singleUsage(latest)}{cache(latest)}{latest.duration_s != null && <> · {t("rd.duration", { time: duration(latest.duration_s) })}</>}
                </div>}
              </div>
            </div>
            {r.summary && <p class="summary">{summaryText(r.summary)}</p>}
            {r.reasons.length > 0 && !(r.status === "closed" && !r.event && r.summary) &&
              <div class={`reasons-box${r.direct ? " muted" : ""}`}><Icon name="alert" size={15} />
                <span>{(r.direct || r.status === "closed") && <b>{t(r.direct ? "rv.direct_why" : "rv.closed_note")}</b>}{r.reasons.join(" · ")}</span>
              </div>}
          </div>}
        {waiting && <Note tone="warn">{r.wait_signin ? <><p>{t("rv.signin_wait")}</p>{checkEngine}</> : t("rv.quota_wait", { at: clock(r.wait_until) })}</Note>}
        {/* a new review is running: the last one's failure is history (it stays in the rounds below), not news */}
        {r.disputed && <Note tone="warn"><b>{t("ov.disputed_hint")}</b><p>{r.error}</p></Note>}
        {!r.disputed && r.error && !["queued", "reviewing"].includes(r.status) && (waiting ? <p class="muted small" style={{ wordBreak: "break-word" }}>{r.error}</p> : (
          <Note tone={r.manual_review || r.retry_at > 0 ? "warn" : "bad"}>
            {r.manual_review && <b>{t("ov.disputed_hint")}</b>}
            {issue ? <>
              <b>{t("rv.failed_at", { task: taskName(issue.failed) })}</b>
              {latest?.has_summary && <p>{t("rv.kept", { done: issue.completed, total: issue.total })}</p>}
              <p class="run-failure"><b>{t("rv.failure_reason")}</b>{failureExplanation(r.error)}</p>
              <details class="err-detail"><summary>{t("rv.error_detail")}</summary><p class="mono small">{r.error}</p></details>
              <div class="row-buttons">
                <Button small onClick={() => showCheck(taskKey(issue.failed))}>{t("rv.inspect_task")}</Button>
                {issue.failed.engine && issue.failed.state === "failed" && !r.native_gemini_required?.length && checkEngine}
              </div>
            </> : r.manual_review ? <>
              <p class="run-failure">{r.error}</p>
              {needsSecondModel(r.error) && <div class="row-buttons">
                <Button small onClick={() => go("plugins")}>{t("rv.enable_model")}</Button>
                <Button small kind="quiet" onClick={() => go("settings")}>{t("rv.change_policy")}</Button>
              </div>}
            </> : r.retry_at > 0 ? <>
              <p>{failureExplanation(r.error)}</p>
              <p>{t("rv.resumes", { at: clock(r.retry_at) })}</p>
              <details class="err-detail"><summary>{t("rv.error_detail")}</summary><p class="mono small">{r.error}</p></details>
            </> : <>
              <p>{t("rv.failed_note")}</p>
              <details class="err-detail"><summary>{t("rv.error_detail")}</summary><p class="mono small">{r.error}</p></details>
              {checkEngine}
            </>}
          </Note>
        ))}
        {!pending && r.native_gemini_required?.map(id => <Note key={id} tone="warn">
          <p>{t("rv.protocol", { engine: humanPname(id) })}</p>
          <Button small onClick={() => go("plugins", `__plugin:engine:${id}`)}>{t("rv.native_settings")}</Button>
        </Note>)}
        {!pending && (r.summary || r.findings.length > 0) &&
          <CurrentFindings findings={r.findings} run={execution} rounds={r.rounds} round={currentRound} onOpenRound={(target) => show("history", target)} />}
        {r.disputed && r.checks.length > 0 && <section>
          <div class="review-section-title"><h3>{t("run.evidence")}</h3></div>
          {disputeNotes(r.checks).map((x, i) => <Note key={i}>{x}</Note>)}
        </section>}
        {execution && hasProcess(execution) && (!pending || execution.active) &&
          <CheckList run={execution} findings={pending ? undefined : r.findings} agentName={humanPname} />}
        {!latest && previous && <section>
          <div class="review-section-title">
            <h3>{t("run.previous")}</h3>
            <button class="link small" onClick={() => show("history")}>{t("run.history")} <Icon name="chevron" size={13} /></button>
          </div>
          <button class="run-row review-box last-review" onClick={() => show("history", previous)}>
            <Icon name="pr" size={16} />
            <span class="grow"><span class="mono">{previous.sha}</span> · {ago(previous.at)} · {roundOutcome(previous).text}
              <span class="muted small">{t("run.past_only")}</span></span>
            <span class="muted small">{risks(previous.findings) || t("rd.n_findings", { n: previous.findings.length })}</span><Icon name="chevron" size={14} />
          </button>
        </section>}
      </>}
      {tab === "history" && <>
        {r.rounds.length === 0 && <p class="muted">{t("run.no_history")}</p>}
        {r.rounds.map((x) => {
          const o = roundOutcome(x);
          const n = x.findings.length;
          // fold only unchanged issues already raised before; partially fixed, disputed or reworded follow-ups stay visible
          const folded = (f: Row["findings"][number]) => {
            const tr = findingTrace(f, r.rounds, x);
            return tr.raised && !tr.updated;
          };
          const fresh = x.findings.filter((f) => !folded(f));
          const again = x.findings.filter(folded);
          const brandNew = fresh.filter((f) => {
            const tr = findingTrace(f, r.rounds, x);
            return !tr.raised && !tr.status;
          }).length;
          const rid = roundId(x);
          return (
            <section key={rid} class="rounds">
              <h3 class="round-title"><span class="mono">{x.sha}</span>
                <span class="muted small" title={clock(x.at)}>{ago(x.at)}</span>
                {x === latest && <span class="state-label small">{t("run.latest")}</span>}</h3>
              <details class="round" data-round={rid} open={openRounds.has(rid)}
                onToggle={(e) => {
                  const isOpen = (e.currentTarget as HTMLDetailsElement).open;
                  setOpenRounds((prev) => {
                    if (prev.has(rid) === isOpen) return prev;
                    const next = new Set(prev);
                    if (isOpen) next.add(rid); else next.delete(rid);
                    return next;
                  });
                }}>
                <summary>
                  <span class={`state-label round-outcome ${o.tone}`}>{o.text}</span>
                  <span class="grow round-counts">{!x.error && <IssueCounts findings={x.findings} />}{again.length > 0 && brandNew > 0 && <span class="muted small">{t("rd.n_new", { n: brandNew })}</span>}</span>
                  <span class="muted small round-who">{[who(x), x.duration_s != null && duration(x.duration_s)].filter(Boolean).join(" · ")}</span>
                  <Icon name="chevron" size={14} />
                </summary>
                <div class="round-body">
                  {x.error && <p class="round-failure">{/[\u4e00-\u9fff]/.test(x.error) && !failureKind(x.error) ? x.error : failureExplanation(x.error, "rv.failed_note")}</p>}
                  {x.summary && <p class="summary">{summaryText(x.summary)}</p>}
                  {(x.summary || n > 0) && (again.length === 0 ? <FindingList findings={x.findings} run={x.execution} rounds={r.rounds} round={x} onOpenRound={(target) => show("history", target)} /> : <>
                    {fresh.length > 0 && <FindingList findings={fresh} run={x.execution} rounds={r.rounds} round={x} onOpenRound={(target) => show("history", target)} />}
                    <details class="raised-fold"><summary><Icon name="chevron" size={13} />{t(fresh.length ? "rd.more_raised" : "rd.all_raised", { n: again.length })}</summary>
                      <FindingList findings={again} run={x.execution} rounds={r.rounds} round={x} onOpenRound={(target) => show("history", target)} /></details>
                  </>)}
                  {x.execution && hasProcess(x.execution) && <CheckList run={x.execution} findings={x.findings} agentName={humanPname} />}
                  <div class="round-links">
                    <span class="muted small">{hasProcess(x.execution) ? cacheLabel(x.input_tokens, x.cached_tokens)?.text : <>
                      {[x.model, !!x.execution?.requests && t("run.request_count", { n: x.execution.requests })].filter(Boolean).join(" · ")}{cache(x)}</>}</span>
                    {x.comment_url && x.comment_url !== x.url && <button class="link small" onClick={() => api.url(x.comment_url!)}>{t("rd.open_comments")} <Icon name="external" size={12} /></button>}
                    {x.url && <button class="link small" onClick={() => api.url(x.url!)}>{t("btn.open_review")} <Icon name="external" size={12} /></button>}
                  </div>
                  {x.error && <details class="err-detail"><summary>{t("rv.error_detail")}</summary><p class="mono small round-error">{x.error}</p></details>}
                </div>
              </details>
            </section>
          );
        })}
      </>}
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
