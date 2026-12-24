import { useEffect, useState } from "preact/hooks";
import type { ExecutionTask, ExecutionView } from "../bindings";
import type { Row } from "../api";
import { Icon } from "../icons";
import { duration, t, type Key } from "../i18n";
import { InfoTip } from "../ui";
import { checkName, checkRows, failureKind, isDiscussion, latestTasks, requests, reviewMode, taskKey } from "../review-execution";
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
  if (j.note?.title) return j.note.title;
  const role = checkName(j).split("_")[0];
  return roles[role] ? t(roles[role]) : role;
}

/** What a check was asked to look at. The fixed ones have no assignment of their own. */
function taskFocus(j: ExecutionTask) {
  if (j.note?.focus) return j.note.focus;
  const role = checkName(j).split("_")[0];
  return role === "second" ? t("run.focus_second") : role === "bugs" ? t("run.focus_bugs") : "";
}

function taskState(j: ExecutionTask) {
  const tone = j.state === "running" ? "busy" : j.state === "failed" ? "bad"
    : ["partial", "interrupted"].includes(j.state) ? "warn" : "";
  return <span class={`state-label ${tone}`}>{states[j.state] ? t(states[j.state]) : j.state}</span>;
}
export function failureExplanation(error: string, other: Key = "rv.failure_generic") {
  const kind = failureKind(error);
  return t(kind ?? other);
}
function Elapsed({ since }: { since: number }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return <span>{t("rd.duration", { time: duration(Math.max(0, Math.floor(now / 1000 - since))) })}</span>;
}

export function ReviewProgress({ r, deadline, engine }: { r: Row; deadline: string; engine: string }) {
  const run = r.execution?.active ? r.execution : null;
  const reviewing = r.status === "reviewing";
  const phases = run ? latestTasks(run.phases) : [];
  const phase = phases.find(x => x.state === "running") ?? phases[phases.length - 1];
  const discussion = phase ? isDiscussion(phase) : run?.tasks.some(isDiscussion);
  const finished = phase?.state === "succeeded";
  const active = reviewing && run?.active;
  const steps: Key[] = ["run.base", ...(discussion ? ["run.discussion" as const] : []), "run.result"];
  const step = finished ? steps.length - 1 : discussion ? 1 : 0;
  const planning = run && latestTasks(run.tasks).some((x) => x.task.endsWith("/plan") && x.state === "running");
  const title = !active ? statusLabel(r) : finished ? t("run.finalizing")
    : discussion ? t("run.discussing") : planning ? t("run.planning") : statusLabel(r);
  const mode = active ? reviewMode(run) : undefined;
  return <div class="review-box run-status">
    <div class="run-title">
      <span class="run-symbol busy">{reviewing ? <span class="spinner" /> : <Icon name="info" size={19} />}</span>
      <div class="grow">
        <h3>{title}</h3>
        {mode ? <div class="muted small">{t(`run.mode_${mode}`)}</div>
          : reviewing && engine && !finished && <div class="muted small">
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
  </div>;
}

/** Who checked what in a split review: each check's assignment and what came of it. No findings = not known yet. */
export function CheckList({ run, findings, agentName }: {
  run: ExecutionView; findings?: Row["findings"]; agentName?: (id: string) => string;
}) {
  const rows = checkRows(run);
  if (!rows.length) return null;
  const total = requests([...run.phases, ...run.tasks]);
  return <section class="check-list">
    <div class="review-section-title">
      <h3>{t("run.split")} <span class="muted small">{rows.length}</span></h3>
      {total > 0 && <span class="title-line muted small">{t("run.request_count", { n: total })}
        <InfoTip text={t("rv.request_help")} /></span>}
    </div>
    <div class="review-box">
      {rows.map(({ job: j, retries }) => {
        const { note } = j;
        const found = findings?.filter((f) => f.found_by.includes(checkName(j))).length ?? 0;
        // A follow-up only confirms what others reported, so "no issues" would read as the opposite.
        const clean = !!note && !!findings && !/^(verify|contract)_/.test(checkName(j));
        const focus = taskFocus(j);
        const left = note ? note.count - note.files.length : 0;
        return <details key={checkName(j)} class="check" data-task={taskKey(j)}>
          <summary>
            <span class="grow">
              <b>{taskName(j)}</b>
              {focus && <span class="check-focus">{focus}</span>}
              <span class="muted small">{[note && note.count > 0 && t(note.count === 1 ? "run.files_one" : "run.files", { n: note.count }), j.model].filter(Boolean).join(" · ")}</span>
            </span>
            {j.state === "running" && <span class="spinner" />}
            {j.state !== "succeeded" || (!found && !clean) ? taskState(j)
              : found ? <span class="state-label warn">{t(found === 1 ? "run.found_one" : "run.found", { n: found })}</span>
              : <span class="state-label">{t("run.found_none")}</span>}
            <Icon name="chevron" size={14} />
          </summary>
          <div class="check-body small">
            {focus && <><h4>{t("run.check_focus")}</h4><p>{focus}</p></>}
            {note?.result && <><h4>{t("run.check_result")}</h4><p>{note.result}</p></>}
            {!!note?.files.length && <><h4>{t("run.check_files")}</h4>
              <ul class="mono">{note.files.map((x) => <li key={x}>{x}</li>)}</ul>
              {left > 0 && <p class="muted">{t("run.files_more", { n: left })}</p>}</>}
            <p class="muted">{[j.engine && (agentName?.(j.engine) ?? j.engine),
              retries > 0 && t(retries === 1 ? "run.retries_one" : "run.retries", { n: retries })].filter(Boolean).join(" · ")}</p>
          </div>
        </details>;
      })}
    </div>
  </section>;
}
