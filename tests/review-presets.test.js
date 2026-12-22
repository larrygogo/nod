import { expect, test } from "bun:test";
import { applyPreset, currentPreset, reviewChoices, setFollowup } from "../ui/review-presets";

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
