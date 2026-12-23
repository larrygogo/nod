import { useEffect, useRef, useState } from "preact/hooks";
import type { ExecutionTask, ExecutionView } from "../bindings";
import type { Row } from "../api";
import { Icon } from "../icons";
import { duration, t, type Key } from "../i18n";
import { InfoTip } from "../ui";
import { byAgent, byModel, checkRows, failureKind, isDiscussion, latestTasks, liveTasks, requests, taskKey, unfinished } from "../review-execution";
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
export function failureExplanation(error: string, other: Key = "rv.failure_generic") {
  const kind = failureKind(error);
  return t(kind ?? other);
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

function TaskGroup({ title, rows, agentName }: {
  title?: string; rows: ReturnType<typeof checkRows>; agentName?: (id: string) => string;
}) {
  if (!rows.length) return null;
  return <section>
    {title && <div class="review-section-title"><h3>{title}</h3></div>}
    <div class="review-box task-list">
      <div class="job-cols job-labels small muted">
        <span>{t("run.task")}</span><span>{t("run.agent")}</span><span>{t("run.model")}</span><span>{t("run.calls")}</span><span>{t("run.status")}</span>
      </div>
      {rows.map(({ job: j, earlier, count }) => {
        const tries = earlier.length + 1;
        return <div key={taskKey(j)} class="job-cols job-row" data-task={taskKey(j)}>
          <span>{taskName(j)}{tries > 1 && <span class="muted small"> · {t("run.tries", { n: tries })}</span>}</span>
          <span class="job-agent small muted">{j.engine && agentLabel(j.engine, agentName)}</span>
          <span class="job-model small muted">{modelLabel(j.model)}</span>
          <span class="job-calls">{times(count)}</span>{taskState(j)}
        </div>;
      })}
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
  </>;
}

/** The checks of an earlier round that did not finish, without a frame of their own. */
export function UnfinishedChecks({ run }: { run: ExecutionView }) {
  const rows = checkRows(run).filter(({ job }) => unfinished(job));
  if (!rows.length) return null;
  return <ul class="unfinished-checks">
    {rows.map(({ job }) => <li key={taskKey(job)}>
      <span>{taskName(job)}</span><span class="muted small grow">{modelLabel(job.model)}</span>{taskState(job)}
    </li>)}
  </ul>;
}

export function ExecutionDetails({ run, focus, agentName }: { run: ExecutionView; focus?: string; agentName?: (id: string) => string }) {
  const [chosen, setView] = useState<"task" | "agent" | "model">("task");
  const pane = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (focus) Array.from(pane.current?.querySelectorAll<HTMLElement>("[data-task]") ?? [])
      .find(el => el.dataset.task === focus)?.scrollIntoView({ block: "nearest" });
  }, [focus]);
  const rows = checkRows(run);
  const done = rows.filter(({ job }) => !unfinished(job)).length;
  const discussion = rows.filter(({ job }) => isDiscussion(job));
  const base = rows.filter(({ job }) => !isDiscussion(job));
  // A grouping with a single group says nothing.
  const views = (["task", "agent", "model"] as const).filter((v) =>
    v === "task" || (v === "agent" ? byAgent(run) : byModel(run)).length > 1);
  const view = views.includes(chosen) ? chosen : "task";
  return <div ref={pane}>
    <div class="review-section-title run-switch">
      <div class="title-line">
        {t(done === rows.length ? "run.all_done" : "run.some_done", { n: rows.length, done })} · {t("run.request_count", { n: run.requests })}
        <InfoTip text={t("rv.request_help", { attempts: run.attempts, interrupted: run.interrupted })} />
      </div>
      {views.length > 1 && <div class="segmented">
        {views.map((value) => <button key={value} class={view === value ? "on" : ""}
          aria-pressed={view === value} onClick={() => setView(value)}>{t(`run.by_${value}` as Key)}</button>)}
      </div>}
    </div>
    {view === "model" ? <ModelUsage run={run} agentName={agentName} /> : view === "agent" ? <AgentUsage run={run} agentName={agentName} /> : <>
      <TaskGroup title={t("run.discussion")} rows={discussion} agentName={agentName} />
      <TaskGroup title={discussion.length ? t("run.base") : undefined} rows={base} agentName={agentName} />
    </>}
  </div>;
}
