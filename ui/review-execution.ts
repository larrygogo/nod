import type { ExecutionTask, ExecutionView, FindingView, RoundView } from "./bindings";
import type { Row } from "./api";

export const taskKey = (job: ExecutionTask) => `${job.task}/${job.attempt}`;
export const isDiscussion = (job: ExecutionTask) => job.task.split("/")[0] === "discussion";
export const requests = (jobs: ExecutionTask[]) => jobs.reduce((n, j) => n + j.requests, 0);

// Leave previous attempts in the journal, not in the live summary of the task they retried.
export function latestTasks(jobs: ExecutionTask[]) {
  const byName = new Map<string, ExecutionTask>();
  for (const job of jobs) {
    if ((byName.get(job.task)?.attempt ?? -1) < job.attempt) byName.set(job.task, job);
  }
  return [...byName.values()];
}

const broken = (job: ExecutionTask) => ["partial", "failed", "interrupted", "cancelled"].includes(job.state);

/** A check's name within its pass: "discussion/module_0" repeats "base/module_0" on the newer comments. */
export const checkName = (job: ExecutionTask) => job.task.split("/").slice(1).join("/") || job.task;
const coordinates = (job: ExecutionTask) => /^(plan|lead_\d+)$/.test(checkName(job));

/** One row per check, as it last ran. Planning and summing up look at no code, so they only show while they run or
 *  when they went wrong. A finished review lists what went wrong first; a running one keeps its order. */
export function checkRows(run: ExecutionView) {
  const phases = run.phases.filter((p) => {
    const children = latestTasks(run.tasks).filter((j) => j.task.startsWith(`${p.task}/`));
    // A parent only repeats its children, unless it called a model itself or failed after they all finished.
    return !children.length || p.requests > 0 || (broken(p) && !children.some(unfinished));
  });
  const jobs = [...run.tasks, ...phases];
  const last = new Map<string, ExecutionTask>();
  for (const job of latestTasks(jobs)) {
    const seen = last.get(checkName(job));
    if (!seen || isDiscussion(job) || !isDiscussion(seen)) last.set(checkName(job), job);
  }
  const rows = [...last.values()].filter((job) => !coordinates(job) || unfinished(job));
  if (!run.active) rows.sort((a, b) => Number(broken(b)) - Number(broken(a)));
  return rows.map((job) => {
    const all = jobs.filter((x) => checkName(x) === checkName(job));
    // The recheck is a task of its own, not a retry of the first pass.
    return { job, retries: all.length - new Set(all.map((x) => x.task)).size };
  });
}

/** Split into checks, by a lead or as two full reviews. A single agent's review is one check. */
export const hasProcess = (run: ExecutionView | null) => !!run && run.tasks.length > 0;
export function reviewMode(run: ExecutionView | null): "multi" | "dual" | undefined {
  if (!run || !hasProcess(run)) return;
  if (run.tasks.some(coordinates)) return "multi";
  if (run.tasks.some((j) => checkName(j).startsWith("second"))) return "dual";
}

/** The checks that reported a finding. */
export const foundBy = (run: ExecutionView | null, names: string[]) => run && names.length
  ? checkRows(run).map(({ job }) => job).filter((job) => names.includes(checkName(job))) : [];

/** Both sides' evidence on issues the reviewers disagree about, out of a round's host notes. */
export function disputeNotes(checks: string[]) {
  const notes = checks.filter((x) => /^[0-9a-f]{16} · /.test(x)).map((x) => x.slice(19));
  return notes.length ? notes : checks;
}

/** What went wrong with a review, as a text key. Unknown errors have none. */
export function failureKind(error: string) {
  const code = error.match(/\bHTTP\s+(\d{3})\b/i)?.[1];
  if (code === "503") return "rv.http_503";
  if (code?.startsWith("5")) return "rv.http_5xx";
  if (code === "429") return "rv.http_429";
  if (code === "401" || code === "403") return "rv.http_auth";
  if (code) return "rv.http_error";
  if (/output limit/i.test(error)) return "rv.fail_cut";
  if (/repeated resolution|conflicting issue IDs|unknown previous issue|^malformed |no JSON verdict|not valid JSON|no message content/i.test(error)) return "rv.fail_reply";
  if (/did not finish within|timed out/i.test(error)) return "rv.fail_timeout";
  if (/cannot reach the API|temporary model service failure/i.test(error)) return "rv.fail_offline";
  if (/PR target moved/i.test(error)) return "rv.fail_moved";
}

