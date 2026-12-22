import type { Config } from "./api";

type Review = Config["review"];
const presets = {
  daily:  { mode: "single", followup: "same_targeted", callers: "off" },
  deep:   { mode: "smart",  followup: "other_targeted", callers: "on" },
  strict: { mode: "multi",  followup: "dual_full", callers: "required" },
} as const;

export type ReviewPreset = keyof typeof presets;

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
