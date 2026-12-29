// Settings: general, approval rules, review scope, reviewing, files, about. Plugin settings live under Plugins.
import { useEffect, useRef, useState } from "preact/hooks";
import { api } from "../api";
import { ReviewQuality } from "../components/review-quality";
import { Icon } from "../icons";
import { useStore, useUpdate } from "../store";
import { reviewChoices, setFollowup } from "../review-presets";
import { ReviewGroup, ReviewModels, StrategyPicker } from "../components/review-strategy";
import { getTheme, setTheme, type Theme } from "../theme";
import { ago, setLang, t } from "../i18n";
import { Badge, Card, TagInput, cleanLogin, cleanRepo, Note, Row, Section, Segmented, Select, Switch, Tabs, TextInput, Button, InfoTip } from "../ui";

/** Export and import the settings. They live in the local database; a file is only for carrying them elsewhere or
 *  keeping a copy. Import reads the file in the window (a plain file picker) and replaces the saved settings. */
function ConfigFile() {
  const { reloadConfig, toast } = useStore();
  const pick = () => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = ".toml,text/plain";
    input.onchange = async () => {
      const f = input.files?.[0];
      if (!f) return;
      try {
        await api.importConfig(await f.text());
        await reloadConfig();
        toast(t("set.imported"));
      } catch (e) {
        toast(t("set.import_failed", { e: String(e) }), "bad");
      }
    };
    input.click();
  };
  const exp = async () => {
    try { toast(t("set.exported", { p: await api.exportConfig() })); }
    catch (e) { toast(String(e), "bad"); }
  };
  return <>
    <Button icon="download" onClick={exp}>{t("set.export")}</Button>
    <Button icon="upload" onClick={pick}>{t("set.import")}</Button>
  </>;
}

function useRowKeys(count: number) {
  const next = useRef(1);
  const keys = useRef<number[]>([]);
  while (keys.current.length < count) keys.current.push(next.current++);
  if (keys.current.length > count) keys.current.length = count;
  return { keys: keys.current, remove: (i: number) => keys.current.splice(i, 1) };
}

function NumberInput({ value, onChange }: { value: number; onChange: (v: number) => void }) {
  const [text, setText] = useState(String(value));
  const [focused, setFocused] = useState(false);
  useEffect(() => { if (!focused) setText(String(value)); }, [value, focused]);
  return (
    <input class="input" type="number" value={text}
      onFocus={() => setFocused(true)}
      onBlur={() => {
        setFocused(false);
        const trimmed = text.trim();
        const n = Number(trimmed);
        if (trimmed !== "" && Number.isFinite(n)) onChange(n);
        else setText(String(value));
      }}
      onInput={(e) => {
        const v = (e.target as HTMLInputElement).value;
        setText(v);
        const trimmed = v.trim();
        if (trimmed === "") return;
        const n = Number(trimmed);
        if (Number.isFinite(n)) onChange(n);
      }} />
  );
}

/** One side of an always-approve rule: typed freely, checked and tidied (a pasted link becomes owner/repo) when the
 *  field is left. Empty means "any". */
