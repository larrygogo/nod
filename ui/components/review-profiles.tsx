// Unified named review profiles: bundle strategy, repo bindings, models, budget, and approval mode in one card.
import { useEffect, useState } from "preact/hooks";
import type { ReviewProfile } from "../api";
import { engineOn } from "../api";
import { useStore } from "../store";
import { Icon } from "../icons";
import { t, type Key } from "../i18n";
import {
  Badge, Button, Card, Disclosure, Field, INPUT_CLASS, IconButton, Note,
  Row, Select, Switch, TagInput, TextInput, cx,
} from "../ui";
import { PopMenu, type MenuItem } from "./pop-menu";
import {
  applyProfilePreset, duplicateProfile, migrateLegacyToProfiles,
  profileFollowup, profileFromTemplate, profileIssueCodes, profilePreset,
  profileTeamActive, reviewCapabilities, sameChoice, setProfilePreference,
  type ModelChoice, type ReviewPreset,
} from "../settings/profile-domain";

const ALL_ROLES: [string, Key][] = [
  ["lead", "strategy.lead"],
  ["module", "rv.module"],
  ["bugs", "rv.bugs"],
  ["contract", "rv.contract"],
  ["verify", "rv.verify"],
  ["quality", "qa.task"],
];

function OptionalNumber({
  value,
  fallback,
  onChange,
  min,
  max,
  step,
}: {
  value: number | undefined;
  fallback: number | string;
  onChange: (v: number | undefined) => void;
  min?: number;
  max?: number;
  step?: number;
}) {
  const [text, setText] = useState(value === undefined ? "" : String(value));
  const [focused, setFocused] = useState(false);
  useEffect(() => {
    if (!focused) setText(value === undefined ? "" : String(value));
  }, [value, focused]);
  return (
    <input
      data-ui-input=""
      type="number"
      min={min}
      max={max}
      step={step}
      value={text}
      placeholder={t("profile.inherit", { v: String(fallback) })}
      class={cx(INPUT_CLASS, "tabular-nums")}
      onFocus={() => setFocused(true)}
      onBlur={() => {
        setFocused(false);
        const trimmed = text.trim();
        if (trimmed === "") { onChange(undefined); return; }
        const n = Number(trimmed);
        if (Number.isFinite(n)) onChange(n);
        else setText(value === undefined ? "" : String(value));
      }}
      onInput={(e) => {
        const v = (e.target as HTMLInputElement).value;
        setText(v);
        const trimmed = v.trim();
        if (trimmed === "") { onChange(undefined); return; }
        const n = Number(trimmed);
        if (Number.isFinite(n)) onChange(n);
      }}
    />
  );
}

