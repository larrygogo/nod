import { expect, test } from "bun:test";
import { daily, engineMetrics, failureReasons, needsYou } from "../ui/derive";
import { checkRows, disputeNotes, displaySummary, failedStage, failureKind, findingTrace, foundBy, hasProcess, needsSecondModel, reviewHistory, reviewMode, splitRaised } from "../ui/review-execution";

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
    ["invalid or repeated resolution (unknown issue_id: abc123)", "rv.fail_reply"],
    ["conflicting issue IDs (got: abc123, expected: def456)", "rv.fail_reply"],
    ["HTTP 400 · 当前模型在 Chat Completions 协议下无法同时使用工具调用与默认 reasoning_effort", "rv.http_error"],
    ["the reply was cut off at the model's output limit: the verdict is not valid JSON", "rv.fail_cut"],
    ["the API returned HTTP 502: <html>", "rv.http_5xx"],
    ["the API returned HTTP 401: invalid api key", "rv.http_auth"],
    ["the API review did not finish within 25 minutes", "rv.fail_timeout"],
    ["Cannot reach the API", "rv.fail_offline"],
    ["Temporary model service failure", "rv.fail_offline"],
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
  const names = (x) => checkRows(x).map(({ job, retries }) => [job.task, job.attempt, retries]);
  expect(names(run)).toEqual([["base/second_1", 1, 0], ["discussion/module_0", 1, 1]]);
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

test("follow-up findings keep their status and trace back to earlier rounds sharing issue_id", () => {
  const f = (issue_id, status, title, path = "queries.rs", line = 1) => ({ issue_id, status, title, path, line });
  const r1 = { sha: "ff9bbd4", error: null, findings: [f("id1", "new", "全局项目目录暴露环境地址", "queries.rs", 117)] };
  const r2 = { sha: "64221ad", error: null, findings: [f("id1", "partially_fixed", "驼峰敏感键绕过（已有评论提过）", "queries.rs", 264)] };
  const r3 = { sha: "066f5a2", error: null, findings: [f("id1", "partially_fixed", "字母数字拆词使 S3 失效（已有评论提过）", "queries.rs", 234)] };
  const fail = { sha: "deadbee", error: "timeout", findings: [f("id1", "still_open", "ignored")] };
  const rounds = [r3, fail, r2, r1];

  const t3 = findingTrace(r3.findings[0], rounds, r3);
  expect(t3.title).toBe("字母数字拆词使 S3 失效");
  expect(t3.raised).toBe(true);
  expect(t3.status).toBe("partially_fixed");
  expect(t3.renamed).toBe(true);
  expect(t3.updated).toBe(true);
  expect(t3.earlier.map((x) => [x.round.sha, x.title, x.finding.line])).toEqual([
    ["64221ad", "驼峰敏感键绕过", 264],
    ["ff9bbd4", "全局项目目录暴露环境地址", 117],
  ]);

  const same = f("id1", "still_open", "全局项目目录暴露环境地址（已有评论提过）");
  const rSame = { sha: "1111111", error: null, findings: [same] };
  const tSame = findingTrace(same, [rSame, r1], rSame);
  expect(tSame.renamed).toBe(false);
  expect(tSame.updated).toBe(false);
  expect(tSame.earlier).toHaveLength(1);

  const renamedOpen = f("id1", "still_open", "改名后的同一问题（已有评论提过）");
  const rRenamed = { sha: "2222222", error: null, findings: [renamedOpen] };
  const tRenamed = findingTrace(renamedOpen, [rRenamed, r1], rRenamed);
  expect(tRenamed.renamed).toBe(true);
  expect(tRenamed.updated).toBe(true);

  const discussion = f("", "", "Discussion comment (raised in discussion)");
  const tDisc = findingTrace(discussion, [r1], undefined);
  expect(tDisc.raised).toBe(true);
  expect(tDisc.updated).toBe(false);
  expect(tDisc.earlier).toEqual([]);
  expect(splitRaised("x（已有评论提过）。")).toEqual(["x", true]);

  const stillOpenPlain = f("id1", "still_open", "未带后缀的仍未修问题");
  const rOpen = { sha: "3333333", error: null, findings: [stillOpenPlain] };
  const tOpen = findingTrace(stillOpenPlain, [rOpen, r1], rOpen);
  expect(tOpen.raised).toBe(false);
  expect(tOpen.status).toBe("still_open");
  expect(tOpen.earlier).toHaveLength(1);
});

test("daily excludes direct approvals from Nod-approved count", () => {
  const now = Math.floor(new Date(2026, 5, 10, 12, 0, 0).getTime() / 1000);
  const rows = [{
    account: "gh", key: "o/r#1", engine: "claude", pr_state: "open",
    rounds: [
      { at: now - 60, event: "APPROVE", direct: false, withdrawn: false, error: null, duration_s: 10 },
      { at: now - 30, event: "APPROVE", direct: true, withdrawn: false, error: null, duration_s: 5 },
      { at: now - 20, event: "APPROVE", direct: false, withdrawn: true, error: null, duration_s: 5 },
      { at: now - 10, event: "COMMENT", direct: false, withdrawn: false, error: null, duration_s: 20 },
    ],
  }];
  const last = daily(rows, 1, now)[0];
  expect(last.approved).toBe(1);
  expect(last.commented).toBe(1);
  expect(last.timed).toBe(4);
  expect(last.seconds).toBe(40);
});

test("engineMetrics excludes unposted and error rounds from aiRounds and sums failure tries", () => {
  const high = { severity: "high", introduced_by_pr: true };
  const rows = [{
    account: "gh", key: "o/r#2", engine: "api", model: "m1", pr_state: "open", status: "posted",
    rounds: [
      // newest first
      { sha: "c", at: 30, engine: "api", model: "m1", event: null, error: null, has_summary: true, summary: "unposted", findings: [] },
      { sha: "b", at: 20, engine: "api", model: "m1", event: "COMMENT", error: "HTTP 503", tries: 3, has_summary: true, summary: "err", findings: [] },
      { sha: "a", at: 10, engine: "api", model: "m1", event: "COMMENT", error: null, has_summary: true, summary: "real", findings: [high] },
    ],
  }];
  const [m] = engineMetrics(rows);
  expect(m.rounds).toBe(1);
  expect(m.followUps).toBe(0);
  expect(m.fixed).toBe(0);
  expect(m.failed).toBe(3);
  const [group] = failureReasons(rows, "api");
  expect(group.count).toBe(3);
  expect(group.texts[0].count).toBe(3);
});
