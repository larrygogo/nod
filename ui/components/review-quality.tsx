import { Fragment } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { api } from "../api";
import { useStore } from "../store";
import { t, type Key } from "../i18n";
import { Button, Card, Disclosure, INPUT_CLASS, Note, Row, Section, Select, Switch, TextArea, TextInput, cx } from "../ui";
import { LessonList } from "./finding-feedback";

const packs: Record<string, Key> = {
  sql: "qa.sql", concurrency: "qa.concurrency", payments: "qa.payments",
  contract: "qa.contract", reliability: "qa.reliability", frontend: "qa.frontend",
};
type Clause = { id: string; source: string; version: string; text: string; pr: number };
type Rule = { id: string; version: string; mode: string; instruction: string; max_severity: string;
  added: string[]; removed: string[]; suffixes: string[] };
type Profile = { account: string; repo: string; spec: string; standards: string;
  requirements: Clause[]; guidelines: Clause[]; packs: Record<string, string>; rules: Rule[]; use_lessons: boolean; feishu_feedback: boolean };
const blank = (account: string): Profile => ({
  account, repo: "", spec: "off", standards: "off", requirements: [], guidelines: [], packs: {}, rules: [], use_lessons: false, feishu_feedback: false,
});

const modes: Record<string, Key> = {
  off: "set.check_off", observe: "set.observe", on: "qa.formal", required: "set.required",
};

function useRowKeys(count: number) {
  const next = useRef(1);
  const keys = useRef<number[]>([]);
  while (keys.current.length < count) keys.current.push(next.current++);
  if (keys.current.length > count) keys.current.length = count;
  return { keys: keys.current, remove: (i: number) => keys.current.splice(i, 1) };
}

function CommaListInput({ value, ariaLabel, placeholder, onChange }: {
  value: string[]; ariaLabel: string; placeholder: string; onChange: (v: string[]) => void;
}) {
  const [text, setText] = useState(value.join(", "));
  const [focused, setFocused] = useState(false);
  useEffect(() => {
    if (!focused) setText(value.join(", "));
  }, [value, focused]);
  return <input class={cx(INPUT_CLASS, "flex-[1_1_90px] min-w-0")} type="text" spellcheck={false} value={text} aria-label={ariaLabel} placeholder={placeholder}
    onFocus={() => setFocused(true)}
    onBlur={() => { setFocused(false); setText(value.join(", ")); }}
    onInput={(e) => {
      const v = (e.currentTarget as HTMLInputElement).value;
      setText(v);
      onChange(v.split(",").map((s) => s.trim()).filter(Boolean));
    }} />;
}

function Mode({ value, onChange }: {value: string; onChange: (v: string) => void}) {
  return <Select value={value} onChange={onChange} options={Object.entries(modes).map(([mode, label]) => [mode, t(label)])} />;
}

function RulePreview({ profile }: { profile: Profile }) {
  const [path, setPath] = useState("src/orders.py");
  const [sample, setSample] = useState("-orders.limit(50)\n+orders.all()");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ input: string; hits: [string, string, string][] | null }>();
  const draft = { packs: profile.packs, rules: profile.rules };
  const input = JSON.stringify([draft, path, sample]);
  const run = async () => {
    setBusy(true);
    try {
      setResult({ input, hits: await api.previewReviewRules(draft, path, sample) });
    } catch {
      setResult({ input, hits: null });
    } finally { setBusy(false); }
  };
  return <Disclosure class="py-[10px] wrap-anywhere" summaryClass="font-medium" summary={t("qa.preview")}>
    <div class="grid gap-2 p-[10px] bg-surface-2 rounded-sm mt-2">
      <Note>{t("qa.preview_help")}</Note>
      <label class="grid gap-1 min-w-0">{t("qa.preview_path")}
        <TextInput value={path} onInput={setPath} aria-label={t("qa.preview_path")} />
      </label>
      <label class="grid gap-1 min-w-0">{t("qa.preview_lines")}
        <TextArea rows={4} mono value={sample} aria-label={t("qa.preview_lines")} onInput={setSample} />
      </label>
      <div><Button small busy={busy} onClick={run}>{t("qa.preview_run")}</Button></div>
      <div class="text-[12px]" aria-live="polite">
        {result?.input === input && !busy && (!result.hits ? t("qa.preview_invalid") :
          result.hits.length === 0 ? t("qa.preview_empty") :
          result.hits.map(([name, mode, at]) => <div key={`${name}|${mode}|${at}`}>{packs[name] ? t(packs[name]) : name} · {t(modes[mode])} · <bdi class="font-mono text-[12px]">{at}</bdi></div>))}
      </div>
    </div>
  </Disclosure>;
}

