import { useEffect, useState } from "preact/hooks";
import type { ExecutionTask, ExecutionView } from "../bindings";
import type { Row } from "../api";
import { Icon } from "../icons";
import { duration, t, type Key } from "../i18n";
import { CARD_CLASS, Disclosure, InfoTip, Spinner, StateLabel, cx } from "../ui";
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
    : ["partial", "interrupted"].includes(j.state) ? "warn" : "muted";
  return <StateLabel tone={tone}>{states[j.state] ? t(states[j.state]) : j.state}</StateLabel>;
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
  return (
    <div class={cx(CARD_CLASS, "rounded-lg overflow-hidden px-[19px] py-[17px] @max-[520px]:p-[14px] [@media(max-height:740px)]:py-[14px]")}>
      <div class="flex items-center gap-[10px] @max-[520px]:flex-wrap">
        <span class="grid place-items-center h-9 w-9 shrink-0 rounded-md text-busy bg-busy-bg">
          {reviewing ? <Spinner size="lg" /> : <Icon name="info" size={19} />}
        </span>
        <div class="flex-1 min-w-0 wrap-anywhere">
          <h3 class="m-0 text-[16px] font-semibold">{title}</h3>
          {mode ? <div class="text-text-2 text-[12px] mt-[3px] block">{t(`run.mode_${mode}`)}</div>
            : reviewing && engine && !finished && <div class="text-text-2 text-[12px] mt-[3px] block">
              {t("rv.reviewing_with", { e: engine, m: r.running_model || t("rv.engine_default_model") })}
            </div>}
        </div>
        {active && (
          <div class="flex flex-col items-end gap-[2px] text-[12px] @max-[520px]:w-full @max-[520px]:flex-row @max-[520px]:pl-[46px] @max-[520px]:gap-[10px] @max-[390px]:pl-0">
            {run.started > 0 && <Elapsed since={run.started} />}
            <span class="text-text-2">{t("rv.deadline", { time: deadline })}</span>
          </div>
        )}
      </div>
      {active && (
        <div class="flex items-center gap-[10px] @max-[520px]:gap-[6px] border-t border-border pt-[14px] mt-[14px]">
          {steps.map((label, i) => (
            <span
              key={label}
              aria-current={i === step ? "step" : undefined}
              class={cx(
                "flex items-center gap-[6px] @max-[520px]:gap-1 text-[12px] @max-[390px]:text-[11px]",
                i < steps.length - 1 && "flex-1 after:content-[''] after:flex-1 after:ml-[5px] after:h-px after:bg-border-strong",
                i < step ? "[&_[data-icon]]:text-good" : i === step ? "text-busy" : "text-text-2",
              )}
            >
              {i < step ? <Icon name="check-circle" size={15} /> : (
                <i class={cx(
                  "w-[15px] h-[15px] shrink-0 rounded-full border",
                  i === step ? "border-current bg-current shadow-[inset_0_0_0_4px_var(--surface)]" : "border-border-strong",
                )} />
              )}
              {t(label)}
            </span>
          ))}
        </div>
      )}
    </div>
  );
}

/** Who checked what in a split review: each check's assignment and what came of it. No findings = not known yet. */
export function CheckList({ run, findings, agentName }: {
  run: ExecutionView; findings?: Row["findings"]; agentName?: (id: string) => string;
}) {
  const rows = checkRows(run);
  if (!rows.length) return null;
  const total = requests([...run.phases, ...run.tasks]);
  return <section class="my-[18px] mb-0">
    <div class="flex items-center justify-between flex-wrap gap-x-3 gap-y-2 mb-[10px]">
      <h3 class="m-0 text-[14px]">{t("run.split")} <span class="text-text-2 text-[12px] ml-[5px] font-normal">{rows.length}</span></h3>
      {total > 0 && <span class="flex items-center text-text-2 text-[12px]">{t("run.request_count", { n: total })}
        <InfoTip text={t("rv.request_help")} /></span>}
    </div>
    <div class={cx(CARD_CLASS, "rounded-lg overflow-hidden")}>
      {rows.map(({ job: j, retries }) => {
        const { note } = j;
        const found = findings?.filter((f) => f.found_by.includes(checkName(j))).length ?? 0;
        const clean = !!note && !!findings && !/^(verify|contract)_/.test(checkName(j));
        const focus = taskFocus(j);
        const left = note ? note.count - note.files.length : 0;
        return (
          <Disclosure
            key={checkName(j)}
            dataTask={taskKey(j)}
            class="border-t border-border first:border-t-0"
            summaryClass="flex items-start gap-[10px] px-4 py-3 text-[13px] text-text hover:bg-surface-2 focus-visible:outline-offset-[-3px]"
            summary={
              <>
                <span class="flex-1 min-w-0 wrap-anywhere">
                  <b class="font-medium">{taskName(j)}</b>
                  {focus && <span class="block mt-[3px] text-text-2 leading-[1.55] line-clamp-2 group-open:hidden">{focus}</span>}
                  <span class="block mt-[3px] text-text-2 text-[12px]">{[note && note.count > 0 && t(note.count === 1 ? "run.files_one" : "run.files", { n: note.count }), j.model].filter(Boolean).join(" · ")}</span>
                </span>
                {j.state === "running" && <Spinner class="mt-[3px] text-busy" />}
                {j.state !== "succeeded" || (!found && !clean) ? taskState(j)
                  : found ? <StateLabel tone="warn">{t(found === 1 ? "run.found_one" : "run.found", { n: found })}</StateLabel>
                  : <StateLabel>{t("run.found_none")}</StateLabel>}
                <Icon name="chevron" size={14} class="mt-[3px] text-text-3 transition-transform duration-150 ease-ui group-open:rotate-90" />
              </>
            }
          >
            <div class="pl-4 pr-[38px] pb-[14px] text-[12px] leading-[1.65] wrap-anywhere [&_h4]:mt-2 [&_h4]:mb-[3px] [&_h4:first-child]:mt-0 [&_h4]:text-[12px] [&_h4]:text-text-2 [&_p]:mt-0 [&_p]:mb-2 [&_ul]:list-none [&_ul]:mt-0 [&_ul]:mb-2 [&_ul]:p-0">
              {focus && <><h4>{t("run.check_focus")}</h4><p>{focus}</p></>}
              {note?.result && <><h4>{t("run.check_result")}</h4><p>{note.result}</p></>}
              {!!note?.files.length && <><h4>{t("run.check_files")}</h4>
                <ul class="font-mono text-[12px]">{note.files.map((x) => <li key={x}>{x}</li>)}</ul>
                {left > 0 && <p class="text-text-2">{t("run.files_more", { n: left })}</p>}</>}
              <p class="text-text-2">{[j.engine && (agentName?.(j.engine) ?? j.engine),
                retries > 0 && t(retries === 1 ? "run.retries_one" : "run.retries", { n: retries })].filter(Boolean).join(" · ")}</p>
            </div>
          </Disclosure>
        );
      })}
    </div>
  </section>;
}
