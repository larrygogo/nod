import { expect, test } from "bun:test";
import {
  applyPreset, applyProfilePreset, currentPreset, duplicateProfile,
  migrateLegacyToProfiles, profileForRepo, profileFromTemplate,
  profileIssueCodes, profilePreset, reviewCapabilities, reviewChoices,
  restorePolicy, setFollowup, setPreference, setProfilePreference,
} from "../ui/review-presets";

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

test("profile helpers create templates, detect issues, match subgroups, and duplicate cleanly", () => {
  const cfg = {
    language: "zh-CN",
    review: {
      engines: ["api", "api:b"],
      api: { model: "model-a" },
      apis: [{ id: "b", model: "model-b" }],
      orchestration: { max_children: 1, parallel_per_pr: 1 },
      per_repo: [],
    },
    scope: { repos: [], exclude_repos: [], team_requests: false },
    approve: { mode: "auto", repos: [], authors: [], exclude_repos: [], exclude_authors: [] },
    daemon: { poll_seconds: 60, refresh_seconds: 60 },
    notify: { channels: [], channel: "none" },
  };
  const strict = profileFromTemplate("strict", "Strict", cfg);
  expect(strict.mode).toBe("multi");
  expect(strict.followup).toBe("dual_full");
  expect(strict.callers).toBe("required");
  expect(strict.max_children).toBe(2);
  expect(strict.preferred_models.lead).toEqual({ engine: "api", model: "model-a" });
  expect(profilePreset(strict, cfg.review)).toBe("strict");
  expect(profileIssueCodes(cfg, strict)).toEqual([]);

  strict.max_children = 1;
  expect(profileIssueCodes(cfg, strict)).toContain("no_room");
  applyProfilePreset(strict, "strict", cfg.review);
  expect(strict.max_children).toBe(2);

  strict.repos = ["acme/*", "group/sub/svc"];
  const copy = duplicateProfile(strict, "Strict Copy", [strict]);
  expect(copy.id).toBe("strict-2");
  expect(copy.repos).toEqual([]);

  cfg.review_profiles = [strict, copy];
  cfg.default_profile = copy.id;
  expect(profileForRepo(cfg, "acme/web")?.id).toBe(strict.id);
  expect(profileForRepo(cfg, "group/sub/svc")?.id).toBe(strict.id);
  expect(profileForRepo(cfg, "group/other/svc")?.id).toBe(copy.id);

  setProfilePreference(copy, "bugs", { engine: "api:b", model: "model-b" });
  expect(copy.preferred_models.bugs.model).toBe("model-b");
  setProfilePreference(copy, "bugs");
  expect(copy.preferred_models.bugs).toBeUndefined();
});

test("migrateLegacyToProfiles converts global settings and per_repo modes into named profiles", () => {
  const cfg = {
    review: {
      targeted_recheck: true,
      orchestration: {
        mode: "single",
        callers: "observe",
        deletion_checks: true,
        per_repo: [
          { repo: "acme/core", mode: "multi" },
          { repo: "acme/api", mode: "multi" },
          { repo: "acme/web", mode: "single" },
        ],
        preferred_models: { lead: { engine: "api", model: "m" } },
      },
      per_repo: [],
    },
  };
  const created = migrateLegacyToProfiles(cfg, {
    defaultName: "Default",
    modeNames: { single: "Single", smart: "Smart", multi: "Multi" },
  });
  expect(created.length).toBe(2);
  expect(cfg.default_profile).toBe(created[0].id);
  expect(created[0].mode).toBe("single");
  expect(created[0].callers).toBe("observe");
  expect(created[0].deletion_checks).toBe(true);
  expect(created[1].mode).toBe("multi");
  expect(created[1].repos).toEqual(["acme/core", "acme/api"]);
  expect(cfg.review.orchestration.per_repo).toBeUndefined();
});
