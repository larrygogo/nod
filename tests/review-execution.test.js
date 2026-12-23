import { expect, test } from "bun:test";
import { failureReasons, needsYou } from "../ui/derive";
import { byAgent, byModel, checkRows, displaySummary, failedStage, failureKind, hasProcess, liveTasks, needsSecondModel, reviewHistory } from "../ui/review-execution";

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

test("model totals include direct parent calls, retries and unknown models exactly once", () => {
  const run = {
    phases: [task("base", 0, ""), task("discussion", 3, "alpha")],
    tasks: [
      task("base/plan", 2, "", "partial"),
      task("base/module_0", 4, "alpha", "interrupted"),
      task("base/module_0", 6, "beta", "succeeded", 2),
    ],
  };
  expect(byModel(run).map(x => [x.model, x.count, x.tasks.length])).toEqual([
    ["alpha", 7, 2], ["beta", 6, 1], ["", 2, 1],
  ]);
  expect(byModel({ phases: [task("base", 0, "")], tasks: [] })).toEqual([]);
});

test("Agent totals keep engine identity separate from the model", () => {
  const run = {
    phases: [{ task: "base", attempt: 1, state: "succeeded", engine: "codex", model: "", requests: 2 }],
    tasks: [
      { task: "base/module_0", attempt: 1, state: "succeeded", engine: "api", model: "alpha", requests: 4 },
      { task: "base/bugs_0", attempt: 1, state: "succeeded", engine: "api", model: "beta", requests: 3 },
      { task: "base/verify_0", attempt: 1, state: "succeeded", engine: "", model: "gamma", requests: 1 },
    ],
  };
  expect(byAgent(run).map(x => [x.agent, x.count, x.tasks.length])).toEqual([
    ["api", 7, 2], ["codex", 2, 1], ["__auto__", 1, 1],
  ]);
});

test("live status uses the latest attempt and separates discussion from the initial review", () => {
  const tasks = [
    task("base/plan", 1, "alpha", "succeeded", 2),
    task("base/plan", 1, "alpha", "failed"),
    task("discussion/plan", 2, "", "partial"),
    task("discussion/bugs_0", 8, "beta", "running"),
  ];
  expect(liveTasks({ tasks })).toEqual({ complete: 1, pending: [tasks[3], tasks[2]] });
});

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

test("a queued child is pending with no request, engine failure or usage", () => {
  const queued = task("base/lead_0", 0, "", "queued");
  const run = { tasks: [task("base/module_0", 1, "alpha"), queued], phases: [] };
  expect(liveTasks(run)).toEqual({ pending: [queued], complete: 1 });
  expect(failedStage(run)).toBeUndefined();
  expect(byModel(run).map(x => x.model)).toEqual(["alpha"]);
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

test("checks list the unfinished one first and fold earlier attempts and the parent", () => {
  const run = {
    active: false,
    phases: [task("base", 0, "", "partial")],
    tasks: [
      task("base/plan", 1, "alpha"),
      task("base/module_0", 2, "alpha", "failed"),
      task("base/module_0", 3, "beta", "succeeded", 2),
      task("base/second_1", 4, "beta", "failed"),
    ],
  };
  const rows = checkRows(run);
  expect(rows.map((x) => [x.job.task, x.job.attempt, x.count])).toEqual([
    ["base/second_1", 1, 4], ["base/plan", 1, 1], ["base/module_0", 2, 5],
  ]);
  expect(rows[2].earlier).toEqual([run.tasks[1]]);
  // a parent that failed after its children finished is the only place that says so
  const parent = task("base", 0, "", "failed");
  expect(checkRows({ ...run, phases: [parent], tasks: [run.tasks[0]] })[0].job).toBe(parent);
});
