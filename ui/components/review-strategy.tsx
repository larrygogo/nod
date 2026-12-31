import type { ComponentChildren } from "preact";
import { useStore } from "../store";
import { t, type Key } from "../i18n";
import { Icon } from "../icons";
import { Button, Disclosure, Note, Row, Select, cx } from "../ui";
import { applyPreset, currentPreset, reviewCapabilities, reviewChoices, sameChoice, setPreference, restorePolicy, type ModelChoice } from "../settings/profile-domain";

export const REVIEW_SELECT_WIDTH = "w-[min(308px,40vw)]! max-[660px]:w-[min(308px,70vw)]!";

export function ReviewGroup({ icon, title, hint, children, id }: {
  icon: string; title: string; hint: string; children: ComponentChildren; id?: string;
}) {
  return (
    <Disclosure
      id={id}
      class="bg-surface border border-border rounded-md scroll-mt-3 min-w-0"
      summaryClass={cx(
        "flex items-center gap-[10px] px-[17px] py-[14px] font-medium text-text",
        "max-[660px]:grid max-[660px]:grid-cols-[auto_1fr_auto] max-[660px]:gap-y-[2px]",
        "[&_svg]:text-text-3 [&_svg]:shrink-0",
        "hover:[&_svg:first-child]:text-accent-fg group-open:[&_svg:first-child]:text-accent-fg",
        "group-open:[&_svg:last-child]:rotate-90",
      )}
      summary={
        <>
          <Icon name={icon} size={17} />
          <span>{title}</span>
          <span class="text-text-2 text-[12px] ml-auto font-normal text-right max-[660px]:row-start-2 max-[660px]:col-start-2 max-[660px]:text-left max-[660px]:ml-0">
            {hint}
          </span>
          <Icon name="chevron" size={15} />
        </>
      }
    >
      <div class="mx-[17px] pt-[14px] pb-[18px] border-t border-border [&>[data-review-row=narrow]]:max-[660px]:flex-wrap [&>[data-review-row=narrow]]:max-[660px]:gap-[6px] [&_section+section]:mt-[18px]">
        {children}
      </div>
    </Disclosure>
  );
}

function customize() {
  const group = document.getElementById("review-strategy") as HTMLDetailsElement | null;
  if (!group) return;
  group.open = true;
  group.querySelector("summary")?.focus({ preventScroll: true });
  group.scrollIntoView({ block: "start" });
}

export function StrategyPicker({ summary, changes, team }: { summary: string[]; changes: string[]; team: boolean }) {
  const { draft, edit, loaded } = useStore();
  const review = draft.review;
  const preset = currentPreset(review);
  const { followup, callers } = reviewChoices(review);
  const { models, planning, independent } = reviewCapabilities(review);
  const dual = followup === "dual_full";
  const independentNeeded = dual || followup === "other_targeted";
  const repoCount = review.orchestration?.per_repo?.length ?? 0;
  const warnings = [
    !models.length ? t("strategy.empty") : team && !planning.length && t("strategy.no_api"),
    independentNeeded && !independent && t("strategy.no_pair"),
    dual && (review.orchestration?.max_children ?? 6) < 2 && t("strategy.no_room"),
  ].filter(Boolean);
  return (
    <div class="grid gap-[10px]">
      <div class="flex items-center justify-between gap-[10px]">
        <h2>{t("set.review_preset")}</h2>
        <Button small kind="quiet" onClick={customize}>{t("strategy.adjust")}</Button>
      </div>
      <div class="grid grid-cols-3 max-[660px]:grid-cols-1 gap-[10px] max-[660px]:gap-[6px]" role="group" aria-label={t("set.review_preset")}>
        {(["daily", "deep", "strict"] as const).map((name) => {
          const active = preset === name;
          return (
            <button
              key={name}
              type="button"
              aria-pressed={active}
              onClick={() => edit((c) => applyPreset(c.review, name))}
              class={cx(
                "flex flex-col gap-[5px] max-[660px]:gap-[2px] text-left px-[14px] py-[13px] max-[660px]:px-3 max-[660px]:py-[9px]",
                "border rounded-md shadow-xs cursor-pointer transition-[border-color,background-color] duration-120 ease-ui press-row",
                active
                  ? "border-accent bg-accent-bg text-accent-fg"
                  : "border-border-strong bg-surface text-text hover:border-accent",
              )}
            >
              <span class="flex items-center justify-between gap-[10px] w-full font-semibold text-[14px]">
                {t(`set.${name}`)}
                {active && <Icon name="check" size={16} />}
              </span>
              <small class="text-[12.5px] text-text-2 leading-[1.55]">{t(`strategy.${name}`)}</small>
            </button>
          );
        })}
      </div>
      <div class="grid gap-[6px] mt-1" aria-live="polite">
        <div class="flex flex-wrap items-center gap-x-[10px] gap-y-[6px]">
          <b>{preset === "custom" ? t("set.custom") : t("strategy.default")}</b>
          {summary.map((value, index) => (
            <span
              key={index}
              class={cx(index < summary.length - 1 && "after:content-['·'] after:ml-[10px] after:text-text-3")}
            >
              {value}
            </span>
          ))}
          {repoCount > 0 && (
            <button
              type="button"
              onClick={customize}
              class="text-accent-fg text-[12px] bg-transparent border-0 cursor-pointer p-0 hover:underline"
            >
              {t("strategy.rules", { n: repoCount })}
            </button>
          )}
        </div>
        <p class="text-text-2 text-[12px]">{t("set.preset_help")}</p>
        {(callers === "on" || callers === "required") && <p class="text-[12px]">{t("strategy.source")}</p>}
        {changes.length > 0 && (
          <div class="text-accent-fg text-[12px]">
            {changes.map((text) => <p key={text}>{text}</p>)}
            <Button kind="quiet" small onClick={() => edit((c) => restorePolicy(c.review, loaded.config.review))}>
              {t("strategy.restore")}
            </Button>
          </div>
        )}
        {warnings.length > 0 && <Note tone="warn">{warnings.map((text) => <p key={String(text)}>{text}</p>)}</Note>}
      </div>
    </div>
  );
}