/** The policy asks for two models but only one could review. */
export const needsSecondModel = (error: string) =>
  /双模型审查缺少第二个模型|双模型全量审查需要两个|Dual-model review needs a second model|Two distinct enabled models/.test(error);

export const unfinished = (job: ExecutionTask) => job.state !== "succeeded";
export function failedStage(run: ExecutionView | null) {
  if (!run) return;
  const jobs = latestTasks(run.tasks);
  const failed = [...jobs].reverse().find(j => ["partial", "failed", "interrupted"].includes(j.state));
  if (!failed) return;
  return { failed, completed: jobs.filter(j => !unfinished(j)).length, total: jobs.length };
}

// Older releases prepended reserved task IDs to summaries.
export function displaySummary(text: string, bugs: string, second: string) {
  return text.replace(/^host_(bugs|second) · /gm, (_, role) => (role === "bugs" ? bugs : second) + " · ");
}
export function reviewHistory(r: Row) {
  // When a new review starts the last completed result can still be for this exact SHA.
  const pending = ["queued", "reviewing", "retry"].includes(r.status);
  const current = pending ? undefined : r.rounds.find((x) => x.current);
  const earlier = r.rounds.filter((x) => x !== current);
  const previous = earlier.find((x) => !x.error && (x.summary || x.findings.length));
  return { pending, current, earlier, previous };
}

/** The review prompt (src-tauri/assets/review.*.md) and lifecycle.rs mark an issue linked to an earlier review or
 *  discussion by a fixed suffix on its title; strip it so titles stay readable. */
// the same marks review.rs raised_before() accepts: either kind of brackets, a full stop after
const RAISED = /\s*[（(]\s*(已有评论提过|raised in (the )?discussion)\s*[)）][\s。.]*$/i;
export function splitRaised(title: string): [string, boolean] {
  return RAISED.test(title) ? [title.replace(RAISED, ""), true] : [title, false];
}

export type FollowStatus = "still_open" | "partially_fixed" | "disputed";
export type FindingTrace = {
  title: string;
  raised: boolean;
  status: FollowStatus | undefined;
  /** Earlier rounds that share this issue_id, newest first (same order as Row.rounds). */
  earlier: { round: RoundView; finding: FindingView; title: string }[];
  /** True when the clean title differs from the immediately preceding round with this issue_id. */
  renamed: boolean;
  /** True when the issue has a new status or wording and should stay visible rather than folded away. */
  updated: boolean;
};

/** Link a finding back to earlier rounds sharing its issue_id so reworded or partially fixed follow-ups stay traceable. */
export function findingTrace(f: FindingView, rounds: RoundView[] = [], before?: RoundView): FindingTrace {
  const [title, raised] = splitRaised(f.title);
  const status = f.status === "still_open" || f.status === "partially_fixed" || f.status === "disputed"
    ? f.status : undefined;
  const idx = before ? rounds.indexOf(before) : -1;
  const older = idx >= 0 && f.issue_id ? rounds.slice(idx + 1) : [];
  const earlier: FindingTrace["earlier"] = [];
  for (const round of older) {
    if (round.error) continue;
    const prev = round.findings.find((x) => x.issue_id && x.issue_id === f.issue_id);
    if (prev) earlier.push({ round, finding: prev, title: splitRaised(prev.title)[0] });
  }
  const renamed = earlier.length > 0 && earlier[0].title.trim() !== title.trim();
  const updated = status === "partially_fixed" || status === "disputed" || renamed;
  return { title, raised, status, earlier, renamed, updated };
}
