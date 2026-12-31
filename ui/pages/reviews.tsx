// Reviews: search and filter on the left, the selected review (or overview home) on the right.
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { api, type Account, type Config, type Row } from "../api";
import { useStore } from "../store";
import { Icon, Tile } from "../icons";
import { ago, cacheLabel, duration, t, type Key } from "../i18n";
import {
  Button, CARD_CLASS, Dialog, Disclosure, Empty, IconButton, InfoTip, LinkButton,
  Note, Segmented, SeverityTag, Spinner, StateLabel, TextInput, cleanRepo, cx, errText,
} from "../ui";
import { SEV, isApproved, isNotApproved, isOpen, needsYou, sevCounts } from "../derive";
import { EngineChoicePicker, type EngineChoice } from "../components/engine-choice";
import { FindingFeedback } from "../components/finding-feedback";
import { AuthorAvatar } from "../components/author-avatar";
import { LinkedDialog, LinkedPanel } from "../components/linked-review";
import { MoreMenu, PopMenu, type MenuItem } from "../components/pop-menu";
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
  commented: (r) => isOpen(r) && isNotApproved(r),
  active: (r) => ["queued", "reviewing", "awaiting_ci", "retry"].includes(r.status),
  failed: (r) => isOpen(r) && r.status === "failed" && !r.disputed && !r.manual_review,
  needs: needsYou,
};

function NoRows({ q, filter, anything, onClear, onAll }: { q: string; filter: Filter; anything: boolean; onClear: () => void; onAll: () => void }) {
  if (!anything) return <Empty icon="pr">{t("ov.empty")}</Empty>;
  if (q && filter !== "all") return <Empty icon="search" action={<Button kind="quiet" small onClick={onAll}>{t("rv.search_all")}</Button>}>
    {t("rv.none_q_in", { q, f: filterName(filter) })}</Empty>;
  if (q) return <Empty icon="search" action={<Button kind="quiet" small onClick={onClear}>{t("rv.clear_search")}</Button>}>{t("rv.none_q", { q })}</Empty>;
  const icon = filter === "failed" || filter === "needs" ? "check" : "info";
  return <Empty icon={icon}>{t(`rv.none_${filter}` as "rv.none")}</Empty>;
}

const filterName = (f: Filter) => t(({ all: "rv.all", approved: "rv.f.approved", commented: "rv.f.commented", active: "rv.f.active",
  failed: "rv.f.failed", needs: "rv.f.needs" } as const)[f]);

function currentServiceFailure(r: Row): boolean {
  if (!isOpen(r) || r.status !== "failed" || r.disputed || r.manual_review) return false;
  return /\bHTTP\s+(?:502|503|504)\b/i.test(r.error ?? "");
}

function sharedServiceFailure(rows: Row[]) {
  const now = Date.now() / 1000;
  const affected = rows.filter((r) => now - r.at <= 7 * 86400 && currentServiceFailure(r));
  return affected.length >= 2 ? affected.length : 0;
}

const FILTER_BAR_CLS = "flex items-center gap-2 h-8 pl-[10px] pr-1 rounded-sm text-[12px] border";
const WHO_CHIP_CLS =
  "inline-flex items-center gap-[2px] px-[2px] py-[1px] m-0 border-0 rounded-[5px] bg-transparent text-inherit [font:inherit] text-left whitespace-nowrap cursor-pointer min-w-0 max-w-full " +
  "hover:bg-surface-2 hover:text-text aria-expanded:bg-surface-2 aria-expanded:text-text " +
  "[&_[data-icon]]:rotate-90 [&_[data-icon]]:opacity-45 [&_[data-icon]]:text-text-3 [&_[data-icon]]:shrink-0 [&_[data-icon]]:transition-opacity [&_[data-icon]]:duration-120 " +
  "hover:[&_[data-icon]]:opacity-100 aria-expanded:[&_[data-icon]]:opacity-100 focus-visible:[&_[data-icon]]:opacity-100";

