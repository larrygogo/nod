// One review in a list, and the labels and tones it is drawn with: used by the overview and the reviews page.
import { type Row } from "../api";
import { ago, has, t, type Key as TKey } from "../i18n";
import { isApproved, isOpen, needsYou } from "../derive";
import { AuthorAvatar } from "./author-avatar";
import { StateLabel, StatusDot, cx } from "../ui";

/** Why a review waits on you, in words: Nod could not finish it, or it commented and did not approve (the first
 *  blocking reason says why), or an earlier approval still stands over a commit that did not pass. */
export function needWhy(r: Row): { text: string; hint: string } {
  if (r.disputed) return { text: t("ov.disputed"), hint: t("ov.disputed_hint") };
  if (r.manual_review) return { text: t("ov.manual_review"), hint: t("ov.disputed_hint") };
  if (r.status === "failed") return { text: t("ov.need_failed"), hint: t("ov.need_failed_hint") };
  if (r.earlier_approved) return { text: t("ov.need_stale"), hint: t("ov.need_stale_hint") + " " + r.reasons.join("；") };
  return {
    text: r.reasons[0] ?? t("ov.need_comment"),
    hint: r.reasons.length ? t("ov.need_comment_hint") + " " + r.reasons.join("；") : t("ov.need_comment_hint"),
  };
}

/** Nod's review result. The PR's own state (merged, closed) is shown apart, by prState. */
export function statusLabel(r: Row): string {
  if (r.disputed) return t("ov.disputed");
  if (r.manual_review) return t("ov.manual_review");
  if (r.linked && r.status === "reviewed" && r.linked.state === "reviewing") return t("link.waiting_peers");
  if (r.linked && r.status === "stale") return t("link.held");
  if (r.status === "retry" && r.wait_until > 0) return t(r.wait_signin ? "st.waiting_signin" : "st.waiting");
  // approved by you after Nod held back: say so, or its reasons below read like Nod approved despite them
  const k = (r.status === "posted" || r.status === "closed") && r.direct ? "st.direct_approved"
    : (r.status === "posted" || r.status === "closed") && r.earlier_approved ? "st.posted.APPROVE"
    : (r.status === "posted" || r.status === "closed") && r.event ? `st.posted.${r.event}`
    : r.status === "closed" && r.commented ? "st.posted.COMMENT"
    : r.status === "closed" && r.has_summary ? (r.pr_state === "merged" ? "st.merged_first" : "st.closed_first")
    : r.status === "closed" ? "st.not_posted" : `st.${r.status}`;
  return has(k) ? t(k) : r.status;
}

/** The PR itself, in GitHub's colours: open green, merged purple, closed red, draft grey. */
export function prState(r: Row): { text: string; tone: string } | null {
  const tone = { open: "good", merged: "merged", closed: "bad", draft: "muted" }[r.pr_state];
  return tone ? { text: t(`pr.${r.pr_state}` as TKey), tone } : null;
}
export function tone(r: Row): string {
  if (isApproved(r)) return "good";
  // Once a PR is merged or closed it no longer needs attention: demote warning/error accents to calm neutral/merged.
  if (!isOpen(r)) return r.pr_state === "merged" ? "merged" : "muted";
  if (r.status === "failed") return r.disputed || r.manual_review ? "warn" : "bad";
  if (r.status === "retry" && r.wait_until > 0) return "warn";
  if (["queued", "reviewing", "awaiting_ci", "retry"].includes(r.status)) return "busy";
  if (r.event === "COMMENT") return "warn";
  return "muted";
}

/** Label shown on the right of a list row: for merged/closed PRs that weren't approved, show the final PR state
 *  ("Merged" / "Closed") instead of a stale "Not approved" or "Failed" warning. */
export function rowStatusLabel(r: Row): string {
  if (!isOpen(r) && !isApproved(r)) {
    const pr = prState(r);
    if (pr) return pr.text;
  }
  return statusLabel(r);
}

/** "4 findings · 1 high": the count, and the worst severity when it matters. */
/** "3 issues · 1 high" for a row, and `short` ("1 high", or "3 issues" when none is high or medium) for the narrow
 *  review list, where the long form leaves the title a few characters. */
