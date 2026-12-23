import { expect, test } from "bun:test";
import { applyPreset, currentPreset, reviewCapabilities, reviewChoices, restorePolicy, setFollowup, setPreference } from "../ui/review-presets";

test("undo a preset without discarding other draft edits or materializing defaults", () => {
  const saved = { targeted_recheck: false };
  const review = structuredClone(saved);
  applyPreset(review, "deep");
  restorePolicy(review, saved);
  expect(review).toEqual(saved);
  applyPreset(review, "strict");
  setPreference(review, "lead", { engine: "api", model: "m" });
  restorePolicy(review, saved);
  expect(reviewChoices(review)).toEqual(reviewChoices(saved));
  expect(review.orchestration.preferred_models.lead.model).toBe("m");
});

test("role preferences use enabled candidates and survive preset changes", () => {
  const review = {
    engines: ["api", "api:x", "codex"], api: { model: "main" },
    apis: [{ id: "x", model: "other" }, { id: "off", model: "hidden" }],
    pool: { api: [{ model: "main", weight: 1 }, { model: "zero", weight: 0 }] },
    codex: { model: "code" }, orchestration: { per_repo: [{ repo: "example/*", mode: "smart" }] },
  };
  const { models, planning, independent } = reviewCapabilities(review);
  expect(models.map(p => p.model)).toEqual(["main", "other", "code"]);
  expect(planning.map(p => p.model)).toEqual(["main", "other"]);
  expect(independent).toBe(true);
  setPreference(review, "lead", planning[1]);
  applyPreset(review, "daily");
  applyPreset(review, "strict");
  expect(review.orchestration.preferred_models.lead).toEqual({ engine: "api:x", model: "other" });
  expect(review.orchestration.per_repo[0].mode).toBe("smart");
  setPreference(review, "lead");
  expect(review.orchestration.preferred_models).toBeUndefined();
});

test("API model aliases and effort suffixes do not create an independent pair", () => {
  const review = { engines: ["api", "api:b"], api: { model: "model-high" },
    apis: [{ id: "b", model: "alias" }], orchestration: { model_aliases: { alias: "model" } } };
  expect(reviewCapabilities(review).independent).toBe(false);
  expect(reviewCapabilities({ engines: ["codex"] }).planning).toEqual([]);
});

test("reading old settings never opts into a preset or enables a disabled check", () => {
  const review = { targeted_recheck: false };
  expect(currentPreset(review)).toBe("custom");
  expect(reviewChoices(review).followup).toBe("off");
  expect(review).toEqual({ targeted_recheck: false });
  expect(reviewChoices({}).mode).toBe("single");
});

test("presets only edit the three advertised choices", () => {
  const policy = { per_repo: [{ repo: "org/*", mode: "smart" }], max_children: 5, model_aliases: { alias: "m" } };
  const review = { orchestration: structuredClone(policy), max_requests: 20 };
  for (const name of ["strict", "daily", "deep"]) {
    applyPreset(review, name);
    expect(currentPreset(review)).toBe(name);
    expect(review.orchestration).toMatchObject(policy);
    expect(review.max_requests).toBe(20);
  }
  expect(reviewChoices(review)).toEqual({ mode: "smart", followup: "other_targeted", callers: "on" });
  setFollowup(review, "off");
  expect(currentPreset(review)).toBe("custom");
  expect(review.orchestration.followup).toBeUndefined();
  expect(review.targeted_recheck).toBe(false);
  applyPreset(review, "strict");
  expect(reviewChoices(review)).toEqual({ mode: "multi", followup: "dual_full", callers: "required" });
});
