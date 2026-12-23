import type { ExecutionTask, ExecutionView } from "./bindings";
import type { Row, RoundView } from "./api";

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
  const groups = new Map<string, RoundView[]>();
  for (const x of earlier) {
    const group = groups.get(x.sha) ?? [];
    group.push(x);
    groups.set(x.sha, group);
  }
  return { pending, current, earlier, previous, groups };
}