export function ReviewsPage() {
  const { ov, review, go, catalog, refresh } = useStore();
  const [q, setQ] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [engineFilter, setEngineFilter] = useState<{ engine: string; model?: string } | null>(null);
  const [hand, setHand] = useState(review === "__hand__");
  const [want, setWant] = useState<string | null>(null);
  const scrollTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { if (scrollTimer.current) clearTimeout(scrollTimer.current); }, []);
  useEffect(() => {
    const r = want && ov.rows.find((x) => x.key === want || `${x.account}/${x.key}` === want);
    if (r) {
      setWant(null); setQ(""); setFilter("all"); setEngineFilter(null); go("reviews", `${r.account}/${r.key}`);
      if (scrollTimer.current) clearTimeout(scrollTimer.current);
      scrollTimer.current = setTimeout(() => {
        scrollTimer.current = null;
        document.querySelector("[data-review-row][aria-current='true']")?.scrollIntoView({ block: "nearest" });
      }, 50);
    }
  }, [want, ov.rows]);
  useEffect(() => {
    if (review === "__hand__") { setHand(true); go("reviews", null as unknown as string); }
    if (review?.startsWith("__filter:")) { setFilter(review.slice(9) as Filter); setEngineFilter(null); go("reviews", null as unknown as string); }
    if (review?.startsWith("__engine:")) { setEngineFilter({ engine: review.slice(9) }); setFilter("all"); go("reviews", null as unknown as string); }
    if (review?.startsWith("__model:")) {
      const [engine, model = ""] = review.slice(8).split("\n");
      setEngineFilter({ engine, model }); setFilter("all"); go("reviews", null as unknown as string);
    }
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
  const picked = ov.rows.find((r) => id(r) === review) ?? null;
  const selected = picked;
  const home = review === "__home";
  useEffect(() => {
    if (!picked && !home) return;
    let taken = false;
    const before = (e: KeyboardEvent) => {
      taken = e.key === "Escape" && !!document.querySelector("[data-dialog], [data-menu], [data-infotip-open='true']");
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
  const groups: { label: string; rows: Row[] }[] = [];
  for (const r of rows) {
    const label = dayLabel(r.at);
    if (groups[groups.length - 1]?.label === label) groups[groups.length - 1].rows.push(r);
    else groups.push({ label, rows: [r] });
  }
  const hasSel = picked || home;

  return (
    <div
      style={{ "--list-w": `${listW.w}px` }}
      class={cx(
        "grid grid-cols-[var(--list-w,324px)_minmax(0,1fr)] max-[760px]:grid-cols-[minmax(0,1fr)] h-full min-h-0",
        "has-[[data-sash-dragging='true']]:cursor-col-resize has-[[data-sash-dragging='true']]:select-none",
      )}
    >
      <div
        class={cx(
          "relative flex flex-col gap-1 min-h-0 min-w-0 bg-pane-list border-r border-border pt-3",
          hasSel && "max-[760px]:hidden",
        )}
      >
        <Sash {...listW} />
        <div class="relative z-[3] flex flex-col gap-2 px-3 pb-1">
          <div class="flex gap-[6px] items-center">
            <div data-search="" class="relative flex-1 min-w-0" onKeyDown={(e) => { if (e.key === "Escape" && q) { e.stopPropagation(); setQ(""); } }}>
              <Icon name="search" size={14} class="absolute left-[10px] top-1/2 -translate-y-1/2 text-text-3 pointer-events-none" />
              <TextInput value={q} onInput={setQ} placeholder={t("rv.search")} class={cx("pl-[30px]", q ? "pr-[62px]" : "pr-9")} />
              {q && (
                <button
                  type="button"
                  aria-label={t("rv.clear_search")}
                  title={t("rv.clear_search")}
                  onClick={(e) => { setQ(""); (e.currentTarget.closest("[data-search]")?.querySelector("input") as HTMLInputElement | null)?.focus(); }}
                  class="absolute right-[34px] top-1/2 -translate-y-1/2 grid place-items-center w-5 h-5 border-0 rounded-full bg-surface-2 text-text-2 cursor-pointer hover:text-text hover:bg-surface-3"
                >
                  <Icon name="x" size={12} />
                </button>
              )}
              <div class="absolute right-[3px] top-[3px] bottom-[3px] flex items-center">
                <PopMenu
                  label={t("rv.filter")}
                  trigger={<Icon name="filter" size={15} />}
                  triggerClass={cx(
                    "inline-grid place-items-center w-7 h-7 p-0 border-0 rounded-sm cursor-pointer press-sm",
                    filter !== "all" ? "text-accent-fg bg-accent-bg" : "text-text-3 bg-transparent hover:bg-surface-2 hover:text-text",
                  )}
                  items={filters.map(([f, k]) => ({ label: t(k), icon: filter === f ? "check" : "blank", onClick: () => setFilter(f) }))}
                />
              </div>
            </div>
            <IconButton icon="home" size={17} label={t("rv.home")} mobileOnly onClick={() => go("reviews", "__home")} class="w-[34px]! h-[34px]!" />
            <Button icon="pr-add" onClick={() => setHand(true)} class="shrink-0 h-[34px]!">{t("btn.by_hand")}</Button>
          </div>
          <div class="flex flex-nowrap w-full overflow-x-auto no-scrollbar p-[3px] gap-[2px] rounded-[8px] bg-surface-2 border border-border" role="group" aria-label={t("run.toggle_filters")}>
            {quickFilters.map((f) => {
              const active = filter === f;
              return (
                <button
                  key={f}
                  type="button"
                  aria-pressed={active}
                  onClick={() => setFilter(f)}
                  class={cx(
                    "flex-[1_0_auto] whitespace-nowrap px-[6px] py-1 text-center border-0 font-sans text-[12px] rounded-[6px] cursor-pointer press-sm",
                    active
                      ? "bg-seg-on text-text font-semibold shadow-[0_0_0_1px_var(--border),var(--shadow-xs)]"
                      : "bg-transparent text-text-2 font-medium hover:text-text",
                  )}
                >
                  {f === "needs" ? t("run.quick") : filterName(f)}{" "}
                  <span class="font-normal ms-[3px] text-text-2">{candidates.filter(match[f]).length}</span>
                </button>
              );
            })}
          </div>
          {ov.status.state === "paused" && (
            <div class={cx(FILTER_BAR_CLS, "bg-warn-bg text-warn border-warn/20 pr-1")}>
              <Icon name="pause" size={14} class="shrink-0" />
              <span class="flex-1 min-w-0">{t("state.paused")}</span>
              <Button small kind="quiet" icon="play" class="text-warn! [&_[data-icon]]:text-warn!" onClick={async () => { await api.pause(false); setTimeout(refresh, 500); }}>{t("btn.resume")}</Button>
            </div>
          )}
          {want && (
            <div class={cx(FILTER_BAR_CLS, "bg-warn-bg text-warn border-warn/20")}>
              <Icon name="refresh" size={14} class="shrink-0" />
              <span class="flex-1 min-w-0">{t(ov.status.state === "paused" ? "rv.want_paused" : "rv.want", { k: want })}</span>
              <IconButton icon="x" size={14} label={t("btn.cancel")} class="w-6! h-6! text-warn!" onClick={() => setWant(null)} />
            </div>
          )}
          {!quickFilters.some((f) => f === filter) && (
            <div class={cx(FILTER_BAR_CLS, "bg-warn-bg text-warn border-warn/20")}>
              <Icon name="filter" size={14} class="shrink-0" />
              <span class="flex-1 min-w-0">{filterName(filter)}</span>
              <IconButton icon="x" size={14} label={t("rv.f.clear")} class="w-6! h-6! text-warn!" onClick={() => setFilter("all")} />
            </div>
          )}
          {serviceFailureCount > 0 && (
            <div class={cx(FILTER_BAR_CLS, "items-start h-auto min-h-8 py-[6px] bg-bad-bg text-text border-bad/22")}>
              <Icon name="alert" size={14} class="text-bad mt-[2px] shrink-0" />
              <span class="grid gap-[2px] flex-1 min-w-0">
                <b>{t("rv.shared_failure_title", { n: serviceFailureCount })}</b>
                <span class="text-[12px] text-text-2 leading-[1.45]">{t("rv.shared_failure_body")}</span>
              </span>
              {filter !== "failed" && <Button small kind="quiet" onClick={() => setFilter("failed")}>{t("rv.shared_failure_action")}</Button>}
              <Button small kind="quiet" onClick={() => go("plugins")}>{t("rv.shared_failure_settings")}</Button>
            </div>
          )}
          {engineFilter && (
            <div class={cx(FILTER_BAR_CLS, "bg-accent-bg text-accent-fg border-accent/20")}>
              <Tile icon={catalog.find((p) => p.id === engineFilter.engine)?.icon ?? "plugin"} size={15} />
              <span class="flex-1 min-w-0 overflow-hidden text-ellipsis whitespace-nowrap block">{t("rv.f.engine", { e: `${catalog.find((p) => p.id === engineFilter.engine)?.name ?? engineFilter.engine}${engineFilter.model !== undefined ? ` · ${engineFilter.model || t("ov.eng.default_model")}` : ""}` })}</span>
              <IconButton icon="x" size={14} label={t("rv.f.clear")} class="w-6! h-6! text-accent-fg!" onClick={() => setEngineFilter(null)} />
            </div>
          )}
        </div>
        <div class="flex flex-col gap-[2px] overflow-y-auto min-h-0 px-3 pt-1 pb-[84px] gutter-stable">
          {rows.length === 0 ? <NoRows q={q.trim()} filter={filter} anything={ov.rows.length > 0} onClear={() => setQ("")} onAll={() => setFilter("all")} />
            : groups.map((g) => (
              <section class="flex flex-col gap-[2px] mt-[10px] first:mt-0" key={g.label}>
                <h3 class="text-[12px] font-semibold text-text-3 px-[11px] pt-[6px] pb-[2px] m-0">{g.label}</h3>
                {g.rows.map((r) => <ReviewRow key={id(r)} r={r} selected={!!selected && id(r) === id(selected)} onClick={() => go("reviews", id(r))} />)}
              </section>
            ))}
        </div>
      </div>
      <div
        data-detail-pane=""
        class={cx(
          "min-w-0 @container",
          selected
            ? "overflow-y-auto overflow-x-hidden gutter-stable bg-bg px-7 pt-[22px] pb-9 [@media(max-height:740px)]:py-[14px]"
            : "flex flex-col overflow-hidden bg-surface p-0",
          hasSel ? (selected ? "max-[760px]:block" : "max-[760px]:flex") : "max-[760px]:hidden",
        )}
      >
        {selected ? (
          <>
            <IconButton icon="chevron" size={16} label={t("rv.title")} mobileOnly onClick={() => go("reviews", null as unknown as string)} class="mt-0 mr-0 mb-[10px] -ml-[6px] [&_svg]:rotate-180" />
            <SelectedReview key={id(selected)} selected={selected} revision={ov.revision} />
          </>
        ) : (
          <>
            {home && <IconButton icon="chevron" size={16} label={t("rv.title")} mobileOnly onClick={() => go("reviews", null as unknown as string)} class="mt-3 ml-3 mb-0 self-start [&_svg]:rotate-180" />}
            <OverviewPane />
          </>
        )}
      </div>
      {hand && <HandDialog onClose={(k) => { setHand(false); if (typeof k === "string" && k) setWant(k); }} />}
    </div>
  );
}

export { splitRaised };

type RoundProps = { rounds: Round[]; round?: Round; onOpenRound?: (round: Round) => void };

function FindingList({ findings, run, rounds, round, onOpenRound }: { findings: Row["findings"]; run: Row["execution"] } & RoundProps) {
  if (findings.length === 0) return <p class="text-text-2">{t("rv.no_findings")}</p>;
  const own = findings.filter((f) => f.introduced_by_pr);
  const old = findings.filter((f) => !f.introduced_by_pr);
  return (
    <>
      {own.length > 0 ? <FindingItems findings={own} run={run} rounds={rounds} round={round} onOpenRound={onOpenRound} /> : <p class="text-text-2">{t("rv.no_own")}</p>}
      {old.length > 0 && (
        <div class="mt-[14px]">
          <h4 class="flex items-center text-[13px] font-semibold mb-2 mt-0">{t("rv.old")}&nbsp;<span class="text-text-2">{old.length}</span><InfoTip text={t("rv.old_note")} /></h4>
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
  const tag = status === "partially_fixed" ? { cls: "bg-warn-bg text-warn", label: t("rv.partially_fixed"), tip: t("rv.partially_fixed_tip") }
    : status === "disputed" ? { cls: "bg-busy-bg text-busy", label: t("rv.disputed"), tip: t("rv.disputed_tip") }
      : status === "still_open" ? { cls: "bg-surface-2 text-text-2", label: t("rv.still_open"), tip: t("rv.still_open_tip") }
        : raised ? { cls: "bg-surface-2 text-text-2", label: t("rv.raised"), tip: t("rv.raised_tip") } : undefined;
  const prev = earlier[0];
  const by = foundBy(run, f.found_by).map(taskName);
  const label = (
    <span class="flex flex-1 items-start gap-[10px] min-w-0 wrap-anywhere">
      <SeverityTag severity={f.severity} class="mt-[1px] min-w-8!">{t(`sev.${f.severity}` as Key)}</SeverityTag>
      <span class="flex-1 min-w-0">
        {title}
        {tag && <span class={cx("inline-block ml-[6px] px-[6px] rounded-[4px] text-[11px] leading-[18px] align-[1px] whitespace-nowrap", tag.cls)} title={tag.tip}>{tag.label}</span>}
        {path && <span class="block mt-[3px] font-mono text-[12px] text-text-2 overflow-hidden whitespace-nowrap text-ellipsis dir-rtl text-left" title={path}><bdi>{path}</bdi></span>}
        {renamed && prev && (
          <span class="block mt-[3px] leading-[1.45] text-[12px] text-text-2">
            {onOpenRound
              ? <LinkButton mono class="inline! p-0! text-[length:inherit]! align-baseline" onClick={(e) => { e.preventDefault(); e.stopPropagation(); onOpenRound(prev.round); }}>
                  {t("rv.continued_from", { sha: prev.round.sha })}
                </LinkButton>
              : t("rv.continued_from", { sha: prev.round.sha })}
            {prev.title}
          </span>
        )}
        {by.length > 0 && <span class="block mt-[2px] text-[12px] text-text-2">{t("run.found_by", { x: by.join(t("run.found_by_sep")) })}</span>}
      </span>
    </span>
  );
  return (
    <li class={cx("px-[14px] py-3 border-b border-border last:border-b-0 bg-surface has-[summary:hover]:bg-surface-2", !f.introduced_by_pr && "[&>*]:text-text-2")}>
      {f.body || f.verification || earlier.length > 0 ? (
        <Disclosure
          open={open}
          onToggle={setOpen}
          summaryClass="flex items-center gap-[10px]"
          summary={<>{label}<Icon name="chevron" size={14} class="text-text-3 transition-transform duration-150 ease-ui group-open:rotate-90" /></>}
        >
          <div class="leading-[1.7] wrap-anywhere whitespace-pre-wrap pt-[10px] mt-[10px] border-t border-border [&_p]:m-0 [&_h4]:text-[12px] [&_h4]:text-text-2 [&_h4]:mt-[10px] [&_h4]:mb-1">
            {f.body && <p>{f.body}</p>}
            {f.verification && f.verification !== f.body && <>
              <h4>{t("run.verification")}</h4><p>{f.verification}</p>
            </>}
            {earlier.length > 0 && <>
              <h4>{t("rv.related_history")}</h4>
              <ul class="list-none m-0 p-0 flex flex-col gap-1">
                {earlier.map((h, j) => {
                  const hPath = h.finding.path && (h.finding.line ? `${h.finding.path}:${h.finding.line}` : h.finding.path);
                  return (
                    <li key={`${h.round.run_id}|${h.round.sha}|${h.round.at}|${j}`} class="p-0! border-0! bg-transparent! flex flex-wrap items-baseline gap-x-[6px] gap-y-[3px] text-[12px] text-text-2">
                      {onOpenRound
                        ? <LinkButton mono small class="p-0! text-[12px]" onClick={() => onOpenRound(h.round)}>{h.round.sha}</LinkButton>
                        : <span class="font-mono text-[12px]">{h.round.sha}</span>}
                      {hPath && <span class="font-mono text-[12px] text-text-2"><bdi>{hPath}</bdi></span>}
                      <span>{h.title}</span>
                    </li>
                  );
                })}
              </ul>
            </>}
          </div>
        </Disclosure>
      ) : label}
      {f.feedback && <FindingFeedback key={f.feedback.run + f.feedback.issue} value={f.feedback} title={f.title} />}
    </li>
  );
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
    <ul class={cx(CARD_CLASS, "list-none m-0 p-0 flex flex-col rounded-lg overflow-hidden")}>
      {rows.map(({ f, i, trace, path, key }) => (
        <FindingRow key={key} f={f} trace={trace} path={path} initialOpen={i === 0 && f.introduced_by_pr} run={run} onOpenRound={onOpenRound} />
      ))}
    </ul>
  );
}

function CurrentFindings({ findings, run, rounds, round, onOpenRound }: { findings: Row["findings"]; run: Row["execution"] } & RoundProps) {
  const [filter, setFilter] = useState("");
  const levels = SEV.filter((s) => findings.some((f) => f.severity === s));
  const active = levels.some((s) => s === filter) ? filter : "";
  if (findings.length === 0) return <p class="text-text-2">{t("rv.no_findings")}</p>;
  return (
    <section class="my-[18px] [@media(max-height:740px)]:my-[15px]">
      <div class="flex items-center justify-between flex-wrap gap-x-3 gap-y-2 mb-[10px] [@media(max-height:740px)]:mb-2">
        <h3 class="m-0 text-[14px]">{t("run.findings")} <span class="text-text-2 text-[12px] ml-[5px] font-normal">{findings.length}</span></h3>
        {levels.length > 1 && (
          <Segmented
            value={active}
            onChange={setFilter}
            options={["", ...levels].map((s): [string, string] => [s, s ? t(`sev.${s}` as Key) : t("rv.all")])}
          />
        )}
      </div>
      <FindingList findings={active ? findings.filter((f) => f.severity === active) : findings} run={run} rounds={rounds} round={round} onOpenRound={onOpenRound} />
    </section>
  );
}

type Round = Row["rounds"][number];

function VerificationNotes({ notes }: { notes?: string[] }) {
  if (!notes?.length) return null;
  return (
    <Note>
      <h4 class="text-[13px] font-semibold">{t("rv.verification_notes")}</h4>
      <p class="mt-1 text-[12px] text-text-2">{t("rv.verification_hint")}</p>
      <ul class="mt-2 pl-4 list-disc space-y-1 text-[13px] leading-[1.55]">
        {notes.map((note, i) => <li key={i} class="whitespace-pre-wrap wrap-anywhere">{note}</li>)}
      </ul>
    </Note>
  );
}

function IssueCounts({ findings }: { findings: Row["findings"] }) {
  const own = findings.filter((f) => f.introduced_by_pr);
  const c = sevCounts(own);
  const old = findings.length - own.length;
  if (!findings.length) return <span class="text-text-2">{t("rd.no_findings")}</span>;
  return <>
    {SEV.filter((k) => c[k] > 0).map((k) => {
      const full = t(`rv.n_${k}` as Key, { n: c[k] });
      return <SeverityTag key={k} severity={k} count={c[k]} title={full} aria-label={full} role="img">{t(`sev.${k}` as Key)}</SeverityTag>;
    })}
    {old > 0 && <span class="text-text-2 text-[12px]">{t("rv.n_old", { n: old })}</span>}
  </>;
}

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
const HOME_MIN = 420;
const maxListW = () => Math.max(LIST_W.min, Math.min(760, Math.round(window.innerWidth * 0.6), window.innerWidth - HOME_MIN));

function useListWidth() {
  const [preferred, setPreferred] = useState(() => {
    try { const v = Number(localStorage.getItem(LIST_W.store)); return v > 0 ? v : LIST_W.def; } catch { return LIST_W.def; }
  });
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

function Sash({ w, max, set, save }: ReturnType<typeof useListWidth>) {
  const [drag, setDrag] = useState(false);
  const start = useRef({ x: 0, w: 0, last: 0 });
  return (
    <div
      data-sash-dragging={drag ? "true" : undefined}
      role="separator"
      aria-orientation="vertical"
      tabIndex={0}
      aria-valuenow={w}
      aria-valuemin={LIST_W.min}
      aria-valuemax={max}
      title={t("rv.sash")}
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
      }}
      class={cx(
        "max-[760px]:hidden absolute top-0 bottom-0 right-[-4px] w-[7px] z-[5] cursor-col-resize touch-none outline-none",
        "after:content-[''] after:absolute after:top-0 after:bottom-0 after:left-[2px] after:w-[3px] after:rounded-[2px] after:bg-accent",
        drag ? "after:opacity-100 after:transition-none" : "after:opacity-0 after:transition-opacity after:duration-120 after:delay-150 hover:after:opacity-55 focus-visible:after:opacity-55",
      )}
    />
  );
}

const repoOf = (r: Row) => r.key.split("#")[0];
const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
const inList = (l: string[] | undefined, x: string) => (l ?? []).some((y) => same(y, x));
const toggled = (l: string[] | undefined, x: string, on: boolean) =>
  on ? [...(l ?? []).filter((y) => !same(y, x)), x] : (l ?? []).filter((y) => !same(y, x));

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
  return <PopMenu items={items} label={r.key} left triggerClass={WHO_CHIP_CLS}
    trigger={<><span class="overflow-hidden text-ellipsis whitespace-nowrap block min-w-0">{repo}</span><span class="shrink-0">{r.key.slice(repo.length)}</span><Icon name="chevron" size={12} /></>} />;
}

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
    <PopMenu items={items} label={who} left triggerClass={WHO_CHIP_CLS}
      trigger={<><AuthorAvatar account={r.account} author={who} size={16} class="mr-[3px]" /><span class="overflow-hidden text-ellipsis whitespace-nowrap block min-w-0">{who}</span><Icon name="chevron" size={12} /></>} />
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
  if (!detail) return <Spinner />;
  return <>
    {error && <Note tone="warn">{error} <Button small onClick={() => setRetry((n) => n + 1)}>{t("btn.retry")}</Button></Note>}
    <Detail key={detail.head} r={detail} />
  </>;
}

const RUN_SYMBOL_TONES: Record<string, string> = {
  busy: "text-busy bg-busy-bg",
  warn: "text-warn bg-warn-bg",
  bad: "text-bad bg-bad-bg",
  good: "text-good bg-good-bg",
};

const META_ITEM_CLS = "relative inline-flex items-center gap-[6px] max-w-full whitespace-normal wrap-anywhere";
const META_SEP_CLS = "absolute -left-[10px] text-text-3";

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
  const who = (x: Round) => reviewMode(x.execution) ? t(`run.mode_${reviewMode(x.execution)!}`) : x.engine ? humanPname(x.engine) : x.summary ? humanPname(r.engine) : "";
  const cache = (x: Round) => { const c = cacheLabel(x.input_tokens, x.cached_tokens); return c && <> · <span title={c.tip}>{c.text}</span></>; };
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
    const pane = root.current?.closest("[data-detail-pane]");
    if (pane && !prior) pane.scrollTop = 0;
    if (prior) {
      const rid = roundId(prior.round);
      const target = Array.from(root.current?.querySelectorAll<HTMLDetailsElement>("details[data-round]") ?? [])
        .find((el) => el.dataset.round === rid);
      if (target) {
        target.open = true;
        target.scrollIntoView({ block: "nearest" });
      }
    }
  }, [tab, prior]);
  const execution = r.execution;
  const risks = (findings: Row["findings"]) => {
    const counts = sevCounts(findings.filter((f) => f.introduced_by_pr));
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
  const rTone = tone(r);
  return (
    <article class="max-w-[920px] mx-auto" ref={root}>
      <header class="flex flex-col gap-2 items-stretch border-b border-border mb-[18px] [@media(max-height:740px)]:mb-[15px]">
        <div class="flex items-center justify-between flex-wrap gap-x-3 gap-y-[5px] text-text-2">
          <div class="inline-flex items-center gap-[5px] min-w-0 max-w-full flex-[1_1_150px]" title={`${pname(r.platform)} · ${r.account}`}>
            <Tile icon={catalog.find((p) => p.id === r.platform)?.icon ?? "plugin"} size={16} />
            <RepoMenu r={r} />
          </div>
          <div class="flex flex-wrap gap-[6px] @max-[520px]:gap-[3px] items-center ml-auto">
            {r.url && <Button small kind="quiet" icon="external" onClick={() => api.url(r.url)}>{t("btn.open_pr")}</Button>}
            {r.review_url && <Button small kind="quiet" icon="external" onClick={() => api.url(r.review_url!)}>
              {t(pending || !r.event ? "btn.open_last_review" : "btn.open_review")}</Button>}
            {canAgain && <Button small icon="refresh" onClick={again}>{t("rv.again")}</Button>}
            <MoreMenu items={more} />
          </div>
        </div>
        <h2 class="text-[19px] @max-[520px]:text-[17px] leading-[1.4] tracking-[-0.02em] wrap-anywhere">{r.title || r.key}</h2>
        <div class="flex flex-wrap items-center gap-y-1 gap-x-[14px] text-text-2 text-[12px] detail-sub-clip">
          <AuthorMenu r={r} />
          {r.sha && <span class={cx(META_ITEM_CLS, "font-mono text-[12px]")} title={r.head}><span class={META_SEP_CLS}>·</span>{r.sha}</span>}
          {r.queued_at > 0 && <span class={META_ITEM_CLS} title={new Date(r.queued_at * 1000).toLocaleString()}>
            <span class={META_SEP_CLS}>·</span>{t("rd.requested", { time: ago(r.queued_at) })}
          </span>}
          {prState(r) && r.pr_state !== "open" && <span class={META_ITEM_CLS}><span class={META_SEP_CLS}>·</span><StateLabel tone={prState(r)!.tone} class="font-semibold">{prState(r)!.text}</StateLabel></span>}
          {busyAction && <span class={META_ITEM_CLS}><Spinner />{t("run.approving")}</span>}
        </div>
        <div class="flex items-center gap-[22px] @max-[520px]:gap-[15px] @max-[390px]:gap-3 mt-[3px]" role="group" aria-label={t("rv.title")}>
          {(["summary", "history"] as const).map((key) => {
            const active = tab === key;
            return (
              <button
                key={key}
                type="button"
                aria-pressed={active}
                onClick={() => show(key)}
                class={cx(
                  "relative flex items-center gap-[6px] pt-[9px] pb-[10px] px-0 bg-transparent border-0 font-sans @max-[520px]:text-[12px] cursor-pointer hover:text-text",
                  active
                    ? "text-text font-semibold after:content-[''] after:absolute after:h-[2px] after:bottom-[-1px] after:inset-x-0 after:bg-accent"
                    : "text-text-2 font-medium",
                )}
              >
                {key === "summary" ? t(pending ? "run.progress" : "run.latest_review") : (
                  <>
                    {t("run.history")}
                    {r.rounds.length > 0 && (
                      <small class={cx("px-[5px] rounded-[5px] text-[11px] @max-[390px]:hidden", active ? "text-accent-fg bg-accent-bg" : "text-text-2 bg-surface-2")}>
                        {r.rounds.length}
                      </small>
                    )}
                  </>
                )}
              </button>
            );
          })}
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
          : (
            <div class={cx(CARD_CLASS, "rounded-lg overflow-hidden px-[19px] py-[17px] @max-[520px]:p-[14px] [@media(max-height:740px)]:py-[14px]")}>
              <div class="flex items-center gap-[10px] @max-[520px]:flex-wrap">
                <span class={cx("grid place-items-center h-9 w-9 shrink-0 rounded-md", RUN_SYMBOL_TONES[rTone] ?? "text-text-2 bg-surface-2")}>
                  <Icon name={rTone === "good" ? "check-circle" : ["bad", "warn"].includes(rTone) ? "alert" : "info"} size={20} />
                </span>
                <div class="flex-1 min-w-0 wrap-anywhere">
                  <h3 class="m-0 text-[16px] font-semibold">{issue && latest?.has_summary ? t("rv.partial_result") : statusLabel(r)}{risk && <> · {risk}</>}</h3>
                  {latest && <div class="text-text-2 text-[12px] mt-[3px] block">
                    {ago(latest.at)}{who(latest) && <> · {who(latest)}</>}
                    {roundOutcome(latest).text !== statusLabel(r) && <> · {roundOutcome(latest).text}</>}
                    {singleUsage(latest)}{cache(latest)}{latest.duration_s != null && <> · {t("rd.duration", { time: duration(latest.duration_s) })}</>}
                  </div>}
                </div>
              </div>
              {r.summary && <p class="mt-[13px] mb-0 text-[13px] leading-[1.65] whitespace-pre-wrap wrap-anywhere text-text">{summaryText(r.summary)}</p>}
              {r.reasons.length > 0 && !(r.status === "closed" && !r.event && r.summary) && (
                <div class={cx("flex gap-[10px] items-start mt-4 px-[14px] py-[10px] rounded-sm text-text text-[13.5px] leading-[1.55] text-pretty", r.direct ? "bg-surface-2" : "bg-warn-bg")}>
                  <Icon name="alert" size={15} class={cx("shrink-0 mt-[2px]", r.direct ? "text-text-3" : "text-warn")} />
                  <span>{(r.direct || r.status === "closed") && <b class="font-semibold mr-1">{t(r.direct ? "rv.direct_why" : "rv.closed_note")}</b>}{r.reasons.join(" · ")}</span>
                </div>
              )}
            </div>
          )}
        {waiting && <Note tone="warn">{r.wait_signin ? <><p>{t("rv.signin_wait")}</p>{checkEngine}</> : t("rv.quota_wait", { at: clock(r.wait_until) })}</Note>}
        {r.disputed && <Note tone="warn"><b>{t("ov.disputed_hint")}</b><p>{r.error}</p></Note>}
        {!r.disputed && r.error && !["queued", "reviewing"].includes(r.status) && (waiting ? <p class="text-text-2 text-[12px] break-words">{r.error}</p> : (
          <Note tone={r.manual_review || r.retry_at > 0 ? "warn" : "bad"}>
            {r.manual_review && <b>{t("ov.disputed_hint")}</b>}
            {issue ? <>
              <b>{t("rv.failed_at", { task: taskName(issue.failed) })}</b>
              {latest?.has_summary && <p>{t("rv.kept", { done: issue.completed, total: issue.total })}</p>}
              <p class="whitespace-pre-wrap wrap-anywhere my-[6px]"><b>{t("rv.failure_reason")}</b>{failureExplanation(r.error)}</p>
              <details class="mt-1 mb-2"><summary class="cursor-pointer text-text-2 text-[12px]">{t("rv.error_detail")}</summary><p class="font-mono text-[12px] mt-1 mb-0 break-words text-text-2">{r.error}</p></details>
              <div class="flex gap-2 flex-wrap">
                <Button small onClick={() => showCheck(taskKey(issue.failed))}>{t("rv.inspect_task")}</Button>
                {issue.failed.engine && issue.failed.state === "failed" && !r.native_gemini_required?.length && checkEngine}
              </div>
            </> : r.manual_review ? <>
              <p class="whitespace-pre-wrap wrap-anywhere my-[6px]">{r.error}</p>
              {needsSecondModel(r.error) && <div class="flex gap-2 flex-wrap">
                <Button small onClick={() => go("plugins")}>{t("rv.enable_model")}</Button>
                <Button small kind="quiet" onClick={() => go("settings")}>{t("rv.change_policy")}</Button>
              </div>}
            </> : r.retry_at > 0 ? <>
              <p>{failureExplanation(r.error)}</p>
              <p>{t("rv.resumes", { at: clock(r.retry_at) })}</p>
              <details class="mt-1 mb-2"><summary class="cursor-pointer text-text-2 text-[12px]">{t("rv.error_detail")}</summary><p class="font-mono text-[12px] mt-1 mb-0 break-words text-text-2">{r.error}</p></details>
            </> : <>
              <p>{t("rv.failed_note")}</p>
              <details class="mt-1 mb-2"><summary class="cursor-pointer text-text-2 text-[12px]">{t("rv.error_detail")}</summary><p class="font-mono text-[12px] mt-1 mb-0 break-words text-text-2">{r.error}</p></details>
              {checkEngine}
            </>}
          </Note>
        ))}
        {!pending && r.native_gemini_required?.map((id) => <Note key={id} tone="warn">
          <p>{t("rv.protocol", { engine: humanPname(id) })}</p>
          <Button small onClick={() => go("plugins", `__plugin:engine:${id}`)}>{t("rv.native_settings")}</Button>
        </Note>)}
        <VerificationNotes notes={latest?.verification_notes} />
        {!pending && (r.summary || r.findings.length > 0) &&
          <CurrentFindings findings={r.findings} run={execution} rounds={r.rounds} round={currentRound} onOpenRound={(target) => show("history", target)} />}
        {r.disputed && r.checks.length > 0 && (
          <section class="my-[18px] [@media(max-height:740px)]:my-[15px]">
            <div class="flex items-center justify-between flex-wrap gap-x-3 gap-y-2 mb-[10px] [@media(max-height:740px)]:mb-2">
              <h3 class="m-0 text-[14px]">{t("run.evidence")}</h3>
            </div>
            {disputeNotes(r.checks).map((x, i) => <Note key={i}>{x}</Note>)}
          </section>
        )}
        {execution && hasProcess(execution) && (!pending || execution.active) &&
          <CheckList run={execution} findings={pending ? undefined : r.findings} agentName={humanPname} />}
        {!latest && previous && (
          <section class="my-[18px] [@media(max-height:740px)]:my-[15px]">
            <div class="flex items-center justify-between flex-wrap gap-x-3 gap-y-2 mb-[10px] [@media(max-height:740px)]:mb-2">
              <h3 class="m-0 text-[14px]">{t("run.previous")}</h3>
              <LinkButton small onClick={() => show("history")}>{t("run.history")} <Icon name="chevron" size={13} /></LinkButton>
            </div>
            <button
              type="button"
              onClick={() => show("history", previous)}
              class="flex items-center gap-[10px] text-left w-full px-4 py-3 [@media(max-height:740px)]:py-[10px] @max-[520px]:p-3 rounded-lg border border-border-strong bg-transparent shadow-none font-sans font-medium text-inherit cursor-pointer hover:bg-surface-2 focus-visible:outline-offset-[-3px]"
            >
              <Icon name="pr" size={16} class="text-text-2" />
              <span class="flex-1 min-w-0 wrap-anywhere">
                <span class="font-mono text-[12px]">{previous.sha}</span> · {ago(previous.at)} · {roundOutcome(previous).text}
                <span class="text-text-2 text-[12px] mt-[3px] block font-normal">{t("run.past_only")}</span>
              </span>
              <span class="text-text-2 text-[12px] font-normal">{risks(previous.findings) || t("rd.n_findings", { n: previous.findings.length })}</span>
              <Icon name="chevron" size={14} class="text-text-2" />
            </button>
          </section>
        )}
      </>}
      {tab === "history" && <>
        {r.rounds.length === 0 && <p class="text-text-2">{t("run.no_history")}</p>}
        {r.rounds.map((x) => {
          const o = roundOutcome(x);
          const n = x.findings.length;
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
            <section key={rid} class="my-[18px] [@media(max-height:740px)]:my-[15px]">
              <h3 class="flex flex-wrap items-baseline gap-x-[10px] gap-y-1 m-0 mb-2 text-[14px]">
                <span class="font-mono text-[12px]">{x.sha}</span>
                <span class="text-text-2 text-[12px]" title={clock(x.at)}>{ago(x.at)}</span>
                {x === latest && <StateLabel class="text-[12px]">{t("run.latest")}</StateLabel>}
              </h3>
              <Disclosure
                dataRound={rid}
                open={openRounds.has(rid)}
                onToggle={(isOpen) => {
                  setOpenRounds((prev) => {
                    if (prev.has(rid) === isOpen) return prev;
                    const next = new Set(prev);
                    if (isOpen) next.add(rid); else next.delete(rid);
                    return next;
                  });
                }}
                class={cx(CARD_CLASS, "rounded-lg mb-2")}
                summaryClass="relative flex flex-wrap items-center gap-x-[10px] gap-y-1 pl-4 pr-[38px] py-3 text-[13px] text-text hover:bg-surface-2 hover:rounded-md group-open:border-b group-open:border-border group-open:rounded-t-md group-open:rounded-b-none"
                summary={
                  <>
                    <StateLabel tone={o.tone} class="font-semibold whitespace-nowrap">{o.text}</StateLabel>
                    <span class="flex-[1_1_100px] min-w-0 flex flex-wrap items-center gap-x-[6px] gap-y-1 whitespace-normal wrap-anywhere">
                      {!x.error && <IssueCounts findings={x.findings} />}
                      {again.length > 0 && brandNew > 0 && <span class="text-text-2 text-[12px]">{t("rd.n_new", { n: brandNew })}</span>}
                    </span>
                    <span class="text-text-2 text-[12px] max-w-full whitespace-normal wrap-anywhere">{[who(x), x.duration_s != null && duration(x.duration_s)].filter(Boolean).join(" · ")}</span>
                    <Icon name="chevron" size={14} class="absolute right-[14px] top-1/2 -translate-y-1/2 text-text-3 transition-transform duration-150 ease-ui group-open:rotate-90" />
                  </>
                }
              >
                <div class="px-4 py-[14px]">
                  {x.error && <p class="mt-0 mb-3 text-[13px] wrap-anywhere">{/[\u4e00-\u9fff]/.test(x.error) && !failureKind(x.error) ? x.error : failureExplanation(x.error, "rv.failed_note")}</p>}
                  {x.summary && <p class="mb-3 text-[13px] whitespace-pre-wrap wrap-anywhere">{summaryText(x.summary)}</p>}
                  <VerificationNotes notes={x.verification_notes} />
                  {(x.summary || n > 0) && (again.length === 0 ? <FindingList findings={x.findings} run={x.execution} rounds={r.rounds} round={x} onOpenRound={(target) => show("history", target)} /> : <>
                    {fresh.length > 0 && <FindingList findings={fresh} run={x.execution} rounds={r.rounds} round={x} onOpenRound={(target) => show("history", target)} />}
                    <Disclosure
                      class="mt-[6px]"
                      summaryClass="flex items-center gap-[6px] text-[12.5px] py-[6px] text-text-2 group-open:text-text"
                      summary={<><Icon name="chevron" size={13} class="text-text-3 transition-transform duration-150 ease-ui group-open:rotate-90" />{t(fresh.length ? "rd.more_raised" : "rd.all_raised", { n: again.length })}</>}
                    >
                      <FindingList findings={again} run={x.execution} rounds={r.rounds} round={x} onOpenRound={(target) => show("history", target)} />
                    </Disclosure>
                  </>)}
                  {x.execution && hasProcess(x.execution) && <CheckList run={x.execution} findings={x.findings} agentName={humanPname} />}
                  <div class="flex flex-wrap items-center gap-3 mt-3">
                    <span class="text-text-2 text-[12px] mr-auto">{hasProcess(x.execution) ? cacheLabel(x.input_tokens, x.cached_tokens)?.text : <>
                      {[x.model, !!x.execution?.requests && t("run.request_count", { n: x.execution.requests })].filter(Boolean).join(" · ")}{cache(x)}</>}</span>
                    {x.comment_url && x.comment_url !== x.url && <LinkButton small onClick={() => api.url(x.comment_url!)}>{t("rd.open_comments")} <Icon name="external" size={12} /></LinkButton>}
                    {x.url && <LinkButton small onClick={() => api.url(x.url!)}>{t("btn.open_review")} <Icon name="external" size={12} /></LinkButton>}
                  </div>
                  {x.error && <details class="mt-[10px] text-[12px]"><summary>{t("rv.error_detail")}</summary><p class="font-mono text-[12px] m-0 whitespace-pre-wrap wrap-anywhere text-text-2 max-h-[220px] overflow-y-auto">{x.error}</p></details>}
                </div>
              </Disclosure>
            </section>
          );
        })}
      </>}
    </article>
  );
}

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
      <p class="text-text-2">{t("rv.again_with_hint")}</p>
      <EngineChoicePicker value={choice} onChange={setChoice} />
    </Dialog>
  );
}