export function ReviewProfiles({ repoHints }: { repoHints: string[] }) {
  const { draft, edit, catalog, go } = useStore();
  const profiles = draft.review_profiles ?? [];
  const defaultId = draft.default_profile ?? "";
  const [selectedId, setSelectedId] = useState<string>(() => defaultId || profiles[0]?.id || "");
  const selected = profiles.find((p) => p.id === selectedId) ?? profiles.find((p) => p.id === defaultId) ?? profiles[0];

  useEffect(() => {
    if (selected && selected.id !== selectedId) setSelectedId(selected.id);
  }, [selected?.id, selectedId]);

  const modes: [string, string][] = [
    ["single", t("set.single")],
    ["smart", t("set.smart")],
    ["multi", t("set.multi")],
  ];
  const followups: [string, string][] = [
    ["off", t("set.check_off")],
    ["same_targeted", t("set.same_model")],
    ["other_targeted", t("set.other_model")],
    ["dual_full", t("set.dual_full")],
  ];
  const callerOptions: [string, string][] = [
    ["off", t("set.check_off")],
    ["observe", t("set.observe")],
    ["on", t("set.preload")],
    ["required", t("set.required")],
  ];
  const approveOptions: [string, string][] = [
    ["", t("profile.approve_inherit")],
    ["auto", t("profile.approve_auto")],
    ["never", t("profile.approve_never")],
  ];

  const labelOf = (list: [string, string][], v: string) => list.find(([k]) => k === v)?.[1] ?? v;

  const ensureLegacyConverted = (c: typeof draft) => {
    if (c.review_profiles?.length) return;
    migrateLegacyToProfiles(c, {
      defaultName: t("profile.default_name"),
      modeNames: {
        single: t("profile.mode_single_name"),
        smart: t("profile.mode_smart_name"),
        multi: t("profile.mode_multi_name"),
      },
    });
  };

  const addFromTemplate = (preset: ReviewPreset) => {
    const names: Record<ReviewPreset, string> = {
      daily: t("profile.add_daily"),
      deep: t("profile.add_deep"),
      strict: t("profile.add_strict"),
    };
    let nextId = "";
    edit((c) => {
      ensureLegacyConverted(c);
      const p = profileFromTemplate(preset, names[preset], c);
      (c.review_profiles ??= []).push(p);
      if (!c.default_profile) c.default_profile = p.id;
      nextId = p.id;
    });
    if (nextId) setSelectedId(nextId);
  };

  const migrate = () => {
    let nextId = "";
    edit((c) => {
      const created = migrateLegacyToProfiles(c, {
        defaultName: t("profile.default_name"),
        modeNames: {
          single: t("profile.mode_single_name"),
          smart: t("profile.mode_smart_name"),
          multi: t("profile.mode_multi_name"),
        },
      });
      nextId = created[0]?.id ?? "";
    });
    if (nextId) setSelectedId(nextId);
  };

  const addItems: MenuItem[] = [
    { label: t("profile.add_daily"), icon: "check", onClick: () => addFromTemplate("daily") },
    { label: t("profile.add_deep"), icon: "rules", onClick: () => addFromTemplate("deep") },
    { label: t("profile.add_strict"), icon: "shield", onClick: () => addFromTemplate("strict") },
  ];

  const updateSelected = (fn: (p: ReviewProfile, c: typeof draft) => void) => {
    if (!selected) return;
    edit((c) => {
      const target = c.review_profiles?.find((x) => x.id === selected.id);
      if (target) fn(target, c);
    });
  };

  const duplicateSelected = () => {
    if (!selected) return;
    let nextId = "";
    edit((c) => {
      const list = c.review_profiles ?? [];
      const copy = duplicateProfile(selected, `${selected.name}${t("profile.copy_suffix")}`, list);
      list.push(copy);
      nextId = copy.id;
    });
    if (nextId) setSelectedId(nextId);
  };

  const deleteSelected = () => {
    if (!selected) return;
    let nextId = "";
    edit((c) => {
      const list = (c.review_profiles ?? []).filter((x) => x.id !== selected.id);
      if (list.length) {
        c.review_profiles = list;
        if (c.default_profile === selected.id) c.default_profile = list[0].id;
        nextId = list[0].id;
      } else {
        delete c.review_profiles;
        delete c.default_profile;
      }
    });
    setSelectedId(nextId);
  };

  const summarize = (p: ReviewProfile) => {
    const f = profileFollowup(p, draft.review);
    const parts = [
      labelOf(modes, p.mode),
      f === "off" ? `${t("set.targeted_recheck")} ${t("set.check_off")}` : labelOf(followups, f),
      p.callers && p.callers !== "off" ? `${t("set.callers")} ${labelOf(callerOptions, p.callers)}` : "",
      p.approve_mode === "never" ? t("profile.approve_never") : p.approve_mode === "auto" ? t("profile.approve_auto") : "",
    ].filter(Boolean);
    return parts.join(" · ");
  };

  const issueText = (code: ReturnType<typeof profileIssueCodes>[number]) => {
    switch (code) {
      case "empty": return t("strategy.empty");
      case "no_api": return t("strategy.no_api");
      case "no_pair": return t("strategy.no_pair");
      case "no_room": return t("strategy.no_room");
      case "parallel": return t("profile.parallel_err");
    }
  };

  const addButton = (
    <PopMenu
      items={addItems}
      label={t("profile.add")}
      trigger={
        <span class="inline-flex items-center gap-[6px]">
          <Icon name="plus" size={14} />
          <span>{t("profile.add")}</span>
        </span>
      }
      triggerClass={cx(
        "inline-flex items-center justify-center gap-[6px] h-7 px-[10px] rounded-sm border border-border-strong",
        "bg-surface text-text text-[12px] font-sans font-medium cursor-pointer whitespace-nowrap shadow-xs press-sm",
        "hover:bg-surface-2",
      )}
    />
  );

  if (!profiles.length) {
    return (
      <Card class="flex items-start justify-between gap-4 flex-wrap bg-[color-mix(in_srgb,var(--accent-bg)_55%,var(--surface))]! border-accent/20!">
        <div class="grid gap-1 min-w-0 flex-[1_1_260px]">
          <h3 class="m-0 text-[13.5px] font-semibold text-text">{t("profile.migrate_title")}</h3>
          <p class="m-0 text-[12px] text-text-2 leading-[1.55]">{t("profile.migrate_hint")}</p>
        </div>
        <div class="flex items-center gap-2 shrink-0 flex-wrap">
          <Button small kind="primary" icon="rules" onClick={migrate}>{t("profile.migrate")}</Button>
          {addButton}
        </div>
      </Card>
    );
  }

  const engines = catalog.filter((p) => p.kind === "engine");
  const engineName = (id: string) => engines.find((p) => p.id === id)?.name ?? id;
  const enabledEngineOpts: [string, string][] = [
    ["", t("profile.engine_any")],
    ...engines.filter((p) => engineOn(draft, p.id)).map((p): [string, string] => [p.id, p.name]),
  ];

  const { models, planning } = reviewCapabilities(draft.review);
  const modelLabel = ({ engine, model }: ModelChoice) => [engineName(engine), model].filter(Boolean).join(" · ");

  const activePreset = selected ? profilePreset(selected, draft.review) : "custom";
  const activeFollowup = selected ? profileFollowup(selected, draft.review) : "same_targeted";
  const team = selected ? profileTeamActive(selected) : false;
  const dual = activeFollowup === "dual_full";
  const issues = selected ? profileIssueCodes(draft, selected) : [];
  const smartActive = selected?.mode === "smart";
  const baseSmart = draft.review.orchestration?.smart ?? { files: 20, changed_lines: 800, modules: 3 };
  const baseMaxChildren = draft.review.orchestration?.max_children ?? 6;
  const baseParallel = draft.review.orchestration?.parallel_per_pr ?? 3;
  const baseReplans = draft.review.orchestration?.max_replans ?? 2;
  const baseContext = draft.review.orchestration?.context_lines ?? 20;

  if (selected?.engine && !enabledEngineOpts.some(([id]) => id === selected.engine)) {
    enabledEngineOpts.push([selected.engine, `${engineName(selected.engine)} (${t("pl.disabled")})`]);
  }

  const renderRoleRow = ([role, title]: [string, Key]) => {
    if (!selected) return null;
    const preferences = selected.preferred_models ?? {};
    const inactive = role === "quality" ? !draft.review.quality?.length : !team || (dual && role !== "lead");
    if (inactive && !preferences[role]) return null;
    const candidates = role === "lead" || role === "quality" ? planning : models;
    const pick = preferences[role];
    const index = pick ? candidates.findIndex((m) => sameChoice(m, pick)) : -1;
    const unavailable = !!pick && index < 0;
    const options: [string, string][] = [
      ["", t("strategy.auto")],
      ...candidates.map((p, i): [string, string] => [String(i), modelLabel(p)]),
    ];
    if (unavailable) options.push(["-1", modelLabel(pick!)]);
    return (
      <Row
        key={role}
        label={t(title)}
        help={unavailable ? t("strategy.missing") : inactive ? t("strategy.inactive") : undefined}
      >
        <Select
          value={pick ? String(index) : ""}
          options={options}
          class="w-[min(280px,42vw)] max-[660px]:w-full"
          onChange={(v) => {
            if (v === "-1") return;
            updateSelected((p) => setProfilePreference(p, role, v ? candidates[Number(v)] : undefined));
          }}
        />
      </Row>
    );
  };

  return (
    <div class="grid gap-3 min-w-0">
      <div class="flex items-start justify-between gap-3 flex-wrap">
        <div class="grid gap-[2px] min-w-0">
          <h2>{t("profile.title")}</h2>
          <p class="m-0 text-[12px] text-text-2">{t("profile.desc")}</p>
        </div>
        {addButton}
      </div>

      {/* Compact profile switcher cards */}
      <div class="grid grid-cols-2 max-[620px]:grid-cols-1 gap-2 min-w-0" role="tablist" aria-label={t("profile.title")}>
        {profiles.map((p) => {
          const isSelected = selected?.id === p.id;
          const isDefault = p.id === defaultId;
          const pIssues = profileIssueCodes(draft, p);
          return (
            <button
              key={p.id}
              type="button"
              role="tab"
              aria-selected={isSelected}
              onClick={() => setSelectedId(p.id)}
              class={cx(
                "flex flex-col items-start gap-[5px] text-left px-[13px] py-[11px] rounded-md border cursor-pointer min-w-0 press-row",
                isSelected
                  ? "border-accent bg-accent-bg shadow-xs"
                  : "border-border bg-surface hover:border-border-strong hover:bg-surface-2/40",
              )}
            >
              <div class="flex items-center justify-between gap-2 w-full min-w-0">
                <div class="flex items-center gap-[6px] min-w-0">
                  <span class={cx("text-[13.5px] font-semibold overflow-hidden text-ellipsis whitespace-nowrap", isSelected ? "text-accent-fg" : "text-text")}>
                    {p.name || p.id}
                  </span>
                  {isDefault && <Badge tone="info" class="h-[18px] text-[11px] shrink-0">{t("profile.default")}</Badge>}
                </div>
                {pIssues.length > 0 && (
                  <Badge tone="warn" class="h-[18px] text-[11px] shrink-0">{t("profile.issues_badge", { n: pIssues.length })}</Badge>
                )}
              </div>
              <div class="text-[12px] text-text-2 leading-[1.45] line-clamp-1 w-full">{summarize(p)}</div>
              <div class="flex flex-wrap gap-1 w-full">
                {(p.repos ?? []).length > 0 ? (
                  (p.repos ?? []).slice(0, 3).map((r) => (
                    <span key={r} class="px-[6px] py-[1px] rounded-[4px] bg-surface-2 text-text-2 font-mono text-[11px] max-w-full overflow-hidden text-ellipsis whitespace-nowrap">{r}</span>
                  ))
                ) : (
                  <span class="text-[11px] text-text-3">{isDefault ? t("profile.fallback") : t("profile.no_repos")}</span>
                )}
                {(p.repos ?? []).length > 3 && (
                  <span class="px-[5px] py-[1px] rounded-[4px] bg-surface-2 text-text-3 text-[11px]">+{(p.repos ?? []).length - 3}</span>
                )}
              </div>
            </button>
          );
        })}
      </div>

      {/* Unified profile editor */}
      {selected && (
        <Card class="flex flex-col gap-4 min-w-0">
          {/* Identity & actions */}
          <div class="flex items-start justify-between gap-3 flex-wrap pb-3 border-b border-border">
            <div class="grid grid-cols-2 max-[620px]:grid-cols-1 gap-3 flex-[1_1_300px] min-w-0">
              <Field label={t("profile.name")}>
                <TextInput
                  value={selected.name}
                  placeholder={t("profile.default_name")}
                  onInput={(v) => updateSelected((p) => { p.name = v; })}
                />
              </Field>
              <Field label={t("profile.note")}>
                <TextInput
                  value={selected.description ?? ""}
                  placeholder={t("profile.note_ph")}
                  onInput={(v) => updateSelected((p) => {
                    if (v) p.description = v;
                    else delete p.description;
                  })}
                />
              </Field>
            </div>
            <div class="flex items-center gap-[6px] shrink-0 pt-[22px] max-[620px]:pt-0">
              {selected.id !== defaultId && (
                <Button small onClick={() => edit((c) => { c.default_profile = selected.id; })}>
                  {t("profile.set_default")}
                </Button>
              )}
              <Button small icon="copy" onClick={duplicateSelected}>{t("profile.duplicate")}</Button>
              <IconButton icon="trash" size={15} label={t("profile.delete")} onClick={deleteSelected} class="text-text-3 hover:text-bad!" />
            </div>
          </div>

          {/* Bound repositories */}
          <Field label={t("profile.repos")} tip={t("profile.repos_hint")} as="div">
            <TagInput
              kind="repo"
              value={selected.repos ?? []}
              suggest={repoHints}
              placeholder={t("profile.repos_ph")}
              onChange={(v) => updateSelected((p) => {
                if (v.length) p.repos = v;
                else delete p.repos;
              })}
            />
          </Field>

          {/* Quick preset strength */}
          <div class="grid gap-2">
            <div class="flex items-center justify-between gap-2">
              <span class="text-[12px] font-medium text-text-2">{t("profile.strength")}</span>
              {activePreset === "custom" && <Badge tone="muted">{t("set.custom")}</Badge>}
            </div>
            <div class="grid grid-cols-3 max-[620px]:grid-cols-1 gap-2">
              {(["daily", "deep", "strict"] as const).map((preset) => {
                const active = activePreset === preset;
                return (
                  <button
                    key={preset}
                    type="button"
                    aria-pressed={active}
                    onClick={() => updateSelected((p, c) => applyProfilePreset(p, preset, c.review))}
                    class={cx(
                      "flex flex-col gap-[2px] text-left px-3 py-[9px] rounded-sm border cursor-pointer press-row",
                      active
                        ? "border-accent bg-accent-bg text-accent-fg"
                        : "border-border-strong bg-surface text-text hover:border-accent",
                    )}
                  >
                    <span class="flex items-center justify-between w-full text-[13px] font-semibold">
                      {t(`set.${preset}`)}
                      {active && <Icon name="check" size={14} />}
                    </span>
                    <small class="text-[11.5px] text-text-2 leading-[1.4]">{t(`strategy.${preset}`)}</small>
                  </button>
                );
              })}
            </div>
          </div>

          {/* Core 4 choices in a clean 2x2 grid */}
          <div class="grid grid-cols-2 max-[620px]:grid-cols-1 gap-3">
            <Field label={t("set.default_mode")} tip={t("set.review_mode_help")} as="div">
              <Select
                value={selected.mode}
                options={modes}
                onChange={(v) => updateSelected((p) => { p.mode = v as ReviewProfile["mode"]; })}
              />
            </Field>
            <Field label={t("set.targeted_recheck")} tip={t("set.targeted_recheck_help")} as="div">
              <Select
                value={activeFollowup}
                options={followups}
                onChange={(v) => updateSelected((p) => { p.followup = v as ReviewProfile["followup"]; })}
              />
            </Field>
            <Field label={t("set.callers")} tip={t("set.callers_help")} as="div">
              <Select
                value={selected.callers ?? "off"}
                options={callerOptions}
                onChange={(v) => updateSelected((p) => { p.callers = v as ReviewProfile["callers"]; })}
              />
            </Field>
            <Field label={t("profile.approve")} as="div">
              <Select
                value={selected.approve_mode ?? ""}
                options={approveOptions}
                onChange={(v) => updateSelected((p) => {
                  if (v) p.approve_mode = v as ReviewProfile["approve_mode"];
                  else delete p.approve_mode;
                })}
              />
            </Field>
          </div>

          {/* Inline preflight issues with one-click fixes */}
          {issues.length > 0 && (
            <Note tone="warn">
              <div class="grid gap-2">
                {issues.map((code) => (
                  <div key={code} class="flex items-center justify-between gap-2 flex-wrap">
                    <span>{issueText(code)}</span>
                    {(code === "empty" || code === "no_api" || code === "no_pair") && (
                      <Button small onClick={() => go("plugins")}>{t("profile.manage_engines")}</Button>
                    )}
                    {code === "no_room" && (
                      <Button small onClick={() => updateSelected((p) => { p.max_children = 2; })}>
                        {t("profile.fix_room")}
                      </Button>
                    )}
                    {code === "parallel" && (
                      <Button small onClick={() => updateSelected((p, c) => {
                        p.parallel_per_pr = p.max_children ?? c.review.orchestration?.max_children ?? 6;
                      })}>
                        {t("profile.fix_parallel")}
                      </Button>
                    )}
                  </div>
                ))}
              </div>
            </Note>
          )}

          {/* Primary engine & lead model */}
          <div class="pt-3 border-t border-border grid gap-2">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <span class="text-[12px] font-medium text-text-2">{t("strategy.models")}</span>
              <Button small kind="quiet" icon="external" onClick={() => go("plugins")}>{t("profile.manage_engines")}</Button>
            </div>
            <Row label={t("profile.engine")} help={t("profile.models_hint")}>
              <Select
                value={selected.engine ?? ""}
                options={enabledEngineOpts}
                class="w-[min(280px,42vw)] max-[660px]:w-full"
                onChange={(v) => updateSelected((p) => {
                  if (v) p.engine = v;
                  else delete p.engine;
                })}
              />
            </Row>
            {team && renderRoleRow(ALL_ROLES[0])}
            {dual && <Note>{t("strategy.dual")}</Note>}
          </div>

          {/* Collapsible advanced tuning */}
          <Disclosure
            class="border-t border-border pt-2"
            summaryClass="flex items-center gap-2 py-1 text-[12.5px] font-medium text-text-2 hover:text-text [&_svg:last-child]:ml-auto [&_svg:last-child]:transition-transform group-open:[&_svg:last-child]:rotate-90"
            summary={
              <>
                <Icon name="settings" size={14} />
                <span>{t("profile.advanced")}</span>
                <span class="text-[11.5px] font-normal text-text-3">{t("profile.advanced_hint")}</span>
                <Icon name="chevron" size={14} />
              </>
            }
          >
            <div class="pt-2 grid gap-1">
              {smartActive && (
                <>
                  <Note>{t("set.smart_help")}</Note>
                  {([
                    ["files", baseSmart.files, t("set.smart_files")],
                    ["changed_lines", baseSmart.changed_lines, t("set.smart_lines")],
                    ["modules", baseSmart.modules, t("set.smart_modules")],
                  ] as const).map(([key, fb, label]) => (
                    <Row key={key} label={label}>
                      <OptionalNumber
                        min={1}
                        value={selected.smart?.[key]}
                        fallback={fb}
                        onChange={(v) => updateSelected((p) => {
                          if (v === undefined) {
                            if (p.smart) {
                              delete (p.smart as Record<string, number | undefined>)[key];
                              if (!Object.keys(p.smart).length) delete p.smart;
                            }
                            return;
                          }
                          p.smart = { ...baseSmart, ...p.smart, [key]: v };
                        })}
                      />
                    </Row>
                  ))}
                </>
              )}
              {activeFollowup !== "off" && activeFollowup !== "dual_full" && (
                <>
                  <Row label={t("set.deletions")} tip={t("set.deletions_help")}>
                    <Switch
                      on={!!selected.deletion_checks}
                      label={t("set.deletions")}
                      onChange={(v) => updateSelected((p) => { p.deletion_checks = v; })}
                    />
                  </Row>
                  <Row label={t("set.recheck_timeout")} help={t("set.recheck_timeout_help")}>
                    <OptionalNumber
                      min={15}
                      value={selected.recheck_timeout_seconds}
                      fallback={draft.review.recheck_timeout_seconds ?? 300}
                      onChange={(v) => updateSelected((p) => {
                        if (v === undefined) delete p.recheck_timeout_seconds;
                        else p.recheck_timeout_seconds = v;
                      })}
                    />
                  </Row>
                </>
              )}
              {(selected.callers ?? "off") !== "off" && (
                <Row label={t("set.context_lines")} tip={t("set.context_lines_help")}>
                  <OptionalNumber
                    min={1}
                    max={100}
                    value={selected.context_lines}
                    fallback={baseContext}
                    onChange={(v) => updateSelected((p) => {
                      if (v === undefined) delete p.context_lines;
                      else p.context_lines = v;
                    })}
                  />
                </Row>
              )}
              <Row label={t("set.timeout")} tip={t("set.timeout_help")}>
                <OptionalNumber
                  min={0}
                  step={0.5}
                  value={selected.timeout_min}
                  fallback={draft.review.timeout_min}
                  onChange={(v) => updateSelected((p) => {
                    if (v === undefined) delete p.timeout_min;
                    else p.timeout_min = v;
                  })}
                />
              </Row>
              <Row label={t("set.max_requests")} tip={t("set.max_requests_help")}>
                <OptionalNumber
                  min={0}
                  value={selected.max_requests}
                  fallback={draft.review.max_requests ?? 0}
                  onChange={(v) => updateSelected((p) => {
                    if (v === undefined) delete p.max_requests;
                    else p.max_requests = v;
                  })}
                />
              </Row>
              {(team || dual || (draft.review.quality?.length ?? 0) > 0) && (
                <>
                  <Row label={t("set.children")}>
                    <OptionalNumber
                      min={1}
                      max={32}
                      value={selected.max_children}
                      fallback={baseMaxChildren}
                      onChange={(v) => updateSelected((p) => {
                        if (v === undefined) delete p.max_children;
                        else p.max_children = v;
                      })}
                    />
                  </Row>
                  <Row label={t("set.parallel_pr")}>
                    <OptionalNumber
                      min={1}
                      max={8}
                      value={selected.parallel_per_pr}
                      fallback={baseParallel}
                      onChange={(v) => updateSelected((p) => {
                        if (v === undefined) delete p.parallel_per_pr;
                        else p.parallel_per_pr = v;
                      })}
                    />
                  </Row>
                  <Row label={t("set.replans")}>
                    <OptionalNumber
                      min={0}
                      max={3}
                      value={selected.max_replans}
                      fallback={baseReplans}
                      onChange={(v) => updateSelected((p) => {
                        if (v === undefined) delete p.max_replans;
                        else p.max_replans = v;
                      })}
                    />
                  </Row>
                </>
              )}
              {ALL_ROLES.slice(1).map(renderRoleRow)}
            </div>
          </Disclosure>
        </Card>
      )}
    </div>
  );
}

