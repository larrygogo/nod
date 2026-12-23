import { useEffect, useRef, useState } from "preact/hooks";
import type { ExecutionTask, ExecutionView } from "../bindings";
import type { Row } from "../api";
import { Icon } from "../icons";
import { duration, t, type Key } from "../i18n";
import { InfoTip } from "../ui";
import { byAgent, byModel, isDiscussion, latestTasks, liveTasks, requests, taskKey } from "../review-execution";
import { statusLabel } from "./review-row";

const roles: Record<string, Key> = {
  base: "run.base", discussion: "run.discussion", quality: "qa.task",
  plan: "rv.plan", lead: "rv.lead", module: "rv.module", bugs: "rv.bugs",
  verify: "rv.verify", contract: "rv.contract", second: "rv.second",
};
const states: Record<string, Key> = {
  queued: "rv.queued_task", running: "rv.running_task", succeeded: "rv.finished_task", waiting: "rv.waiting_task",
  failed: "rv.failed_task", cancelled: "rv.cancelled_task", partial: "rv.partial_task", interrupted: "rv.interrupted_task",
};

export function taskName(j: ExecutionTask) {
  const [role, index] = (j.task.split("/")[1] ?? j.task).split("_");
  const name = roles[role] ? t(roles[role]) : role;
  return index && /^\d+$/.test(index) ? `${name} #${Number(index) + 1}` : name;
}

function taskState(j: ExecutionTask) {
  const tone = j.state === "running" ? "busy" : j.state === "failed" ? "bad"
    : ["partial", "interrupted"].includes(j.state) ? "warn" : "";
  return <span class={`state-label ${tone}`}>{states[j.state] ? t(states[j.state]) : j.state}</span>;
}
const phaseLabel = (j: ExecutionTask) => t(isDiscussion(j) ? "run.discussion" : "run.base");
const modelLabel = (model: string) => model || t("run.unknown");
export function failureExplanation(error: string) {
  const code = error.match(/\bHTTP\s+(\d{3})\b/i)?.[1];
  if (code === "503") return t("rv.http_503");
  if (code && code.startsWith("5")) return t("rv.http_5xx", { code });
  if (code === "429") return t("rv.http_429");
  if (code) return t("rv.http_error", { code });
  return t("rv.failure_generic");
}
const agentLabel = (agent: string, name?: (id: string) => string) => agent === "__auto__"
  ? t("run.agent_auto") : name?.(agent) ?? agent;
const times = (n: number) => t("run.times", { n });
const attempt = (j: ExecutionTask) => t("run.attempt", { n: j.attempt });

function Elapsed({ since }: { since: number }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return <span>{t("rd.duration", { time: duration(Math.max(0, Math.floor(now / 1000 - since))) })}</span>;
}

export function ReviewProgress({ r, deadline, engine, inspect }: {
  r: Row; deadline: string; engine: string; inspect: (key?: string) => void;
}) {
  const run = r.execution?.active ? r.execution : null;
  const reviewing = r.status === "reviewing";
  const { pending, complete } = run ? liveTasks(run) : { pending: [], complete: 0 };
  const phases = run ? latestTasks(run.phases) : [];
  const phase = phases.find(x => x.state === "running") ?? phases[phases.length - 1];
  const discussion = phase ? isDiscussion(phase) : run?.tasks.some(isDiscussion);
  const finished = phase?.state === "succeeded";
  const active = reviewing && run?.active;
  const steps: Key[] = ["run.base", ...(discussion ? ["run.discussion" as const] : []), "run.result"];
  const step = finished ? steps.length - 1 : discussion ? 1 : 0;
  const title = !active ? statusLabel(r) : finished ? t("run.finalizing")
    : discussion ? t("run.discussing") : pending.some((x) => x.task.endsWith("/plan") && x.state === "running")
      ? t("run.planning") : statusLabel(r);
  const showTasks = active && run.tasks.length > 0;
  return <>
    <div class="review-box run-status">
      <div class="run-title">
        <span class="run-symbol busy">{reviewing ? <span class="spinner" /> : <Icon name="info" size={19} />}</span>
        <div class="grow">
          <h3>{title}</h3>
          {active && discussion && !finished ? <div class="muted small">{t("run.discussion_note")}</div>
            : reviewing && !showTasks && engine && !finished && <div class="muted small">
              {t("rv.reviewing_with", { e: engine, m: r.running_model || t("rv.engine_default_model") })}
            </div>}
        </div>
        {active && <div class="run-time small">
          {run.started > 0 && <Elapsed since={run.started} />}
          <span class="muted">{t("rv.deadline", { time: deadline })}</span>
        </div>}
      </div>
      {active && <div class="phase-track">
        {steps.map((label, i) => <span key={label} aria-current={i === step ? "step" : undefined}
          class={i < step ? "finished" : i === step ? "current" : "muted"}>
          {i < step ? <Icon name="check-circle" size={15} /> : <i />}{t(label)}
        </span>)}
      </div>}
    </div>
    {showTasks && <section>
      <div class="review-section-title">
        <h3>{t("run.current")} <span class="small muted">{t("run.complete", { n: complete })}</span></h3>
        <button class="link small" onClick={() => inspect()}>{t("run.all_tasks")} <Icon name="chevron" size={13} /></button>
      </div>
      {pending.length > 0 && <div class="review-box">
        {pending.slice(0, 4).map((j) => <button key={taskKey(j)} class="run-row" onClick={() => inspect(taskKey(j))}>
          {j.state === "running" ? <span class="spinner" /> : <Icon name={["queued", "waiting"].includes(j.state) ? "info" : "alert"} size={16} />}
          <span class="grow">{taskName(j)}<span class="small muted">{phaseLabel(j)}{j.state !== "queued" && " · " + modelLabel(j.model)}</span></span>
          {taskState(j)}<Icon name="chevron" size={14} />
        </button>)}
        {pending.length > 4 && <button class="run-row" onClick={() => inspect()}>{t("run.more", { n: pending.length - 4 })}</button>}
      </div>}
    </section>}
  </>;
}