const roles: [string, Key][] = [
  ["lead", "strategy.lead"], ["module", "rv.module"], ["bugs", "rv.bugs"],
  ["contract", "rv.contract"], ["verify", "rv.verify"], ["quality", "qa.task"],
];

export function ReviewModels({ team }: { team: boolean }) {
  const { draft, edit, catalog, go } = useStore();
  const { models, planning } = reviewCapabilities(draft.review);
  const dual = reviewChoices(draft.review).followup === "dual_full";
  const preferences = draft.review.orchestration?.preferred_models ?? {};
  const engineName = (id: string) => catalog.find((p) => p.id === id)?.name ?? id;
  const label = ({ engine, model }: ModelChoice) => [engineName(engine), model].filter(Boolean).join(" · ");
  return (
    <ReviewGroup
      icon="api"
      title={t("strategy.models")}
      hint={t("strategy.pool", { n: models.length, p: Object.keys(preferences).length })}
    >
      <p class="text-text-2 text-[12px]">{t("strategy.draw")}</p>
      <div class="flex flex-wrap items-center gap-x-[10px] gap-y-[6px] my-[10px]">
        {models.map((pick) => (
          <button
            key={JSON.stringify(pick)}
            type="button"
            onClick={() => go("plugins", `__plugin:engine:${pick.engine}`)}
            class="inline-flex items-center gap-[6px] px-2 py-1 text-accent-fg text-[12px] bg-accent-bg border-0 rounded-sm cursor-pointer wrap-anywhere hover:underline"
          >
            {label(pick)} <Icon name="external" size={12} />
          </button>
        ))}
        {!models.length && <Button small onClick={() => go("plugins")}>{t("nav.plugins")}</Button>}
      </div>
      {team && <Note>{t("set.team_help")}</Note>}
      {!team && <p class="text-text-2 text-[12px]">{t("strategy.single")}</p>}
      {dual && <Note>{t("strategy.dual")}</Note>}
      {roles.map(([role, title]) => {
        const inactive = role === "quality" ? !draft.review.quality?.length : !team || (dual && role !== "lead");
        if (inactive && !preferences[role]) return null;
        const candidates = role === "lead" || role === "quality" ? planning : models;
        const pick: ModelChoice | undefined = preferences[role];
        const index = pick ? candidates.findIndex((m) => sameChoice(m, pick)) : -1;
        const unavailable = !!pick && index < 0;
        const options: [string, string][] = [["", t("strategy.auto")], ...candidates.map((p, i): [string, string] => [String(i), label(p)])];
        if (unavailable) options.push(["-1", label(pick!)]);
        return (
          <Row
            key={role}
            label={t(title)}
            help={unavailable ? t("strategy.missing") : inactive ? t("strategy.inactive") : undefined}
          >
            <Select
              value={pick ? String(index) : ""}
              options={options}
              class={REVIEW_SELECT_WIDTH}
              onChange={(value) => {
                if (value !== "-1") edit((c) => setPreference(c.review, role, value ? candidates[Number(value)] : undefined));
              }}
            />
          </Row>
        );
      })}
    </ReviewGroup>
  );
}