function Clauses({ items, update }: { items: Clause[]; update: (f: (items: Clause[]) => void) => void }) {
  const rowKeys = useRowKeys(items.length);
  return <>
    {items.map((clause, index) => {
      const patch = (p: Partial<Clause>) => update((xs) => Object.assign(xs[index], p));
      return <div key={rowKeys.keys[index]} class="grid gap-2 p-[10px] bg-surface-2 rounded-sm mb-2">
        <div class="flex gap-2 items-center flex-wrap [&_[data-ui-input]]:flex-[1_1_90px] [&_[data-ui-input]]:min-w-0">
          <TextInput value={clause.id} aria-label={t("qa.id")} placeholder={t("qa.id")} onInput={(id) => patch({id})} />
          <TextInput value={clause.version} aria-label={t("qa.version")} placeholder={t("qa.version")} onInput={(version) => patch({version})} />
          <TextInput value={clause.pr || ""} aria-label={t("qa.pr")} type="number" placeholder={t("qa.pr")} onInput={(pr) => patch({pr:Number(pr)})} />
          <Button small kind="quiet" onClick={() => { rowKeys.remove(index); update((xs) => xs.splice(index, 1)); }}>{t("btn.remove")}</Button>
        </div>
        <TextInput value={clause.source} aria-label={t("qa.source")} placeholder={t("qa.source")} onInput={(source) => patch({source})} />
        <TextArea rows={3} value={clause.text} placeholder={t("qa.text")} aria-label={t("qa.text")}
          onInput={(text) => patch({text})} />
      </div>;
    })}
    <Button small icon="plus" onClick={() => update((xs) => xs.push({id:"", version:"1", pr:0, source:"", text:""}))}>{t("qa.add_clause")}</Button>
  </>;
}

function CustomRules({ items, update }: { items: Rule[]; update: (f: (rules: Rule[]) => void) => void }) {
  const rowKeys = useRowKeys(items.length);
  return <>
    {items.map((rule, index) => {
      const patch = (p: Partial<Rule>) => update((xs) => Object.assign(xs[index], p));
      return <div key={rowKeys.keys[index]} class="grid gap-2 p-[10px] bg-surface-2 rounded-sm mb-2">
        <div class="flex gap-2 items-center flex-wrap [&_[data-ui-input]]:flex-[1_1_90px] [&_[data-ui-input]]:min-w-0">
          <TextInput value={rule.id} aria-label={t("qa.id")} placeholder={t("qa.id")} onInput={(id) => patch({id})} />
          <TextInput value={rule.version} aria-label={t("qa.version")} placeholder={t("qa.version")} onInput={(version) => patch({version})} />
          <Button small kind="quiet" onClick={() => { rowKeys.remove(index); update((xs) => xs.splice(index, 1)); }}>{t("btn.remove")}</Button>
        </div>
        <div class="flex gap-2 items-center flex-wrap">
          <Mode value={rule.mode} onChange={(mode) => patch({mode})} />
          <span class="text-[12px] text-text-2">{t("qa.cap")}</span>
          <Select value={rule.max_severity} onChange={(max_severity) => patch({max_severity})}
            options={["high","medium","low","nit"].map((s) => [s,t(("sev." + s) as Key)])} />
        </div>
        {(["added","removed","suffixes"] as const).map((key) =>
          <CommaListInput key={key} value={rule[key]} ariaLabel={t(`qa.${key}`)} placeholder={t(`qa.${key}`)}
            onChange={(list) => patch({ [key]: list })} />)}
        <TextArea rows={3} value={rule.instruction} placeholder={t("qa.instruction")} aria-label={t("qa.instruction")}
          onInput={(instruction) => patch({instruction})} />
      </div>;
    })}
    <Button small icon="plus" onClick={() => update((xs) => xs.push({id:"", version:"1", mode:"observe", instruction:"",
      max_severity:"low", added:[], removed:[], suffixes:[]}))}>{t("qa.add_rule")}</Button>
  </>;
}