function TaskGroup({ title, jobs, focus, agentName }: { title: string; jobs: ExecutionTask[]; focus?: string; agentName?: (id: string) => string }) {
  if (!jobs.length) return null;
  return <section>
    <div class="review-section-title">
      <h3>{title} <span class="small muted">{t("run.rows", { n: jobs.length })}</span></h3>
      <span class="muted small">{t("run.request_count", { n: requests(jobs) })}</span>
    </div>
    <div class="review-box task-list">
      <div class="job-cols job-labels small muted">
        <span>{t("run.task")}</span><span>{t("run.agent")}</span><span>{t("run.model")}</span><span>{t("run.calls")}</span><span>{t("run.status")}</span>
      </div>
      {jobs.map((j) => <details key={taskKey(j)} open={focus === taskKey(j)} data-task={taskKey(j)}>
        <summary class="job-cols">
          <span>{taskName(j)}{j.attempt > 1 && <span class="muted small"> · {attempt(j)}</span>}</span>
          <span class="job-agent small muted">{agentLabel(j.engine, agentName)}</span>
          <span class="job-model small muted">{modelLabel(j.model)}</span>
          <span class="job-calls">{times(j.requests)}</span>{taskState(j)}<Icon name="chevron" size={13} />
        </summary>
        <div class="job-extra small muted">
          {phaseLabel(j)} · {attempt(j)}{j.engine && <> · {agentLabel(j.engine, agentName)}</>}
          {j.state === "partial" && <p>{t("run.incomplete")}</p>}
        </div>
      </details>)}
    </div>
  </section>;
}

function ModelUsage({ run, agentName }: { run: ExecutionView; agentName?: (id: string) => string }) {
  const groups = byModel(run);
  const total = requests([...run.phases, ...run.tasks]);
  if (!total) return <p class="muted">{t("run.empty")}</p>;
  return <>
    <div class="review-box model-usage">
      {groups.map(({ model, count, tasks }) => {
        const share = count * 100 / total;
        return <details key={model}>
          <summary>
            <span class="review-section-title"><b>{modelLabel(model)}</b>
              <span>{times(count)} · {Number(share.toFixed(1))}%</span>
            </span>
            <span class="run-bar"><i style={{ width: `${share}%` }} /></span>
            <span class="review-section-title small muted">{t("run.rows", { n: tasks.length })}
              <span class="usage-detail">{t("run.view_tasks")} <Icon name="chevron" size={12} /></span>
            </span>
          </summary>
          <div class="job-extra">{tasks.map((j) => <div key={taskKey(j)} class="review-section-title small">
            <span>{j.task.includes("/") && <>{phaseLabel(j)} · </>}{taskName(j)} · {attempt(j)}{j.engine && <> · {agentLabel(j.engine, agentName)}</>}</span>
            <span>{times(j.requests)}</span>
          </div>)}</div>
        </details>;
      })}
    </div>
    <p class="small muted run-help">{t("run.usage_note")}</p>
  </>;
}

