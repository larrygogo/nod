import { expect, test } from "bun:test";
import { failureReasons, needsYou } from "../ui/derive";
import { checkRows, disputeNotes, displaySummary, failedStage, failureKind, foundBy, hasProcess, needsSecondModel, reviewHistory, reviewMode } from "../ui/review-execution";

test("disputed evidence needs attention without inventing an engine outage", () => {
  const current = { status: "failed", pr_state: "open", engine: "api", disputed: true, at: 12, rounds: [] };
  expect(needsYou(current)).toBe(true);
  expect(failureReasons([current], "api")).toEqual([]);
  expect(failureReasons([{ ...current, disputed: false }], "api")).toHaveLength(1);
  const error = { engine: "api", at: 10, error: "HTTP 502" };
  expect(failureReasons([{ ...current, rounds: [error] }], "api")).toHaveLength(1);
});

test("the failed discussion step stays visible after fallback and omits repaired attempts", () => {
  const failed = task("discussion/plan", 2, "", "partial");
  const run = { tasks: [task("base/plan", 1, "a"), failed, task("discussion/bugs_0", 9, "a")] };
  expect(failedStage(run)).toEqual({ failed, completed: 2, total: 3 });
  run.tasks.push(task("discussion/plan", 1, "b", "succeeded", 2));
  expect(failedStage(run)).toBeUndefined();
  expect(displaySummary("host_bugs · note\nhost_second · two", "Full", "Second")).toBe("Full · note\nSecond · two");
  expect(displaySummary("function host_bugs", "Full", "Second")).toBe("function host_bugs");
});

const task = (task, requests, model, state = "succeeded", attempt = 1) =>
  ({ task, requests, model, state, attempt });

test("an earlier review of the same head belongs in history until this run has its own verdict", () => {
  const prior = { sha: "abc", summary: "previous", findings: [] };
  const fail = { sha: "abc", error: "timeout", findings: [] };
  const old = { sha: "def", summary: "old", findings: [] };
  const rounds = [fail, prior, old];
  const during = reviewHistory({ status: "reviewing", rounds });
  expect(during.current).toBeUndefined();
  expect(during.previous).toBe(prior);
  const current = { sha: "abc", summary: "latest", current: true, findings: [] };
  const after = reviewHistory({ status: "posted", rounds: [current, ...rounds] });
  expect(after.current).toBe(current);
  expect(after.earlier).toEqual(rounds);
  expect(reviewHistory({ status: "queued", rounds: [current] }).current).toBeUndefined();
});

test("a returned verdict requiring external checks is not an engine outage", () => {
  const row = { status: "failed", pr_state: "open", engine: "api", manual_review: true, at: 12, rounds: [] };
  expect(needsYou(row)).toBe(true);
  expect(failureReasons([row], "api")).toEqual([]);
  const prior = { engine: "api", at: 10, error: "HTTP 503" };
  expect(failureReasons([{ ...row, rounds: [prior] }], "api")).toHaveLength(1);
});

test("only a review split into separate checks has a process to show", () => {
  const single = { active: false, tasks: [], phases: [task("base", 3, "alpha", "failed")] };
  expect(hasProcess(null)).toBe(false);
  expect(hasProcess(single)).toBe(false);
  expect(hasProcess({ ...single, tasks: [task("base/bugs_0", 1, "alpha")] })).toBe(true);
});

test("a failed review says why in plain words", () => {
  for (const [error, kind] of [
    ["invalid or repeated resolution", "rv.fail_reply"],
    ["the reply was cut off at the model's output limit: the verdict is not valid JSON", "rv.fail_cut"],
    ["the API returned HTTP 502: <html>", "rv.http_5xx"],
    ["the API returned HTTP 401: invalid api key", "rv.http_auth"],
    ["the API review did not finish within 25 minutes", "rv.fail_timeout"],
    ["something new", undefined],
  ]) expect(failureKind(error)).toBe(kind);
});

test("a missing second model is told apart from other manual checks", () => {
  expect(needsSecondModel("双模型审查缺少第二个模型，本次只完成了一路审查。")).toBe(true);
  expect(needsSecondModel("Dual-model review needs a second model. Only one full review ran.")).toBe(true);
  expect(needsSecondModel("剩余时间不足，已跳过讨论复查。")).toBe(false);
});

test("each check has one row: its latest pass and attempt, with every call it took", () => {
  const run = {
    active: false,
    phases: [task("base", 0, "", "partial")],
    tasks: [
      task("base/plan", 1, "alpha"),
      task("base/module_0", 2, "alpha", "failed"),
      task("base/module_0", 3, "beta", "succeeded", 2),
      task("base/second_1", 4, "beta", "failed"),
      task("base/lead_0", 1, "alpha"),
      task("discussion/module_0", 5, "beta"),
    ],
  };
  const names = (x) => checkRows(x).map(({ job, tries, count }) => [job.task, job.attempt, tries, count]);
  expect(names(run)).toEqual([["base/second_1", 1, 1, 4], ["discussion/module_0", 1, 1, 10]]);
  // rows keep their place while the review runs
  expect(names({ ...run, active: true }).map((x) => x[0])).toEqual(["discussion/module_0", "base/second_1"]);
  // planning only shows while it runs or when it failed
  expect(names({ ...run, phases: [], tasks: [task("base/plan", 1, "alpha", "running")] })).toHaveLength(1);
  // a parent that failed after its children finished is the only place that says so
  const parent = task("base", 0, "", "failed");
  expect(checkRows({ ...run, phases: [parent], tasks: [run.tasks[2]] })[0].job).toBe(parent);
});

test("a round says how it was reviewed and which checks found an issue", () => {
  const multi = { active: false, phases: [], tasks: [task("base/plan", 1, "a"), task("base/module_0", 1, "a"), task("base/second_1", 1, "b")] };
  expect(reviewMode(multi)).toBe("multi");
  expect(reviewMode({ ...multi, tasks: [task("base/bugs_0", 1, "a"), task("base/second_1", 1, "b")] })).toBe("dual");
  expect(reviewMode({ ...multi, tasks: [] })).toBeUndefined();
  expect(reviewMode(null)).toBeUndefined();
  expect(foundBy(multi, ["second_1", "gone"]).map((x) => x.task)).toEqual(["base/second_1"]);
  expect(foundBy(null, ["second_1"])).toEqual([]);
});

test("a dispute shows both sides without the host's other notes", () => {
  const side = "0123456789abcdef · Login · Fixed · guarded";
  expect(disputeNotes(["Callers · 3 symbols", side])).toEqual(["Login · Fixed · guarded"]);
  expect(disputeNotes(["old note"])).toEqual(["old note"]);
});