function RuleField({ value, kind, placeholder, suggest, onChange }: {
  value: string; kind: "repo" | "login"; placeholder: string; suggest: string[]; onChange: (v: string) => void;
}) {
  const { draft } = useStore();
  const [text, setText] = useState(value);
  const [bad, setBad] = useState(false);
  const [focus, setFocus] = useState(false);
  const [hi, setHi] = useState(-1);
  useEffect(() => { setText(value); setBad(false); }, [value]);
  // the app's own suggestion menu, like TagInput's: the system <datalist> popup cannot be styled in the web view
  const q = text.trim().toLowerCase();
  const options = focus ? suggest.filter((x) => x.toLowerCase() !== q && (!q || x.toLowerCase().includes(q))).slice(0, 6) : [];
  const commit = (raw0 = text) => {
    const raw = raw0.trim();
    setHi(-1);
    if (!raw) { setBad(false); onChange(""); return; }
    const c = kind === "repo" ? cleanRepo(raw, draft.forges) : cleanLogin(raw);
    setBad(!c);
    if (c) { setText(c); onChange(c); }
  };
  const key = (e: KeyboardEvent) => {
    if (e.key === "ArrowDown" && options.length) { e.preventDefault(); setHi((i) => Math.min(i + 1, options.length - 1)); }
    else if (e.key === "ArrowUp" && options.length) { e.preventDefault(); setHi((i) => Math.max(i - 1, -1)); }
    else if (e.key === "Escape") { setHi(-1); setFocus(false); }
    else if (e.key === "Enter") { e.preventDefault(); const o = hi >= 0 ? options[hi] : undefined; if (o) setText(o); commit(o ?? text); }
  };
  return (
    <div class="tags-wrap">
      <input class={`input mono${bad ? " invalid" : ""}`} value={text} placeholder={placeholder} spellcheck={false}
        title={bad ? t(kind === "repo" ? "tag.bad_repo" : "tag.bad_login", { x: text }) : undefined}
        onInput={(e) => { setText((e.target as HTMLInputElement).value); setBad(false); setHi(-1); setFocus(true); }}
        onFocus={() => setFocus(true)} onBlur={() => { setFocus(false); commit(); }} onKeyDown={key} />
      {options.length > 0 && (
        <ul class="select-menu tags-menu" role="listbox">
          {options.map((o, i) => (
            <li key={o} role="option" aria-selected={false} class={i === hi ? "hi" : ""} onMouseEnter={() => setHi(i)}
              onMouseDown={(e) => { e.preventDefault(); setText(o); setFocus(false); commit(o); }}><span class="mono ellipsis">{o}</span></li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** Always-approve rules: a repository and an author on one line, both must match; an empty side means any. */
function AlwaysRules({ repoHints, loginHints }: { repoHints: string[]; loginHints: string[] }) {
  const { draft, edit } = useStore();
  const rules = draft.approve.always ?? [];
  const rowKeys = useRowKeys(rules.length);
  const set = (i: number, k: "repo" | "author", v: string) => edit((c) => { c.approve.always![i][k] = v; });
  return (
    <div class="always">
      {rules.length > 0 && (
        <div class="always-row head muted small"><span>{t("set.always.repo")}</span><span /><span>{t("set.always.author")}</span><span /></div>
      )}
      {rules.map((r, i) => (
        <div key={rowKeys.keys[i]} class="always-row">
          <RuleField kind="repo" value={r.repo} placeholder={t("set.always.any_repo")} suggest={repoHints} onChange={(v) => set(i, "repo", v)} />
          <span class="muted small">{t("set.always.and")}</span>
          <RuleField kind="login" value={r.author} placeholder={t("set.always.any_author")} suggest={loginHints} onChange={(v) => set(i, "author", v)} />
          <button class="icon-btn" aria-label={t("btn.remove")} onClick={() => { rowKeys.remove(i); edit((c) => { c.approve.always!.splice(i, 1); }); }}><Icon name="trash" /></button>
        </div>
      ))}
      {rules.length === 0 && <p class="muted small">{t("set.always.none")}</p>}
      <Button small icon="plus" onClick={() => edit((c) => { (c.approve.always ??= []).push({ repo: "", author: "" }); })}>{t("set.always.add")}</Button>
    </div>
  );
}

/** The update check: where it stands, a button to check now, and to install when there is something newer. */
function UpdateRow() {
  const { toast } = useStore();
  const [u, setU] = useUpdate();
  const [busy, setBusy] = useState(false);
  const help = !u ? "" : u.available ? t("up.available", { v: u.available })
    : u.error ? t("up.failed") : u.checked_at ? t("up.latest", { t: ago(u.checked_at) }) : t("up.not_checked");
  const check = async () => {
    setBusy(true);
    try { const s = await api.checkUpdate(); setU(s); if (s.error) toast(t("up.failed"), "bad"); }
    finally { setBusy(false); }
  };
  const install = async () => {
    setBusy(true);
    try { await api.installUpdate(); } catch (e) { toast(String(e), "bad"); } finally { setBusy(false); }
  };
  return (
    <Row label={t("up.title")} help={help}>
      {u?.available
        ? <Button kind="primary" icon="download" busy={busy || u.installing} onClick={install}>{t("up.install")}</Button>
        : <Button icon="refresh" busy={busy} onClick={check}>{t("up.check")}</Button>}
    </Row>
  );
}

export function SettingsPage() {
  const { draft, edit, ov, loaded, refresh, toast } = useStore();
  const [theme, setThemeState] = useState<Theme>(getTheme());
  // one group at a time: the page stays short and each group is one click away
  const [tab, setTab] = useState("general");
  // names Nod has seen in its reviews, offered while typing
  const seenRepos = [...new Set(ov.rows.map((r) => r.key.split("#")[0]))];
  const policy = draft.review.orchestration;
  const { mode, followup, callers } = reviewChoices(draft.review);
  const saved = reviewChoices(loaded.config.review);
  const modes: [string, string][] = [["single", t("set.single")], ["smart", t("set.smart")], ["multi", t("set.multi")]];
  const followups: [string, string][] = [["off", t("set.check_off")], ["same_targeted", t("set.same_model")], ["other_targeted", t("set.other_model")], ["dual_full", t("set.dual_full")]];
  const callerOptions: [string, string][] = [["off", t("set.check_off")], ["observe", t("set.observe")], ["on", t("set.preload")], ["required", t("set.required")]];
  const change = (label: string, options: [string, string][], before: string, after: string) => {
    const name = (value: string) => options.find(([v]) => v === value)?.[1] ?? value;
    return before === after ? null : `${label} · ${name(before)} → ${name(after)}`;
  };
  const changes = [change(t("set.default_mode"), modes, saved.mode, mode),
    change(t("set.targeted_recheck"), followups, saved.followup, followup),
    change(t("set.callers"), callerOptions, saved.callers, callers)].filter((x): x is string => x !== null);
  const rules: { repo: string; mode: string }[] = policy?.per_repo ?? [];
  const ruleKeys = useRowKeys(rules.length);
  const smart = mode === "smart" || rules.some((r) => r.mode === "smart");
  const team = smart || mode === "multi" || rules.some((r) => r.mode === "multi");
  const repoHints = [...new Set([...seenRepos.map((r) => `${r.split("/")[0]}/*`), ...seenRepos, "@me/*"])];
  const loginHints = [...new Set([...ov.rows.map((r) => r.author).filter(Boolean), "@me", "dependabot[bot]", "renovate[bot]"])];
  const num = (path: (c: typeof draft) => number, set: (c: typeof draft, v: number) => void) =>
    <NumberInput value={path(draft)} onChange={(v) => edit((c) => set(c, v))} />;
  return (
    <div class="page narrow tabbed">
      <div class="page-inner">
        <header class="page-head"><h1>{t("set.title")}</h1></header>
        <Tabs value={tab} onChange={setTab} options={[
          ["general", t("set.general")],
          ["review", t("set.review")], ["about", t("set.about")],
        ]} />
        {loaded.error && (
          <Note tone="bad"><b>{t("set.broken")}</b><br />{t("set.broken_hint")}
            <details><summary>{t("status.detail")}</summary><code class="small">{loaded.error}</code></details></Note>
        )}

        {tab === "general" && <Section title={t("set.general")}>
          <Card>
            <Row label={t("set.language")} tip={t("set.language_help")}>
              <Select value={draft.language} options={[["zh-CN", "简体中文"], ["en", "English"]]}
                onChange={(v) => { setLang(v); edit((c) => { c.language = v; }); }} />
            </Row>
            <Row label={t("set.theme")}>
              <Segmented value={theme} onChange={(v) => { setTheme(v as Theme); setThemeState(v as Theme); }}
                options={[["system", t("set.theme.system")], ["light", t("set.theme.light")], ["dark", t("set.theme.dark")]]} />
            </Row>
            <Row label={t("set.autostart")}>
              <Switch on={ov.autostart} label={t("set.autostart")} onChange={async (v) => {
                try { await api.autostart(v); } catch (e) { toast(String(e), "bad"); }
                await refresh();
              }} />
            </Row>
            <Row label={t("set.review_debug")} help={t("set.review_debug_help")}>
              <Button kind="ghost" small icon="file" onClick={async () => {
                try { await api.open("log"); } catch (e) { toast(String(e), "bad"); }
              }}>{t("set.show_log")}</Button>
              <Switch on={!!draft.review.debug} label={t("set.review_debug")}
                onChange={(v) => edit((c) => { c.review.debug = v; })} />
            </Row>
          </Card>
        </Section>}

        {tab === "review" && <>
          <StrategyPicker team={team} changes={changes} summary={[
            modes.find(([v]) => v === mode)?.[1] ?? mode,
            followup === "off" ? `${t("set.targeted_recheck")} ${t("set.check_off")}` : followups.find(([v]) => v === followup)?.[1] ?? followup,
            `${t("set.callers")} ${callerOptions.find(([v]) => v === callers)?.[1] ?? callers}`,
          ]} />
          <Card>
            <Row label={t("set.approve.on")} tip={t("set.approve.on_help")}>
              <Switch on={draft.approve.mode !== "never"} label={t("set.approve.on")}
                onChange={(v) => edit((c) => { c.approve.mode = v ? "auto" : "never"; })} />
            </Row>
            {draft.approve.mode === "never" && !!draft.approve.always?.length &&
              <Note tone="warn">{t("strategy.attention", { n: draft.approve.always.length })}</Note>}
            <Row label={t("set.progress_comment")} tip={t("set.progress_comment_help")}>
              <Switch on={!!draft.review.progress_comment} label={t("set.progress_comment")}
                onChange={(v) => edit((c) => { c.review.progress_comment = v; })} />
            </Row>
          </Card>
          <div class="review-groups">
            <ReviewGroup id="review-strategy" icon="rules" title={t("strategy.policy")}
                hint={t("strategy.rules", { n: rules.length })}>
              <Row label={t("set.default_mode")} tip={t("set.review_mode_help")}>
                <Select value={mode} options={modes} onChange={(v) => edit((c) => { (c.review.orchestration ??= {}).mode = v; })} />
              </Row>
              <Row label={t("set.mode_rules")} tip={t("set.mode_rules_help")} wide>
                <div class="always">
                  {rules.map((r, i) => <div key={ruleKeys.keys[i]} class="always-row">
                    <RuleField kind="repo" value={r.repo} placeholder="owner/repo" suggest={repoHints}
                      onChange={(v) => edit((c) => { c.review.orchestration.per_repo[i].repo = v; })} />
                    <span>→</span>
                    <Select value={r.mode} options={modes} onChange={(v) => edit((c) => { c.review.orchestration.per_repo[i].mode = v; })} />
                    <button class="icon-btn" aria-label={t("btn.remove")} onClick={() => { ruleKeys.remove(i); edit((c) => { c.review.orchestration.per_repo.splice(i, 1); }); }}><Icon name="trash" /></button>
                  </div>)}
                  <Button small icon="plus" onClick={() => edit((c) => { ((c.review.orchestration ??= {}).per_repo ??= []).push({ repo: "", mode }); })}>{t("set.mode_add")}</Button>
                </div>
              </Row>
              {smart && <>
                <Note>{t("set.smart_help")}</Note>
                {([["files", 20, t("set.smart_files")], ["changed_lines", 800, t("set.smart_lines")], ["modules", 3, t("set.smart_modules")]] as const).map(([key, initial, label]) =>
                  <Row key={key} label={label}>{num((c) => c.review.orchestration?.smart?.[key] ?? initial,
                    (c, v) => { ((c.review.orchestration ??= {}).smart ??= {})[key] = v; })}</Row>)}
              </>}
              <Row label={t("set.targeted_recheck")} tip={t("set.targeted_recheck_help")}>
                <Select value={followup} options={followups} onChange={(v) => edit((c) => setFollowup(c.review, v))} />
              </Row>
              {followup === "dual_full" && <Note>{t("set.dual_help")}</Note>}
              {followup !== "off" && followup !== "dual_full" && (
                <Row label={t("set.deletions")} tip={t("set.deletions_help")}>
                  <Switch on={!!policy?.deletion_checks} label={t("set.deletions")}
                    onChange={(v) => edit((c) => { (c.review.orchestration ??= {}).deletion_checks = v; })} />
                </Row>
              )}
              {followup !== "off" && followup !== "dual_full" && (
                <Row label={t("set.recheck_timeout")} help={t("set.recheck_timeout_help")}>
                  {num((c) => c.review.recheck_timeout_seconds, (c, v) => { c.review.recheck_timeout_seconds = v; })}
                </Row>
              )}
              <Row label={t("set.callers")} tip={t("set.callers_help")}>
                <Select value={callers} options={callerOptions}
                  onChange={(v) => edit((c) => { (c.review.orchestration ??= {}).callers = v; })} />
              </Row>
              {callers !== "off" && <Row label={t("set.context_lines")} tip={t("set.context_lines_help")}>
                {num((c) => c.review.orchestration?.context_lines ?? 20, (c, v) => { (c.review.orchestration ??= {}).context_lines = v; })}
              </Row>}
              {(team || callers === "required" || followup === "other_targeted" || followup === "dual_full") && <Note tone="warn">
                {t("set.required_notice", { n: draft.approve.always?.length ?? 0 })}
              </Note>}
            </ReviewGroup>
            <ReviewModels team={team} />
            <ReviewGroup icon="settings" title={t("strategy.runtime")}
                hint={t("strategy.budget", { m: draft.review.timeout_min, n: draft.review.max_requests || t("strategy.unlimited") })}>
              <Row label={t("set.timeout")} tip={t("set.timeout_help")}>{num((c) => c.review.timeout_min, (c, v) => { c.review.timeout_min = v; })}</Row>
              <Row label={t("set.max_requests")} tip={t("set.max_requests_help")}>{num((c) => c.review.max_requests ?? 0, (c, v) => { c.review.max_requests = v; })}</Row>
              {(team || followup === "dual_full" || draft.review.quality?.length > 0) && <>
                {([["max_children", 6, t("set.children")], ["parallel_per_pr", 3, t("set.parallel_pr")],
                  ["parallel_total", 4, t("set.parallel_total")], ["max_replans", 2, t("set.replans")]] as const).map(([key, initial, label]) =>
                  <Row key={key} label={label}>{num((c) => c.review.orchestration?.[key] ?? initial,
                    (c, v) => { (c.review.orchestration ??= {})[key] = v; })}</Row>)}
              </>}
              <Row label={t("set.attempts")}>{num((c) => c.review.max_attempts, (c, v) => { c.review.max_attempts = v; })}</Row>
              <Row label={t("set.concurrency")}>{num((c) => c.review.concurrency, (c, v) => { c.review.concurrency = v; })}</Row>
              <Row label={t("set.rereview")}>{num((c) => c.review.rereview_days, (c, v) => { c.review.rereview_days = v; })}</Row>
              <Row label={t("set.poll")}>{num((c) => c.daemon.poll_seconds, (c, v) => { c.daemon.poll_seconds = v; })}</Row>
              <Row label={t("set.refresh")}>{num((c) => c.daemon.refresh_seconds, (c, v) => { c.daemon.refresh_seconds = v; })}</Row>
            </ReviewGroup>
            <ReviewGroup icon="filter" title={t("set.scope")} hint={t("strategy.filters", { n: [
                draft.scope.repos, draft.scope.authors, draft.scope.exclude_repos, draft.scope.exclude_authors,
              ].reduce((n, list) => n + (list?.length ?? 0), 0) })}>
              <p class="muted small">{t("set.scope_help")}</p>
              <Lists verb="review" repoHints={repoHints} loginHints={loginHints} value={{
                repos: draft.scope.repos, authors: draft.scope.authors ?? [],
                exclude_repos: draft.scope.exclude_repos, exclude_authors: draft.scope.exclude_authors ?? [],
              }} onChange={(k, v) => edit((c) => { c.scope[k] = v; })} />
              <Row label={t("set.scope.team")} tip={t("set.scope.team_help")}>
                <Switch on={draft.scope.team_requests} label={t("set.scope.team")} onChange={(v) => edit((c) => { c.scope.team_requests = v; })} /></Row>
            </ReviewGroup>
            <ReviewGroup icon="list" title={t("strategy.quality")} hint={t("strategy.profiles", { n: draft.review.quality?.length ?? 0 })}>
              <ReviewQuality />
            </ReviewGroup>
            <ReviewGroup icon="shield" title={t("set.approve")} hint={t("strategy.exceptions", { n: draft.approve.always?.length ?? 0 })}>
              {draft.approve.mode !== "never" && <>
                <ApproveRules />
                <Lists verb="approve" repoHints={repoHints} loginHints={loginHints} value={draft.approve}
                  onChange={(k, v) => edit((c) => { c.approve[k] = v; })} />
                <Row label={t("set.ci_wait")}>{num((c) => c.review.ci_wait_max_min, (c, v) => { c.review.ci_wait_max_min = v; })}</Row>
                <Row label={t("set.ci_grace")} tip={t("set.ci_grace_help")}>{num((c) => c.review.ci_none_grace_min, (c, v) => { c.review.ci_none_grace_min = v; })}</Row>
              </>}
              <Section title={t("set.always")} tip={t("set.always_help")}>
                <Card>
                  {/* what "always" gives up, one per line, in the same shape as the approval rules above */}
                  <div class="approve-rules always-note">
                    <div class="approve-rules-title">{t("set.always.title")}</div>
                    <ul>{(["set.always.findings", "set.always.ci", "set.always.failed", "set.always.switch"] as const).map((k) =>
                      <li key={k}><Icon name="alert" size={13} />{t(k)}</li>)}
                      <li class="still"><Icon name="info" size={13} />{t("set.always.still")}</li></ul>
                  </div>
                  <AlwaysRules repoHints={repoHints} loginHints={loginHints} />
                </Card>
              </Section>
            </ReviewGroup>
            <ReviewGroup icon="file" title={t("set.comments")} hint={t("set.footer")}>
              <Row label={t("set.footer")}>
                <Switch on={draft.review.footer_enabled !== false} label={t("set.footer")}
                  onChange={(v) => edit((c) => { c.review.footer_enabled = v; })} />
              </Row>
              {draft.review.footer_enabled !== false && (
                <Row label={t("set.footer_text")} tip={t("set.footer_text_help")} wide>
                  <TextInput value={draft.review.footer ?? ""} placeholder={t("set.footer_default")}
                    onInput={(v) => edit((c) => { c.review.footer = v; })} />
                </Row>
              )}
            </ReviewGroup>
          </div>
        </>}

        {tab === "about" && <>
        <Section title={t("set.about")}>
          <Card>
            <div class="row about-brand-row">
              <div class="about-brand">
                <img src="./logo.svg" class="about-logo" alt="" />
                <div>
                  <div class="about-title"><span>Nod</span><Badge tone="cap">v{ov.version}</Badge></div>
                  <div class="muted small">{t("set.version", { v: ov.version })}</div>
                </div>
              </div>
              <Button kind="ghost" small icon="external" onClick={() => api.url("https://github.com/larrygogo/nod")}>GitHub</Button>
            </div>
            <UpdateRow />
          </Card>
        </Section>

        <Section title={t("set.files")}>
          <Card class="row-buttons">
            <ConfigFile />
            <Button icon="folder" onClick={() => api.open("data")}>{t("set.open_data")}</Button>
            <Button icon="file" onClick={() => api.open("log")}>{t("set.open_log")}</Button>
          </Card>
        </Section>
        </>}
      </div>
    </div>
  );
}

type ListKey = "repos" | "authors" | "exclude_repos" | "exclude_authors";

/** "a、b 等 3 个仓库" / "a, b and 1 more": a list short enough for one sentence. Chinese counts all of them, English
 *  the rest. */
function few(xs: string[], kind: "repo" | "login") {
  const head = xs.slice(0, 2).join(t("set.sum.sep"));
  return xs.length > 2 ? t(kind === "repo" ? "set.sum.more_repos" : "set.sum.more_authors", { x: head, n: xs.length, rest: xs.length - 2 }) : head;
}
/** No space between a Chinese word and the particle after it ("3 个仓库里"), one after a name ("my-org/* 里"). */
const tidy = (x: string) => x.replace(/([一-鿿]) (里|提)/g, "$1$2");

/** The four lists that narrow a rule (which PRs get reviewed, which get approved), read out as one sentence first:
 *  four empty fields say nothing until you work out that empty means "everything". Then the fields themselves, as a
 *  grid of repository/author by only/never, so the two that pair up sit side by side. */
function Lists({ verb, value, onChange, repoHints, loginHints }: {
  verb: "review" | "approve"; value: Record<ListKey, string[]>; onChange: (k: ListKey, v: string[]) => void;
  repoHints: string[]; loginHints: string[];
}) {
  const { repos, authors, exclude_repos: xr, exclude_authors: xa } = value;
  const what = [repos.length ? t("set.sum.in_only", { x: few(repos, "repo") }) : "", authors.length ? t("set.sum.by_only", { x: few(authors, "login") }) : ""]
    .filter(Boolean).join(t("set.sum.join"));
  const skip = [xr.length ? t("set.sum.in", { x: few(xr, "repo") }) : "", xa.length ? t("set.sum.by", { x: few(xa, "login") }) : ""]
    .filter(Boolean).join(t("set.sum.or"));
  const line = tidy(t(what ? `set.sum.${verb}` : `set.sum.${verb}_all`, { what, skip: skip ? t("set.sum.skip", { x: skip }) : "" }));
  const field = (k: ListKey, kind: "repo" | "login", placeholder: string) => (
    <TagInput kind={kind} suggest={kind === "repo" ? repoHints : loginHints} value={value[k]} placeholder={placeholder}
      onChange={(v) => onChange(k, v)} />
  );
  return (
    <div class="lists">
      {/* the sentence only once a list is filled in: four empty fields already read "any" from their placeholders */}
      {(what || skip) && <div class="title-line"><p class="lists-sum">{line}</p><InfoTip text={t("set.list_help")} /></div>}
      <div class="lists-grid">
        <span /><span class="muted small">{t("set.list.repo")}</span><span class="muted small">{t("set.list.author")}</span>
        <span class="lists-label">{t(`set.list.only_${verb}`)}</span>
        {field("repos", "repo", t("set.list.any_repo"))}{field("authors", "login", t("set.list.any_author"))}
        <span class="lists-label">{t(`set.list.never_${verb}`)}</span>
        {field("exclude_repos", "repo", t("set.list.none"))}{field("exclude_authors", "login", t("set.list.none"))}
      </div>
    </div>
  );
}

/** The fixed approval rules (review::decide in src-tauri/src/review.rs), one per line, so they can be counted at a glance. */
function ApproveRules() {
  const rules = ["set.rule.high", "set.rule.medium", "set.rule.engine", "set.rule.ci", "set.rule.own", "set.rule.lists"] as const;
  return (
    <div class="approve-rules">
      <div class="approve-rules-title">{t("set.rule.title")}</div>
      <ul>{rules.map((k) => <li key={k}><Icon name="check" size={13} />{t(k)}</li>)}</ul>
    </div>
  );
}