export function findingsText(r: Row): { text: string; short: string; tone: string } | null {
  if (!r.findings.length) return null;
  // counts and the worst severity are the PR's own: two old issues are not "2 high" against the author
  const own = r.findings.filter((f) => f.introduced_by_pr);
  const old = r.findings.length - own.length;
  const oldText = old ? t("rv.n_old", { n: old }) : "";
  const n = own.length;
  if (!n) return { text: oldText, short: oldText, tone: "" };
  const high = own.filter((f) => f.severity === "high").length;
  const medium = own.filter((f) => f.severity === "medium").length;
  const worst = high ? t("rv.n_high", { n: high }) : medium ? t("rv.n_medium", { n: medium }) : "";
  const count = n === 1 ? t("rv.one_finding") : t("rv.n_findings", { n });
  return { text: [count, worst, oldText].filter(Boolean).join(" · "), short: worst || count, tone: high ? "bad" : medium ? "warn" : "" };
}

/** One review in the list: a dot (a turning ring while Nod is at it), the title, "repo#12 · author", and on the right
 *  the time, or the verdict in its colour when the review needs you (a failure, the worst issue). The full status is in
 *  the tooltip. */
export function ReviewRow({ r, onClick, selected }: { r: Row; onClick: () => void; selected?: boolean }) {
  const f = findingsText(r);
  const tn = tone(r);
  const doneUnapproved = !isOpen(r) && !isApproved(r);
  const pr = r.pr_state !== "open" ? prState(r) : null;
  const needs = needsYou(r);
  const loud = needs || tn === "warn" || tn === "bad";
  const right = !loud ? (tn === "busy" || tn === "good" || doneUnapproved ? { text: rowStatusLabel(r), tone: tn } : null)
    : r.earlier_approved && needs ? { text: needWhy(r).text, tone: "warn" }
    : f && f.tone && r.status !== "failed" ? { text: f.short, tone: f.tone }
    : { text: rowStatusLabel(r), tone: tn === "bad" ? "bad" : "warn" };
  const tip = [needs ? needWhy(r).hint : rowStatusLabel(r), f?.text, pr && !doneUnapproved ? pr.text : ""].filter(Boolean).join(" · ");
  const prTone = pr?.tone === "good" ? "text-good" : pr?.tone === "merged" ? "text-merged" : pr?.tone === "bad" ? "text-bad" : "text-text-3";
  return (
    <button
      type="button"
      data-review-row=""
      aria-current={selected}
      onClick={onClick}
      title={`${r.title} · ${r.author} · ${ago(r.at)} · ${tip}`}
      class={cx(
        "relative grid grid-cols-[12px_minmax(0,1fr)_auto] items-center gap-x-[9px] gap-y-1 w-full min-h-[52px] px-[11px] py-[11px]",
        "border rounded-[8px] text-inherit font-sans text-left cursor-pointer press-row",
        selected
          ? "bg-selected-bg border-border-strong shadow-xs focus-visible:outline-2 focus-visible:outline-accent focus-visible:outline-offset-[-2px] after:content-[''] after:absolute after:left-[-1px] after:top-[10px] after:bottom-[10px] after:w-[3px] after:rounded-r-[3px] after:bg-accent"
          : "bg-transparent border-transparent hover:bg-surface-2",
      )}
    >
      <StatusDot tone={needs && tn === "good" ? "warn" : tn} settled={doneUnapproved} aria-label={rowStatusLabel(r)} class="justify-self-center" />
      <span class="contents">
        <span class={cx("col-[2/-1] font-medium overflow-hidden text-ellipsis whitespace-nowrap block", doneUnapproved ? "text-text-2" : "text-text")}>
          {r.title || r.key}
        </span>
        <span class="col-start-2 mt-0 text-text-3 text-[12px] tabular-nums overflow-hidden text-ellipsis whitespace-nowrap block">
          <Key k={r.key} />
          {r.author && <> · <AuthorAvatar account={r.account} author={r.author} size={14} inline />{r.author}</>}
          {pr && !doneUnapproved && <> · <span class={cx("font-medium", prTone)}>{pr.text}</span></>}
        </span>
      </span>
      <span class="col-start-3 shrink-0 flex flex-col items-end gap-[2px]">
        {right
          ? <StateLabel tone={right.tone} class={right.tone === "busy" ? "font-medium" : "font-semibold"}>{right.text}</StateLabel>
          : <span class="text-[12px] text-text-3 whitespace-nowrap">{ago(r.at)}</span>}
      </span>
    </button>
  );
}

/** "owner/repo#12": the owner is dropped in the narrow review list so the PR number is not cut off. */
function Key({ k }: { k: string }) {
  const i = k.indexOf("/");
  return i > 0 && k.indexOf("/", i + 1) < 0 ? <span title={k}><span class="hidden">{k.slice(0, i + 1)}</span>{k.slice(i + 1)}</span> : <>{k}</>;
}