export function ReviewQuality() {
  const { draft, edit, ov } = useStore();
  const enabledForges = draft.forges?.filter((x) => x.enabled) ?? [];
  const accounts = enabledForges.length ? enabledForges.map((x) => x.id) : draft.forges?.length ? [] : ["github"];
  const profiles: Profile[] = draft.review.quality ?? [];
  const profileKeys = useRowKeys(profiles.length);
  const update = (i: number, mutate: (p: Profile) => void) => edit((c) => mutate(c.review.quality[i]));
  return <Section title={t("qa.task")} help={t("qa.help")}
    action={<Button icon="plus" small onClick={() => edit((c) => { (c.review.quality ??= []).push(blank(accounts[0] ?? "github")); })}>{t("qa.add")}</Button>}>
    {profiles.length > 0 && <Card padding="none" class="shadow-none! border-0!">
      <Note>{t("qa.notice")}</Note>
      {profiles.map((p, i) => {
        const change = (mutate: (q: Profile) => void) => update(i, mutate);
        const repos = [...new Set(ov.rows.filter((r) => r.account === p.account).map((r) => r.key.split("#")[0]))];
        return <Disclosure
          key={profileKeys.keys[i]}
          open
          class="px-4 py-3 border-t border-border first:border-t-0"
          summaryClass="font-medium wrap-anywhere group-open:mb-3"
          summary={`${p.account} · ${p.repo || t("qa.repo")}`}
        >
          <div class="flex gap-2 items-center flex-wrap [&_[data-ui-input]]:flex-[1_1_160px] [&_[data-ui-input]]:min-w-0">
            <Select value={p.account} options={accounts.map((a) => [a,a])} onChange={(v) => change((q) => { q.account=v; })} />
            <TextInput mono value={p.repo} list={`repos-${i}`} placeholder="owner/repo" aria-label={t("qa.repo")}
              onInput={(v) => change((q) => { q.repo = v.trim(); })} />
            <datalist id={`repos-${i}`}>{repos.map((r) => <option key={r} value={r} />)}</datalist>
            <Button small kind="quiet" onClick={() => { profileKeys.remove(i); edit((c) => { c.review.quality.splice(i, 1); }); }}>{t("btn.remove")}</Button>
          </div>
          {([["spec","requirements"],["standards","guidelines"]] as const).map(([key,list]) => <Fragment key={key}>
            <Row label={t(`qa.${key}`)} tip={t("qa.clause_help")}>
              <Mode value={p[key]} onChange={(v) => change((q) => { q[key]=v; })} />
            </Row>
            {(p[key] !== "off" || p[list].length > 0) && <Clauses items={p[list]} update={(f) => change((q) => f(q[list]))} />}
          </Fragment>)}
          {Object.entries(packs).map(([name,key]) => <Row key={name} label={t(key)} help={`Nod · ${name} 1.0.0`}>
            <Mode value={p.packs[name] ?? "off"} onChange={(v) => change((q) => { q.packs[name]=v; })} />
          </Row>)}
          <Row label={t("qa.custom")} help={t("qa.custom_help")} wide>
            <CustomRules items={p.rules} update={(f) => change((q) => f(q.rules))} />
          </Row>
          <RulePreview key={"preview/" + p.account + "/" + p.repo} profile={p} />
          <Row label={t("fb.card")} help={t("fb.card_help")}>
            <Switch label={t("fb.card")} on={p.feishu_feedback} onChange={(v) => change((q) => { q.feishu_feedback=v; })} />
          </Row>
          <Row label={t("fb.use")} help={t("fb.help")}>
            <Switch label={t("fb.use")} on={p.use_lessons} onChange={(v) => change((q) => { q.use_lessons=v; })} />
          </Row>
          <LessonList key={p.account + "/" + p.repo} account={p.account} repo={p.repo} />
        </Disclosure>;
      })}
    </Card>}
  </Section>;
}