function HandDialog({ onClose }: { onClose: (started?: string) => void }) {
  const [linked, setLinked] = useState(false);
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
    <Dialog title={t("hand.title")} onClose={() => onClose()}>
      <p class="text-text-2">{t("hand.intro")}</p>
      <LinkButton small class="self-start" disabled={running || !!started} onClick={() => setLinked(true)}>{t("link.title")}</LinkButton>
      <div onKeyDown={(e) => { if (e.key === "Enter") review(); }}>
        <TextInput value={pr} onInput={(v) => { setPr(v); setStarted(null); setMsg(null); }}
          placeholder={accounts?.find((a) => a.enabled)?.kind === "gitlab" ? "group/project!123" : "https://github.com/owner/repo/pull/123"} mono autoFocus />
      </div>
      <p class={cx("text-[12px]", key ? "text-good font-medium m-0" : "text-text-2")}>{pr.trim() ? (key ? t("hand.recognized", { k: key }) : t("hand.unrecognized")) : t("hand.formats")}</p>
      {choosing ? <EngineChoicePicker value={choice} onChange={(c) => { setChoice(c); setStarted(null); }} />
        : <LinkButton small class="self-start" onClick={() => setChoosing(true)}>{t("pick.choose_engine")}</LinkButton>}
      <div class="flex gap-2">
        {started ? <Button kind="primary" onClick={() => onClose(started)}>{t("hand.see_review")}</Button>
          : <Button kind="primary" icon="play" busy={running} disabled={!key} onClick={review}>{t("hand.review")}</Button>}
      </div>
      {msg && <Note tone={msg.tone}>{msg.text}</Note>}
    </Dialog>
  );
}
