import type { ExecutionTask, ExecutionView } from "./bindings";
import type { Row } from "./api";

export const taskKey = (job: ExecutionTask) => `${job.task}/${job.attempt}`;
export const isDiscussion = (job: ExecutionTask) => job.task.split("/")[0] === "discussion";
export const requests = (jobs: ExecutionTask[]) => jobs.reduce((n, j) => n + j.requests, 0);

// Parent attempts own their direct calls (single review). They do not repeat their children's requests.
export function byModel(run: ExecutionView) {
  const map = new Map<string, ExecutionTask[]>();
  for (const job of [...run.phases, ...run.tasks]) {
    if (!job.requests) continue;
    const group = map.get(job.model) ?? [];
    group.push(job);
    map.set(job.model, group);
  }
  return Array.from(map, ([model, tasks]) => ({ model, tasks, count: requests(tasks) }))
    .sort((a, b) => b.count - a.count);
}

/** Group recorded requests by the concrete review engine (the Agent shown to the user).
 * Empty engine ids are kept together so an automatic route is visible instead of silently
 * disappearing from the assignment view. */
export function byAgent(run: ExecutionView) {
  const map = new Map<string, ExecutionTask[]>();
  for (const job of [...run.phases, ...run.tasks]) {
    if (!job.requests) continue;
    const agent = job.engine || "__auto__";
    const group = map.get(agent) ?? [];
    group.push(job);
    map.set(agent, group);
  }
  return Array.from(map, ([agent, tasks]) => ({ agent, tasks, count: requests(tasks) }))
    .sort((a, b) => b.count - a.count);
}

// Leave previous attempts in the journal, not in the live summary of the task they retried.
export function latestTasks(jobs: ExecutionTask[]) {
  const byName = new Map<string, ExecutionTask>();
  for (const job of jobs) {
    if ((byName.get(job.task)?.attempt ?? -1) < job.attempt) byName.set(job.task, job);
  }
  return [...byName.values()];
}

const broken = (job: ExecutionTask) => ["partial", "failed", "interrupted", "cancelled"].includes(job.state);

/** One row per check: its latest attempt, and the attempts before it. Unfinished checks come first. */
export function checkRows(run: ExecutionView) {
  const phases = run.phases.filter((p) => {
    const children = latestTasks(run.tasks).filter((j) => j.task.startsWith(`${p.task}/`));
    // A parent only repeats its children, unless it called a model itself or failed after they all finished.
    return !children.length || p.requests > 0 || (broken(p) && !children.some(unfinished));
  });
  const jobs = [...run.tasks, ...phases];
  const rank = (j: ExecutionTask) => broken(j) ? 0 : unfinished(j) ? 1 : 2;
  return latestTasks(jobs).sort((a, b) => rank(a) - rank(b)).map((job) => {
    const earlier = jobs.filter((x) => x.task === job.task && x.attempt < job.attempt);
    return { job, earlier, count: requests([job, ...earlier]) };
  });
}

/** A single agent's review is one check. Its result already says everything the process page could. */
export const hasProcess = (run: ExecutionView | null) => !!run && run.tasks.length > 0;

/** What went wrong with a review, as a text key. Unknown errors have none. */
export function failureKind(error: string) {
  const code = error.match(/\bHTTP\s+(\d{3})\b/i)?.[1];
  if (code === "503") return "rv.http_503";
  if (code?.startsWith("5")) return "rv.http_5xx";
  if (code === "429") return "rv.http_429";
  if (code === "401" || code === "403") return "rv.http_auth";
  if (code) return "rv.http_error";
  if (/output limit/i.test(error)) return "rv.fail_cut";
  if (/repeated resolution|unknown previous issue|^malformed |no JSON verdict|not valid JSON|no message content/i.test(error)) return "rv.fail_reply";
  if (/did not finish within|timed out/i.test(error)) return "rv.fail_timeout";
  if (/cannot reach the API/i.test(error)) return "rv.fail_offline";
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
export function liveTasks(run: ExecutionView) {
  const current = latestTasks(run.tasks);
  const priority = (job: ExecutionTask) => job.state === "running" ? 0 : job.state === "waiting" ? 2 : 1;
  const pending = current.filter(unfinished).sort((a, b) => priority(a) - priority(b));
  return { pending, complete: current.length - pending.length };
}

export function reviewHistory(r: Row) {
  // When a new review starts the last completed result can still be for this exact SHA.
  const pending = ["queued", "reviewing", "retry"].includes(r.status);
  const current = pending ? undefined : r.rounds.find((x) => x.current);
  const earlier = r.rounds.filter((x) => x !== current);
  const previous = earlier.find((x) => !x.error && (x.summary || x.findings.length));
  return { pending, current, earlier, previous };
}
