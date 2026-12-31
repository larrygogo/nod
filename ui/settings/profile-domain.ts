/** Pure settings-domain operations for review presets and named profiles.
 *
 * This module deliberately has no Preact, store or page dependencies. Components can
 * use these functions with a draft configuration and keep persistence and navigation
 * in the application layer.
 */
import type { Config, ReviewProfile } from "../api";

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

export function slugProfileId(seed: string, existing: { id: string }[]): string {
  const taken = new Set(existing.map((p) => p.id.toLowerCase()));
  const base = seed.toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/^-+|-+$/g, "") || "profile";
  if (!taken.has(base)) return base;
  let i = 2;
  while (taken.has(`${base}-${i}`)) i++;
  return `${base}-${i}`;
}

export function profileFollowup(profile: ReviewProfile, review: Review): NonNullable<ReviewProfile["followup"]> {
  return profile.followup ?? (review.targeted_recheck === false ? "off" : "same_targeted");
}

export function profilePreset(profile: ReviewProfile, review: Review): ReviewPreset | "custom" {
  const mode = profile.mode ?? "single";
  const followup = profileFollowup(profile, review);
  const callers = profile.callers ?? "off";
  return (Object.keys(presets) as ReviewPreset[]).find((name) => {
    const p = presets[name];
    return p.mode === mode && p.followup === followup && p.callers === callers;
  }) ?? "custom";
}

export function applyProfilePreset(profile: ReviewProfile, name: ReviewPreset, review?: Review) {
  const { mode, followup, callers } = presets[name];
  profile.mode = mode;
  profile.followup = followup;
  profile.callers = callers;
  if (followup === "dual_full") {
    const cur = profile.max_children ?? review?.orchestration?.max_children ?? 6;
    if (cur < 2) profile.max_children = 2;
  }
}

export function profileFromTemplate(preset: ReviewPreset, name: string, config: Config): ReviewProfile {
  const existing = config.review_profiles ?? [];
  const p: ReviewProfile = {
    id: slugProfileId(preset, existing),
    name,
    repos: [],
    mode: presets[preset].mode,
    followup: presets[preset].followup,
    callers: presets[preset].callers,
    deletion_checks: false,
    approve_mode: "",
  };
  applyProfilePreset(p, preset, config.review);
  if (preset !== "daily") {
    const { planning } = reviewCapabilities(config.review);
    if (planning.length > 0) {
      p.preferred_models = { lead: { engine: planning[0].engine, model: planning[0].model } };
    }
  }
  return p;
}

export function duplicateProfile(source: ReviewProfile, name: string, existing: ReviewProfile[]): ReviewProfile {
  const copy = structuredClone(source);
  copy.id = slugProfileId(source.id, existing);
  copy.name = name;
  copy.repos = [];
  return copy;
}

export function profileTeamActive(profile: ReviewProfile): boolean {
  return profile.mode === "smart" || profile.mode === "multi";
}

export function profileIssueCodes(config: Config, profile: ReviewProfile): ("empty" | "no_api" | "no_pair" | "no_room" | "parallel")[] {
  const issues: ("empty" | "no_api" | "no_pair" | "no_room" | "parallel")[] = [];
  const { models, planning, independent } = reviewCapabilities(config.review);
  const followup = profileFollowup(profile, config.review);
  const team = profileTeamActive(profile);
  const dual = followup === "dual_full";
  const maxChildren = profile.max_children ?? config.review.orchestration?.max_children ?? 6;
  const parallel = profile.parallel_per_pr ?? config.review.orchestration?.parallel_per_pr ?? 3;
  if (!models.length) issues.push("empty");
  else if (team && !planning.length) issues.push("no_api");
  if ((dual || followup === "other_targeted") && !independent) issues.push("no_pair");
  if (dual && maxChildren < 2) issues.push("no_room");
  if (parallel > maxChildren) issues.push("parallel");
  return issues;
}

export function migrateLegacyToProfiles(config: Config, labels: { defaultName: string; modeNames: Record<string, string> }): ReviewProfile[] {
  const review = config.review;
  const { mode, followup, callers } = reviewChoices(review);
  const base: ReviewProfile = {
    id: slugProfileId("default", []),
    name: labels.defaultName,
    repos: [],
    mode: mode as ReviewProfile["mode"],
    followup: followup as ReviewProfile["followup"],
    callers: callers as ReviewProfile["callers"],
    deletion_checks: !!review.orchestration?.deletion_checks,
    ...(review.orchestration?.preferred_models && Object.keys(review.orchestration.preferred_models).length
      ? { preferred_models: structuredClone(review.orchestration.preferred_models) }
      : {}),
    approve_mode: "",
  };
  const created: ReviewProfile[] = [base];
  const byMode = new Map<string, string[]>();
  for (const rule of (review.orchestration?.per_repo ?? []) as { repo: string; mode: string }[]) {
    if (!rule.repo?.trim() || rule.mode === mode) continue;
    const list = byMode.get(rule.mode) ?? [];
    if (!list.includes(rule.repo)) list.push(rule.repo);
    byMode.set(rule.mode, list);
  }
  for (const [m, repos] of byMode.entries()) {
    const p: ReviewProfile = {
      id: slugProfileId(m, created),
      name: labels.modeNames[m] ?? m,
      repos,
      mode: m as ReviewProfile["mode"],
      followup: followup as ReviewProfile["followup"],
      callers: callers as ReviewProfile["callers"],
      deletion_checks: !!review.orchestration?.deletion_checks,
      ...(review.orchestration?.preferred_models && Object.keys(review.orchestration.preferred_models).length
        ? { preferred_models: structuredClone(review.orchestration.preferred_models) }
        : {}),
      approve_mode: "",
    };
    created.push(p);
  }
  config.review_profiles = created;
  config.default_profile = base.id;
  if (config.review.orchestration?.per_repo) {
    delete config.review.orchestration.per_repo;
  }
  return created;
}

export function setProfilePreference(profile: ReviewProfile, role: string, pick?: ModelChoice) {
  if (pick) {
    (profile.preferred_models ??= {})[role] = { engine: pick.engine, model: pick.model };
  } else if (profile.preferred_models) {
    delete profile.preferred_models[role];
    if (!Object.keys(profile.preferred_models).length) delete profile.preferred_models;
  }
}

export function profileForRepo(config: Config, repo: string): ReviewProfile | undefined {
  const profiles = config.review_profiles ?? [];
  if (!profiles.length) return undefined;
  const target = repo.toLowerCase();
  const match = (pat: string) => {
    const p = pat.trim().toLowerCase();
    if (!p) return false;
    if (p === "*") return true;
    const ps = p.split("/");
    const ts = target.split("/");
    if (ps.length < 2 || ps.length !== ts.length) return false;
    return ps.every((seg, i) => seg === "*" || (i === 0 && seg === "@me") || seg === ts[i]);
  };
  return profiles.find((p) => (p.repos ?? []).some(match))
    ?? profiles.find((p) => p.id === config.default_profile);
}

