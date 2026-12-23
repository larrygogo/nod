import type { ComponentChildren } from "preact";
import { useStore } from "../store";
import { t, type Key } from "../i18n";
import { Icon } from "../icons";
import { Button, Note, Row, Select } from "../ui";
import { applyPreset, currentPreset, reviewCapabilities, reviewChoices, sameChoice, setPreference, restorePolicy, type ModelChoice } from "../review-presets";
import "../review-strategy.css";

export function ReviewGroup({ icon, title, hint, children, id }: {
  icon: string; title: string; hint: string; children: ComponentChildren; id?: string;
}) {
  return <details class="review-group" id={id}>
    <summary>
      <Icon name={icon} size={17} />
      <span>{title}</span>
      <span class="muted small">{hint}</span>
      <Icon name="chevron" size={15} />
    </summary>
    <div class="review-options">{children}</div>
  </details>;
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
  return <div class="strategy">
    <div class="strategy-heading">
      <h2>{t("set.review_preset")}</h2>
      <Button small kind="quiet" onClick={customize}>{t("strategy.adjust")}</Button>
    </div>
    <div class="strategy-list" role="group" aria-label={t("set.review_preset")}>
      {(["daily", "deep", "strict"] as const).map(name => (
        <button key={name} type="button" aria-pressed={preset === name} onClick={() => edit(c => applyPreset(c.review, name))}>
          <span>{t(`set.${name}`)}{preset === name && <Icon name="check" size={16} />}</span>
          <small>{t(`strategy.${name}`)}</small>
        </button>
      ))}
    </div>
    <div class="strategy-preview" aria-live="polite">
      <div class="strategy-flow">
        <b>{preset === "custom" ? t("set.custom") : t("strategy.default")}</b>
        {summary.map((value, index) => <span key={index}>{value}</span>)}
        {repoCount > 0 && <button type="button" onClick={customize}>{t("strategy.rules", { n: repoCount })}</button>}
      </div>
      <p class="muted small">{t("set.preset_help")}</p>
      {(callers === "on" || callers === "required") && <p class="small">{t("strategy.source")}</p>}
      {changes.length > 0 && <div class="strategy-diff">
        {changes.map(text => <p key={text}>{text}</p>)}
        <Button kind="quiet" small onClick={() => edit(c => restorePolicy(c.review, loaded.config.review))}>{t("strategy.restore")}</Button>
      </div>}
      {warnings.length > 0 && <Note tone="warn">{warnings.map(text => <p key={String(text)}>{text}</p>)}</Note>}
    </div>
  </div>;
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
  const engineName = (id: string) => catalog.find(p => p.id === id)?.name ?? id;
  const label = ({ engine, model }: ModelChoice) => [engineName(engine), model].filter(Boolean).join(" · ");
  return <ReviewGroup icon="api" title={t("strategy.models")}
    hint={t("strategy.pool", { n: models.length, p: Object.keys(preferences).length })}>
    <p class="muted small">{t("strategy.draw")}</p>
    <div class="strategy-pool">
      {models.map((pick) => <button key={JSON.stringify(pick)} type="button" onClick={() => go("plugins", `__plugin:engine:${pick.engine}`)}>
        {label(pick)} <Icon name="external" size={12} />
      </button>)}
      {!models.length && <Button small onClick={() => go("plugins")}>{t("nav.plugins")}</Button>}
    </div>
    {team && <Note>{t("set.team_help")}</Note>}
    {!team && <p class="muted small">{t("strategy.single")}</p>}
    {dual && <Note>{t("strategy.dual")}</Note>}
    {roles.map(([role, title]) => {
      const inactive = role === "quality" ? !draft.review.quality?.length : !team || (dual && role !== "lead");
      if (inactive && !preferences[role]) return null;
      const candidates = role === "lead" || role === "quality" ? planning : models;
      const pick: ModelChoice | undefined = preferences[role];
      const index = pick ? candidates.findIndex(m => sameChoice(m, pick)) : -1;
      const unavailable = !!pick && index < 0;
      const options: [string, string][] = [["", t("strategy.auto")], ...candidates.map((p, i): [string, string] => [String(i), label(p)])];
      if (unavailable) options.push(["-1", label(pick!)]);
      return <Row key={role} label={t(title)} help={unavailable ? t("strategy.missing") : inactive ? t("strategy.inactive") : undefined}>
        <Select value={pick ? String(index) : ""} options={options} onChange={value => {
          if (value !== "-1") edit(c => setPreference(c.review, role, value ? candidates[Number(value)] : undefined));
        }} />
      </Row>;
    })}
  </ReviewGroup>;
}
