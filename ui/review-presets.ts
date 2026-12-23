import type { Config } from "./api";

type Review = Config["review"];
const presets = {
  daily:  { mode: "single", followup: "same_targeted", callers: "off" },
  deep:   { mode: "smart",  followup: "other_targeted", callers: "on" },
  strict: { mode: "multi",  followup: "dual_full", callers: "required" },
} as const;

export type ReviewPreset = keyof typeof presets;
export type ModelChoice = { engine: string; model: string };

// A preference can only select an enabled pair from the same pool as the
// worker. Keep engine identity even when two providers use the same model ID.
export function reviewModels(review: Review): ModelChoice[] {
  const engines = review.engines ?? ["claude"];
  return engines.flatMap((engine) => {
    const api = engine === "api" ? review.api : review.apis?.find((a: { id: string }) => engine === `api:${a.id}`);
    const configured = api?.model ?? (engine === "claude" ? review.model : review[engine]?.model) ?? "";
    const pool: { model: string; weight: number }[] = review.pool?.[engine] ?? [];
    const models = pool.length ? pool.filter((m) => m.weight > 0).map((m) => m.model) : [configured];
    return [...new Set(models)].filter((m) => !apiRole(engine) || (api && m.trim()))
      .map((model) => ({ engine, model }));
  });
}

export const apiRole = (engine: string) => engine === "api" || engine.startsWith("api:");
export const sameChoice = (a: ModelChoice, b: ModelChoice) => a.engine === b.engine && a.model === b.model;

export function setPreference(review: Review, role: string, pick?: ModelChoice) {
  const policy = review.orchestration ??= {};
  if (pick) (policy.preferred_models ??= {})[role] = { engine: pick.engine, model: pick.model };
  else if (policy.preferred_models) {
    delete policy.preferred_models[role];
    if (!Object.keys(policy.preferred_models).length) delete policy.preferred_models;
  }
}

export function reviewCapabilities(review: Review) {
  const models = reviewModels(review);
  const planning = models.filter((m) => apiRole(m.engine));
  const reportable = models.filter((m) => apiRole(m.engine) || m.engine === "claude");
  // Match the worker's deployment normalization for preflight hints.
  // Only reported identities can prove independence after execution.
  const normalize = (name: string) => name.trim().split("/").pop()!.toLowerCase()
    .replace(/(?:[-_:](?:xhigh|high|medium|low|minimal|thinking|latest|20\d{2}-?[01]\d-?[0-3]\d))+$/, "").replace(/[._]/g, "-");
  const aliases = new Map(Object.entries<string>(review.orchestration?.model_aliases ?? {})
    .map(([k, v]) => [normalize(k), normalize(v)]));
  const identity = ({ model }: ModelChoice) => {
    let name = normalize(model);
    const seen = new Set<string>();
    while (aliases.has(name) && aliases.get(name) !== name) {
      if (seen.has(name)) return "";
      seen.add(name);
      name = aliases.get(name)!;
    }
    return /^(unknown|default|auto|latest|none)$/.test(name) || !/^[a-z0-9:+-]{1,200}$/.test(name) ? "" : name;
  };
  const independent = new Set(reportable.map(identity).filter(Boolean)).size >= 2;
  return { models, planning, independent };
}

// Undo only the three preset fields, including omission in old settings.
export function restorePolicy(review: Review, saved: Review) {
  const policy = review.orchestration ??= {};
  for (const key of ["mode", "followup", "callers"]) {
    if (saved.orchestration?.[key] === undefined) delete policy[key];
    else policy[key] = saved.orchestration[key];
  }
  if (!saved.orchestration && !Object.keys(policy).length) delete review.orchestration;
  if (saved.targeted_recheck === undefined) delete review.targeted_recheck;
  else review.targeted_recheck = saved.targeted_recheck;
}

export function reviewChoices(review: Review) {
  const policy = review.orchestration;
  return {
    mode: policy?.mode ?? "single",
    followup: policy?.followup ?? (review.targeted_recheck === false ? "off" : "same_targeted"),
    callers: policy?.callers ?? "off",
  };
}

export function currentPreset(review: Review) {
  const { mode, followup, callers } = reviewChoices(review);
  return (Object.keys(presets) as ReviewPreset[]).find((name) => {
    const p = presets[name];
    return p.mode === mode && p.followup === followup && p.callers === callers;
  }) ?? "custom";
}

export function setFollowup(review: Review, value: string) {
  review.targeted_recheck = value !== "off";
  if (value === "other_targeted" || value === "dual_full") (review.orchestration ??= {}).followup = value;
  else if (review.orchestration) delete review.orchestration.followup;
}

// Only fill the three choices shown in the preview. Never replace repo rules,
// model pools, capability aliases or the user's spending and concurrency limits.
export function applyPreset(review: Review, name: ReviewPreset) {
  const { mode, followup, callers } = presets[name];
  const policy = review.orchestration ??= {};
  policy.mode = mode;
  policy.callers = callers;
  setFollowup(review, followup);
}