function AgentUsage({ run, agentName }: { run: ExecutionView; agentName?: (id: string) => string }) {
  const groups = byAgent(run);
  const total = requests([...run.phases, ...run.tasks]);
  if (!total) return <p class="muted">{t("run.empty")}</p>;
  return <>
    <div class="review-box model-usage">
      {groups.map(({ agent, count, tasks }) => {
        const share = count * 100 / total;
        return <details key={agent}>
          <summary>
            <span class="review-section-title"><b>{agentLabel(agent, agentName)}</b>
              <span>{times(count)} · {Number(share.toFixed(1))}%</span>
            </span>
            <span class="run-bar"><i style={{ width: `${share}%` }} /></span>
            <span class="review-section-title small muted">{t("run.rows", { n: tasks.length })}
              <span class="usage-detail">{t("run.view_tasks")} <Icon name="chevron" size={12} /></span>
            </span>
          </summary>
          <div class="job-extra">{tasks.map((j) => <div key={taskKey(j)} class="review-section-title small">
            <span>{j.task.includes("/") && <>{phaseLabel(j)} · </>}{taskName(j)} · {modelLabel(j.model)} · {attempt(j)}</span>
            <span>{times(j.requests)}</span>
          </div>)}</div>
        </details>;
      })}
    </div>
    <p class="small muted run-help">{t("run.agent_help")}</p>
  </>;
}

export function ExecutionDetails({ run, focus, agentName }: { run: ExecutionView; focus?: string; agentName?: (id: string) => string }) {
  const [view, setView] = useState<"task" | "agent" | "model">("task");
  const pane = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (focus) Array.from(pane.current?.querySelectorAll<HTMLDetailsElement>("details[data-task]") ?? [])
      .find(el => el.dataset.task === focus)?.scrollIntoView({ block: "nearest" });
  }, [focus]);
  const all = [...run.tasks, ...run.phases];
  const currentTasks = latestTasks(run.tasks);
  const completed = currentTasks.filter((job) => job.state === "succeeded").length;
  const taskTotal = currentTasks.length;
  const incomplete = Math.max(0, taskTotal - completed);
  const summaryKey = taskTotal === 0 ? "run.execution_empty"
    : completed === taskTotal ? (run.active ? "run.execution_finalizing" : "run.execution_done")
      : run.active ? "run.execution_progress" : "run.execution_partial";
  const newFirst = (xs: ExecutionTask[]) => [...xs].reverse().sort((a, b) =>
    Number(b.state === "running") - Number(a.state === "running"));
  return <div ref={pane}>
    <section class="review-box execution-overview">
      <div class="execution-overview-head">
        <span class="execution-overview-icon"><Icon name="info" size={18} /></span>
        <div>
          <h3>{t("run.execution_title")}</h3>
          <p>{t(summaryKey, { n: taskTotal, done: completed, failed: incomplete, calls: run.requests })}</p>
        </div>
      </div>
      <div class="execution-stats" aria-label={t("run.execution_title")}>
        <div><b>{taskTotal}</b><span>{t("run.stat_checks")}</span></div>
        <div><b>{run.requests}</b><span>{t("run.stat_calls")}</span></div>
        <div><b>{run.phases.length}</b><span>{t("run.stat_flow")}</span></div>
      </div>
    </section>
    <div class="review-section-title run-switch">
      <div class="title-line">
        {t("run.breakdown_title")}
        <InfoTip text={t("rv.request_help", { attempts: run.attempts, interrupted: run.interrupted })} />
      </div>
      <div class="segmented">
        {(["task", "agent", "model"] as const).map((value) => <button key={value} class={view === value ? "on" : ""}
          aria-pressed={view === value} onClick={() => setView(value)}>{t(`run.by_${value}` as Key)}</button>)}
      </div>
    </div>
    {run.requests !== requests(all) && <p class="small muted run-help">{t("run.recorded", { n: requests(all) })}</p>}
        {view === "model" ? <ModelUsage run={run} agentName={agentName} /> : view === "agent" ? <AgentUsage run={run} agentName={agentName} /> : <>
      <p class="muted small">{t("run.counts", { n: taskTotal, p: run.phases.length })}</p>
      <TaskGroup title={t("run.discussion")} jobs={newFirst(run.tasks.filter(isDiscussion))} focus={focus} agentName={agentName} />
      <TaskGroup title={t("run.base")} jobs={run.tasks.filter(j => !isDiscussion(j))} focus={focus} agentName={agentName} />
      <TaskGroup title={t("run.phases")} jobs={newFirst(run.phases)} />
    </>}
  </div>;
}
