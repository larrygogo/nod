// Plugins: list of code-host accounts, review engines, notification channels, and third-party plugins on the left,
// selected configuration pane on the right. Every form is built from the plugin catalog schema.
import { Fragment, type JSX } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { accounts, activeChannels, api, apiNamePath, enabledEngines, engineOn, getPath, hasAvatar, poolOf, setEngineOn, setPath, type Account, type ApiEndpoint, type ApiModel, type Avatar, type Check, type Config, type FeishuWho, type Field as PluginField, type Plugin } from "../api";
import { healthOf, recordHealth, usePluginHealth } from "../health";
import { useStore } from "../store";
import { Checks } from "../components/checks-list";
import { ChoiceCard } from "../components/choice-card";
import { MODEL_FIELDS, ModelPicker } from "../components/engine-choice";
import { ModelPool, ModelTest, WeightInput, chanceOf, savePool } from "../components/model-pool";
import { AvatarEditor } from "../components/avatar-editor";
import { GithubSignIn } from "../components/github-signin";
import { Icon, Tile } from "../icons";
import { t } from "../i18n";
import { ApiParameters } from "./api-parameters";
import { allowNativeKey, nativeGeminiBase, nativeKeySelected } from "../gemini-native";
import {
  Badge, Button, CARD_CLASS, Disclosure, Empty, Field, IconButton, InfoTip, LinkButton,
  Note, SecretInput, Select, StatusDot, Switch, TextInput, cx, errText, isAddress,
} from "../ui";

// ------------------------------------------------------------------ shared pieces

function FieldInput({ f, value, onChange, secretName }: {
  f: PluginField; value: unknown; onChange: (v: unknown) => void; secretName?: string;
}) {
  const { loaded, draft, cleared, setCleared } = useStore();
  if (f.kind === "bool") return <Switch on={!!value} onChange={onChange} label={f.label} />;
  if (f.kind === "select") return <Select value={String(value ?? "")} options={f.options} onChange={onChange} />;
  const state = f.secret && secretName ? secretState(loaded, draft, cleared, secretName) : "none";
  const saved = state === "saved" || state === "clearing";
  const clearing = state === "clearing";
  const placeholder = clearing ? t("pl.will_clear") : saved ? t("pl.saved_secret") : state === "moved" ? t("pl.secret_moved") : f.placeholder;
  const typed = (v: string) => { if (clearing) setCleared(secretName!, false); onChange(f.kind === "number" ? Number(v) : v); };
  const input = f.kind === "password"
    ? <SecretInput value={String(value ?? "")} placeholder={placeholder} onInput={typed} address={isAddress(f)} />
    : <TextInput type={f.kind === "number" ? "number" : "text"} mono={f.kind !== "number"}
      value={(value as string | number) ?? ""} placeholder={placeholder} onInput={typed} />;
  if (!saved) return input;
  return (
    <div class="flex gap-2 items-center [&_[data-ui-input]]:flex-1">
      {input}
      <LinkButton small onClick={() => setCleared(secretName!, !clearing)}>{clearing ? t("pl.keep_secret") : t("pl.clear_secret")}</LinkButton>
    </div>
  );
}

function Fields({ fields, get, set, secretName, fold, custom }: {
  fields: PluginField[]; get: (k: string) => unknown; set: (k: string, v: unknown) => void; secretName: (k: string) => string;
  fold?: { label: string; open: boolean };
  custom?: (f: PluginField) => JSX.Element | undefined;
}) {
  const [openAtFirst] = useState(() => !!fold?.open);
  if (!fields.length) return null;
  const list = (fs: PluginField[]) => (
    <div class="grid grid-cols-[repeat(auto-fill,minmax(240px,1fr))] gap-x-4 gap-y-[14px]">
      {fs.map((f) => custom?.(f) ?? (f.kind === "bool" ? (
        <div key={f.key} class="col-span-full flex items-center justify-between gap-4 py-[6px]">
          <div class="flex flex-col gap-[2px] min-w-0">
            <span class="text-text text-[13px] font-medium flex items-center">{f.label}{f.help && <InfoTip text={f.help} />}</span>
          </div>
          <FieldInput f={f} value={get(f.key)} onChange={(v) => set(f.key, v)} secretName={secretName(f.key)} />
        </div>
      ) : (
        <Field key={f.key} label={f.label} tip={f.help} class="grid! row-span-3 grid-rows-subgrid gap-y-[5px]! content-start">
          <FieldInput f={f} value={get(f.key)} onChange={(v) => set(f.key, v)} secretName={secretName(f.key)} />
        </Field>
      )))}
    </div>
  );
  if (!fold) return list(fields);
  const need = fields.filter((f) => !f.optional);
  const opt = fields.filter((f) => f.optional);
  return (
    <>
      {need.length > 0 && list(need)}
      {opt.length > 0 && (
        <Disclosure
          open={openAtFirst}
          class={need.length > 0 ? "mt-3" : "mt-0"}
          summaryClass="inline-flex items-center gap-[6px] text-text-2 text-[12.5px] hover:text-text"
          summary={
            <>
              <Icon name="chevron" size={12} class="text-text-3 transition-transform duration-150 ease-ui group-open:rotate-90" />
              {fold.label}
            </>
          }
        >
          <div class="mt-[10px]">{list(opt)}</div>
        </Disclosure>
      )}
    </>
  );
}

const PANE_CARD = cx(CARD_CLASS, "flex flex-col gap-3 px-[18px] py-4");

function Pane({ p, sub, status, control, children, onCheck, testLabel, extra, account, accountTitle, health, namesUser, onAvatar }: {
  p: Plugin;
  onAvatar?: () => void; sub?: string; status?: preact.ComponentChildren; control?: preact.ComponentChildren; children?: preact.ComponentChildren; account?: preact.ComponentChildren; accountTitle?: string;
  onCheck?: () => Promise<Check[] | string>; testLabel?: string; extra?: preact.ComponentChildren;
  health?: Check[];
  namesUser?: boolean;
}) {
  const [ran, setResult] = useState<Check[] | string | null>(null);
  const result = ran ?? health ?? null;
  const trouble = Array.isArray(result) && healthOf(result) !== null;
  const [err, setErr] = useState<string | null>(null);
  return (
    <article class="flex flex-col gap-[14px] max-w-[740px]">
      <div class="flex flex-col gap-[10px] pb-1">
        <header class="flex gap-[14px] items-center">
          {onAvatar
            ? <button type="button" aria-label={t("av.edit")} title={t("av.edit")} onClick={() => onAvatar()}
                class="relative p-0 border-0 bg-transparent cursor-pointer rounded-lg shrink-0 group">
                <Tile icon={p.icon} size={40} />
                <span class="absolute right-[-5px] bottom-[-5px] w-5 h-5 rounded-full grid place-items-center bg-surface text-text-2 shadow-[0_0_0_1px_var(--border),0_1px_3px_rgb(0_0_0/0.2)] group-hover:text-text group-focus-visible:text-text">
                  <Icon name="camera" size={12} />
                </span>
              </button>
            : <Tile icon={p.icon} size={40} />}
          <div class="flex-1 min-w-0">
            <h2 class="text-[18px] flex gap-2 items-center tracking-[-0.02em] text-balance wrap-anywhere">
              {p.name} {!p.builtin && <Badge tone="info">{t("pl.third")}</Badge>}
            </h2>
            {status && <div class="mt-[2px] [&_span]:text-[12px]">{status}</div>}
            {sub && <div class="text-text-2 text-[12px]">{sub}</div>}
          </div>
          {control && <div class="flex items-center gap-2">{control}</div>}
        </header>
        <p class="m-0 text-text-2 leading-[1.6] text-pretty">{p.description}</p>
        {p.badges.length > 0 && <div class="flex gap-[6px] flex-wrap">{p.badges.map((b) => <Badge key={b.text} tone={b.tone === "warn" ? "warn" : "cap"}>{b.text}</Badge>)}</div>}
      </div>
      {trouble && <section class={cx(PANE_CARD, "border-bad/26")}><Checks checks={result as Check[]} /></section>}
      {account && <section class={PANE_CARD}><h3 class="m-0 text-[13px] text-text">{accountTitle ?? t("gh.account")}</h3>{account}</section>}
      <section class={cx(PANE_CARD, "[&>button]:self-start")}>
        {children || <p class="text-text-2">{t("pl.no_settings")}</p>}
      </section>
      {(onCheck || p.help_url) && (
        <section class={PANE_CARD}>
          <div class="flex gap-2 flex-wrap items-center">
            {onCheck && <Button icon="check" onClick={async () => {
              setErr(null); setResult(null);
              try { setResult(await onCheck()); } catch (e) { setErr(errText(e)); }
            }}>{testLabel ?? t("pl.self_test")}</Button>}
            {p.help_url && <Button kind="quiet" icon="external" onClick={() => api.url(p.help_url)}>{t("btn.docs")}</Button>}
          </div>
          {err && <Note tone="bad">{err}</Note>}
          {typeof result === "string" && <Note tone="good">{t("btn.sent")}</Note>}
          {Array.isArray(result) && !trouble && (ran !== null || !namesUser) && <Checks checks={result} />}
        </section>
      )}
      {extra}
    </article>
  );
}

function Item({ icon, name, sub, state, selected, onClick }: {
  icon: string; name: string; sub?: preact.ComponentChildren; state?: preact.ComponentChildren; selected: boolean; onClick: () => void;
}) {
  return (
    <button
      type="button"
      aria-current={selected}
      onClick={onClick}
      class={cx(
        "relative flex items-center gap-[10px] w-full min-h-[38px] px-[10px] py-[6px] border rounded-[8px] text-text font-sans text-left cursor-pointer press-row",
        selected
          ? "bg-selected-bg border-border-strong shadow-xs after:content-[''] after:absolute after:left-[-1px] after:top-2 after:bottom-2 after:w-[3px] after:rounded-r-[3px] after:bg-accent"
          : "bg-transparent border-transparent hover:bg-surface-2",
      )}
    >
      <Tile icon={icon} size={24} class="rounded-[6px]" />
      <span class="flex-1 min-w-0">
        <span class="block font-medium text-[13px] overflow-hidden text-ellipsis whitespace-nowrap">{name}</span>
        {sub && <span class="block text-text-3 text-[11.5px] overflow-hidden text-ellipsis whitespace-nowrap empty:hidden">{sub}</span>}
      </span>
      {state}
    </button>
  );
}

const On = ({ on }: { on: boolean }) => (
  <span
    role="img"
    aria-label={on ? t("pl.enabled") : t("pl.disabled")}
    title={on ? t("pl.enabled") : t("pl.disabled")}
    class={cx("shrink-0 w-[7px] h-[7px] rounded-full p-0", on && "bg-good-fill shadow-[0_0_0_3px_var(--good-bg)]")}
  />
);

function missingFields(p: Plugin, get: (k: string) => unknown, secretName: (k: string) => string, kept: (name: string) => boolean): PluginField[] {
  return p.fields.filter((f) => {
    if (f.optional || f.kind === "bool" || f.kind === "select") return false;
    const v = get(f.key);
    if (v != null && String(v).trim() !== "") return false;
    const sn = secretName(f.key);
    return !(f.secret && sn && kept(sn));
  });
}

function SetupState({ missing, health }: { missing: PluginField[]; health: "bad" | "warn" | null }) {
  if (health) return <span class={cx("text-[11.5px]", health === "bad" ? "text-bad" : "text-warn")}>{t(health === "bad" ? "pl.broken" : "pl.attention")}</span>;
  return missing.length
    ? <span class="text-[11.5px] text-warn" title={t("pl.missing", { f: missing.map((f) => f.label).join(t("ov.broken_join")) })}>{t("pl.unset")}</span>
    : null;
}

function newApiId(c: Config): string {
  const taken = new Set(((c.review.apis ?? []) as ApiEndpoint[]).map((a) => a.id));
  let n = 2;
  while (taken.has(`api${n}`)) n++;
  return `api${n}`;
}

function Group({ title, help, action, children }: {
  title: string; help?: string; action?: preact.ComponentChildren; children: preact.ComponentChildren;
}) {
  return (
    <section class="flex flex-col gap-[2px]">
      {(title || action) && (
        <header title={help} class="flex items-center justify-between h-[26px] pl-[10px] pr-1 text-text-3 text-[11px] font-semibold tracking-[0.04em] uppercase">
          <span>{title}</span>
          {action}
        </header>
      )}
      {children}
    </section>
  );
}

const pluginSecretName = (k: string) => (k.startsWith("plugins.") ? "plugin." + k.slice("plugins.".length) : k);

function secretTarget(c: Config, name: string): string {
  const trim = (u?: string) => (u ?? "").replace(/\/+$/, "");
  if (name === "review.api.key") return trim(c.review.api?.base_url);
  const ep = name.match(/^review\.apis\.(.+)\.key$/);
  if (ep) return trim(((c.review.apis ?? []) as ApiEndpoint[]).find((a) => a.id === ep[1])?.base_url);
  if (name === "notify.webhook.secret") return c.notify.webhook?.url ?? "";
  if (name === "notify.feishu.app_secret") return `${c.notify.feishu?.app_id ?? ""}|${c.notify.feishu?.domain ?? ""}`;
  if (name === "notify.dingtalk.secret") return c.notify.dingtalk?.url ?? "";
  const forge = name.match(/^forge\.([^.]+)\./);
  if (forge) {
    const a = accounts(c).find((x) => x.id === forge[1]);
    return a ? `${a.kind}|${trim(a.url)}` : "";
  }
  return "";
}

function secretState(loaded: { config: Config; secrets: Record<string, boolean> }, draft: Config, cleared: string[], name: string) {
  if (!loaded.secrets[name]) return "none";
  if (cleared.includes(name)) return "clearing";
  const before = secretTarget(loaded.config, name), after = secretTarget(draft, name);
  return after === before || nativeKeySelected(draft, name, before, after) ? "saved" : "moved";
}

function materialize(c: Config) {
  if (!c.forges || c.forges.length === 0) c.forges = accounts(c).map((a) => ({ ...a }));
}

function setChannels(c: Config, list: string[]) {
  c.notify.channels = list;
  c.notify.channel = "none";
}

const hostOf = (a: Account) => a.url || (["github", "gitlab", "gitee"].includes(a.kind) ? `${a.kind}.com` : "");

const GROUP_ADD_BTN = "w-[26px]! h-[26px]! border border-border rounded-sm bg-surface text-text-2 hover:border-accent hover:bg-accent-bg hover:text-accent-fg";

// ------------------------------------------------------------------ page

export function PluginsPage() {
  const { draft, edit, catalog, cleared, loaded } = useStore();
  const forgeKinds = catalog.filter((p) => p.kind === "forge");
  const engines = catalog.filter((p) => p.kind === "engine");
  const apis = (draft.review.apis ?? []) as ApiEndpoint[];
  const secretName = (k: string) => {
    const m = k.match(/^review\.apis\.(\d+)\.(.+)$/);
    return m ? `review.apis.${apis[Number(m[1])]?.id ?? m[1]}.${m[2]}` : pluginSecretName(k);
  };
  const getDraft = (k: string) => getPath(draft, k);
  const kept = (name: string) => secretState(loaded, draft, cleared, name) === "saved";
  const missingOf = (p: Plugin) => missingFields(p, getDraft, secretName, kept);
  const channels = catalog.filter((p) => p.kind === "notify");
  const third = catalog.filter((p) => !p.builtin);
  const list = accounts(draft);
  const on = activeChannels(draft);
  const rules = draft.review.per_repo ?? [];
  const [sel, setSel] = useState<string>(() => `forge:${list[0]?.id ?? ""}`);
  const [adding, setAdding] = useState(false);
  const [editingAvatar, setEditingAvatar] = useState<string | null>(null);
  const [showPane, setShowPane] = useState(false);
  const pick = (id: string) => { setAdding(false); setSel(id); setShowPane(true); };

  const { health } = usePluginHealth(loaded.config);
  const saved = !cleared.length && JSON.stringify(draft) === JSON.stringify(loaded.config);
  const selfTest = (k: string, run: () => Promise<Check[]>) => async () => {
    const r = await run();
    if (saved) recordHealth(loaded.config, k, r);
    return r;
  };
  const { review, go } = useStore();
  useEffect(() => {
    if (review?.startsWith("__plugin:")) { pick(review.slice(9)); go("plugins", null as unknown as string); }
  }, [review]);
  const flag = (k: string, normal?: preact.ComponentChildren) => {
    const h = healthOf(health[k]);
    return h ? (
      <span class={cx("shrink-0 text-[11.5px] font-medium whitespace-nowrap px-[7px] py-[2px] rounded-full leading-[1.25]", h === "bad" ? "bg-bad-bg text-bad" : "bg-warn-bg text-warn")}>
        {t(h === "bad" ? "pl.broken" : "pl.attention")}
      </span>
    ) : normal;
  };

  const current = sel.startsWith("forge:") && !list.some((a) => `forge:${a.id}` === sel) ? `forge:${list[0]?.id}` : sel;
  const name = (id: string) => catalog.find((p) => p.id === id)?.name ?? id;

  let pane: preact.ComponentChildren = null;
  const tokenIn = (a: Account) => !!a.token || kept(`forge.${a.id}.token`);
  if (adding) {
    pane = <AddAccount kinds={forgeKinds} taken={list.map((a) => a.id)} onDone={(id) => { setAdding(false); if (id) setSel(`forge:${id}`); }} />;
  } else if (current.startsWith("forge:")) {
    const i = list.findIndex((a) => `forge:${a.id}` === current);
    const a = list[i];
    const p = a && forgeKinds.find((k) => k.id === a.kind);
    pane = !a ? null : !p ? <Note tone="bad">{a.id}: {a.kind}</Note> : (
      <Pane key={`${a.id}|${a.kind}`} p={p} sub={`${a.id}${hostOf(a) ? " · " + hostOf(a) : ""}`}
        control={<Switch on={a.enabled} label={t("pl.enabled")} onChange={(v) => edit((c) => { materialize(c); c.forges![i].enabled = v; })} />}
        onCheck={selfTest(`forge:${a.id}`, () => api.checkPlugin(draft, "forge", a.id, cleared))} health={health[`forge:${a.id}`]}
        account={a.kind === "github" ? <GithubSignIn account={a} usingToken={tokenIn(a)} /> : undefined}
        namesUser={a.kind === "github" && !tokenIn(a)}
        extra={list.length > 1 && <div class="flex justify-start pt-[2px]"><Button kind="danger" icon="trash" onClick={() => edit((c) => { materialize(c); c.forges!.splice(i, 1); })}>{t("pl.remove_account")}</Button></div>}>
        {p.fields.length > 0 && <Fields fields={p.fields}
          get={(k) => getPath(a, k)}
          set={(k, v) => edit((c) => { materialize(c); setPath(c.forges![i], k, v); })}
          secretName={(k) => (k === "token" ? `forge.${a.id}.token` : k.startsWith("settings.") ? `forge.${a.id}.${k}` : "")}
          fold={a.kind === "github" ? { label: t("ob.gh_more"), open: !!a.url || !!getPath(a, "settings.client_id") || tokenIn(a) } : undefined} />}
      </Pane>
    );
  } else if (current.startsWith("engine:")) {
    const p = engines.find((e) => `engine:${e.id}` === current);
    const enabled = !!p && engineOn(draft, p.id);
    const isLast = enabled && enabledEngines(draft).length === 1;
    const apiIndex = p ? apis.findIndex((a) => `api:${a.id}` === p.id) : -1;
    const namePath = p ? apiNamePath(draft, p.id) : null;
    const baseName = catalog.find((x) => x.id === "api")?.name ?? "";
    const prefix = namePath?.replace(/\.name$/, "");
    pane = p && (
      <Pane key={p.id} p={p} onAvatar={prefix ? () => setEditingAvatar(p.id) : undefined}
        status={<SetupState missing={missingOf(p)} health={healthOf(health[`engine:${p.id}`])} />}
        control={<>
          <InfoTip text={t("pl.random_help")} />
          <span title={isLast ? t("pl.last_engine") : undefined}>
            <Switch on={enabled} label={t("pl.enabled")} disabled={isLast} onChange={(v) => edit((c) => setEngineOn(c, p.id, v))} />
          </span>
        </>}
        onCheck={selfTest(`engine:${p.id}`, () => api.checkPlugin(draft, "engine", p.id, cleared))} health={health[`engine:${p.id}`]}
        extra={apiIndex >= 0 && <div class="flex justify-start pt-[2px]"><Button kind="danger" icon="trash" disabled={isLast} title={isLast ? t("pl.last_engine") : undefined}
          onClick={() => { edit((c) => {
            c.review.apis.splice(apiIndex, 1);
            c.review.per_repo = (c.review.per_repo ?? []).filter((r) => r.engine !== p.id);
            if (Array.isArray(c.review.engines)) c.review.engines = c.review.engines.filter((e: string) => e !== p.id);
            if (c.review.pool && typeof c.review.pool === "object") delete c.review.pool[p.id];
            const preferred = c.review.orchestration?.preferred_models;
            if (preferred && typeof preferred === "object") {
              for (const [role, choice] of Object.entries(preferred)) {
                if ((choice as { engine?: string } | null)?.engine === p.id) delete preferred[role];
              }
              if (!Object.keys(preferred).length) delete c.review.orchestration.preferred_models;
            }
          }); setSel("engine:api"); }}>{t("pl.remove_engine")}</Button></div>}>
        {prefix ? <ApiForm key={p.id} p={p} engine={p.id} prefix={prefix} defaultName={p.id === "api" ? baseName : `${baseName} ${apiIndex + 2}`} secretName={secretName} />
          : p.fields.length > 0 && <Fields fields={p.fields} get={getDraft} set={(k, v) => edit((c) => setPath(c, k, v))} secretName={secretName}
            custom={(f) => MODEL_FIELDS[f.key] ? (
              <ModelPool key={f.key} engine={MODEL_FIELDS[f.key]} engineName={p.name} />) : undefined} />}
      </Pane>
    );
    if (p && prefix && editingAvatar === p.id) pane = <>{pane}
      <AvatarEditor name={p.name} value={getPath(draft, `${prefix}.avatar`) as Avatar | undefined}
        onClose={(a) => { setEditingAvatar(null); if (a !== undefined) edit((c) => setPath(c, `${prefix}.avatar`, a && hasAvatar(a) ? a : undefined)); }} /></>;
  } else if (current === "rules") {
    pane = <Rules engines={engines} />;
  } else if (current.startsWith("notify:")) {
    const p = channels.find((e) => `notify:${e.id}` === current);
    pane = p && (
      <Pane key={p.id} p={p} status={<SetupState missing={missingOf(p)} health={null} />}
        control={<Switch on={on.includes(p.id)} label={p.name} onChange={(v) => edit((c) => {
          const cur = activeChannels(c).filter((x) => x !== p.id);
          setChannels(c, v ? [...cur, p.id] : cur);
        })} />}
        testLabel={t("btn.test")}
        account={p.id === "feishu" ? <FeishuConnectApp fields={p.fields.filter((f) => APP_KEYS.includes(f.key))} /> : undefined} accountTitle={t("fs.app")}
        onCheck={() => api.testChannel(draft, p.id, cleared)}>
        {p.fields.length > 0 && <Fields fields={p.fields} get={(k) => getPath(draft, k)} set={(k, v) => edit((c) => setPath(c, k, v))} secretName={pluginSecretName}
          fold={p.id === "feishu" ? { label: t("pl.lark_more"), open: !!draft.notify.feishu?.domain && !/^(https?:\/\/)?open\.feishu\.cn\/?$/i.test(draft.notify.feishu.domain.trim()) } : undefined}
          custom={p.id === "feishu" ? (f) => f.key === "notify.feishu.recipient" ? <FeishuRecipient key={f.key} f={f} /> : APP_KEYS.includes(f.key) ? <></> : undefined : undefined} />}
      </Pane>
    );
  } else if (current === "third") {
    pane = <Third plugins={third} />;
  }

  const isSel = (id: string) => !adding && current === id;
  return (
    <div class="grid grid-cols-[280px_minmax(0,1fr)] max-[760px]:grid-cols-[minmax(0,1fr)] h-full min-h-0">
      <div class={cx("flex flex-col gap-2 min-h-0 bg-pane-list border-r border-border pt-3", showPane && "max-[760px]:hidden")}>
        <div class="overflow-y-auto min-h-0 flex flex-col gap-4 px-[10px] pt-1 pb-[84px] gutter-stable">
          <Group title={t("pl.forges")} action={<IconButton icon="plus" label={t("pl.add_account")} class={GROUP_ADD_BTN} onClick={() => { setAdding(true); setShowPane(true); }} />}>
            {list.map((a) => {
              const p = forgeKinds.find((k) => k.id === a.kind);
              return <Item key={`${a.id}|${a.kind}`} icon={p?.icon ?? "plugin"} name={p?.name ?? a.kind} sub={list.length > 1 ? `${a.id}${hostOf(a) ? " · " + hostOf(a) : ""}` : hostOf(a)}
                state={a.enabled ? flag(`forge:${a.id}`, <On on />) : <On on={false} />} selected={isSel(`forge:${a.id}`)} onClick={() => pick(`forge:${a.id}`)} />;
            })}
            {adding && (
              <div class="relative flex items-center gap-[10px] w-full min-h-[38px] px-[10px] py-[6px] border rounded-[8px] bg-selected-bg border-border-strong shadow-xs after:content-[''] after:absolute after:left-[-1px] after:top-2 after:bottom-2 after:w-[3px] after:rounded-r-[3px] after:bg-accent">
                <span class="inline-grid place-items-center w-6 h-6 rounded-[6px] bg-surface-2 text-text-2 border border-border shrink-0"><Icon name="plus" size={14} /></span>
                <span class="block font-medium text-[13px]">{t("pl.add_account")}</span>
              </div>
            )}
          </Group>
          <Group title={t("pl.engines")} action={<IconButton icon="plus" label={t("pl.add_api")} class={GROUP_ADD_BTN} onClick={() => {
            const id = newApiId(draft);
            edit((c) => {
              (c.review.apis ??= []).push({ id, name: "", protocol: "openai", base_url: "", model: "", key: "", params: "" });
              setEngineOn(c, `api:${id}`, true);
            });
            pick(`engine:api:${id}`);
          }} />}>
            {engines.map((p) => {
              const enabled = engineOn(draft, p.id);
              return <Item key={p.id} icon={p.icon} name={p.name}
                sub={<SetupState missing={missingOf(p)} health={healthOf(health[`engine:${p.id}`])} />}
                state={<On on={enabled} />}
                selected={isSel(`engine:${p.id}`)} onClick={() => pick(`engine:${p.id}`)} />;
            })}
            <Item icon="rules" name={t("pl.per_repo")}
              sub={rules.length ? rules.map((r) => `${r.repo || "…"} → ${name(r.engine)}`).join(", ") : undefined}
              selected={isSel("rules")} onClick={() => pick("rules")} />
          </Group>
          <Group title={t("pl.channels")}>
            {channels.map((p) => <Item key={p.id} icon={p.icon} name={p.name} sub={on.includes(p.id) ? <SetupState missing={missingOf(p)} health={null} /> : undefined} state={<On on={on.includes(p.id)} />}
              selected={isSel(`notify:${p.id}`)} onClick={() => pick(`notify:${p.id}`)} />)}
          </Group>
          <Group title="">
            <Item icon="plugin" name={t("pl.third")} sub={third.length ? third.map((p) => p.name).join(", ") : undefined}
              state={third.some((p) => p.kind === "invalid") ? <span class="shrink-0 text-[11.5px] font-medium whitespace-nowrap px-[7px] py-[2px] rounded-full bg-bad-bg text-bad">{t("pl.invalid_short")}</span> : undefined}
              selected={isSel("third")} onClick={() => pick("third")} />
          </Group>
        </div>
      </div>
      <div class={cx("overflow-y-auto overflow-x-hidden px-7 pt-[22px] pb-24 min-w-0 bg-bg gutter-stable", showPane ? "max-[760px]:block" : "max-[760px]:hidden")}>
        <LinkButton mobileOnly class="mt-0 mr-0 mb-[10px] -ml-[6px]" onClick={() => setShowPane(false)}>
          <Icon name="chevron" size={14} class="rotate-180" /> {t("pl.title")}
        </LinkButton>
        {pane}
      </div>
    </div>
  );
}

// ------------------------------------------------------------------ Feishu app

const ME = "@me";
const APP_KEYS = ["notify.feishu.app_id", "notify.feishu.app_secret"];

const whoCache = new Map<string, Promise<FeishuWho>>();
function secretHash(s: string): string {
  if (!s) return "";
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 16777619); }
  return `${s.length}:${(h >>> 0).toString(16)}`;
}
function useFeishuWho(): FeishuWho | null {
  const { draft, cleared } = useStore();
  const fs = (draft.notify.feishu ?? {}) as Record<string, string>;
  const secretCleared = cleared.includes("notify.feishu.app_secret") ? "cleared" : "";
  const key = [fs.app_id, fs.recipient, fs.domain, secretHash(fs.app_secret ?? ""), secretCleared].join("|");
  const [who, setWho] = useState<FeishuWho | null>(null);
  useEffect(() => {
    if (!String(fs.app_id ?? "").trim()) { setWho(null); return; }
    let live = true;
    const timer = setTimeout(() => {
      if (!whoCache.has(key)) {
        const req = api.feishuWho(draft, cleared).catch(() => {
          whoCache.delete(key);
          return { app_name: "", recipient_name: "", problem: "" };
        });
        whoCache.set(key, req);
      }
      whoCache.get(key)!.then((w) => { if (live) setWho(w); });
    }, 400);
    return () => { live = false; clearTimeout(timer); };
  }, [key]);
  return who;
}

function shortRecipient(r: string): string {
  const id = r.includes(":") ? r.slice(r.indexOf(":") + 1) : r;
  return id.includes("@") || id.length <= 14 ? id : `${id.slice(0, 8)}…${id.slice(-5)}`;
}

function FeishuConnectApp({ fields }: { fields: PluginField[] }) {
  const { draft, edit } = useStore();
  const fs = (draft.notify.feishu ?? {}) as Record<string, string>;
  const appId = String(fs.app_id ?? "").trim();
  const who = useFeishuWho();
  const appName = String(fs.app_name ?? "") || who?.app_name || "";
  const [url, setUrl] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const run = useRef(0);
  useEffect(() => () => { run.current++; }, []);

  const start = async () => {
    setErr(null); setBusy(true);
    const me = ++run.current;
    try {
      const d = await api.feishuConnectStart();
      if (me !== run.current) return;
      setUrl(d.verification_uri);
      api.url(d.verification_uri);
      let wait = Math.max(d.interval, 1);
      const until = Date.now() + d.expires_in * 1000;
      let failures = 0;
      let settled = false;
      while (me === run.current && Date.now() < until) {
        await new Promise((r) => setTimeout(r, wait * 1000));
        if (me !== run.current) return;
        let r;
        try { r = await api.feishuConnectPoll(d.device_code); failures = 0; }
        catch (e) { if (++failures < 4) continue; settled = true; if (me === run.current) setErr(t("fs.poll_failed") + errText(e)); break; }
        if (me !== run.current) return;
        if (r.state === "pending") continue;
        if (r.state === "slow_down") { wait = Math.min(wait + 5, 60); continue; }
        settled = true;
        if (r.state === "done") {
          edit((c) => {
            setPath(c, "notify.feishu.app_id", r.app_id);
            setPath(c, "notify.feishu.app_secret", r.app_secret);
            setPath(c, "notify.feishu.domain", r.domain);
            setPath(c, "notify.feishu.app_name", r.app_name);
            if (r.open_id) {
              setPath(c, "notify.feishu.recipient", `open_id:${r.open_id}`);
              setPath(c, "notify.feishu.recipient_name", r.name || ME);
            }
          });
          break;
        }
        setErr(r.state === "expired" ? t("fs.expired") : r.state === "denied" ? t("fs.denied") : r.message);
        break;
      }
      if (me === run.current && !settled && Date.now() >= until) setErr(t("fs.expired"));
    } catch (e) {
      if (me === run.current) setErr(errText(e));
    } finally {
      if (me === run.current) { setUrl(null); setBusy(false); }
    }
  };
  const cancel = () => { run.current++; setUrl(null); setBusy(false); };

  return (
    <>
      {url ? (
        <div class="flex flex-col gap-[10px]">
          <p class="m-0">{t("fs.connect_waiting")}</p>
          <div class="flex gap-2 flex-wrap items-center">
            <Button small icon="external" onClick={() => api.url(url)}>{t("gh.reopen")}</Button>
            <Button small kind="quiet" onClick={cancel}>{t("btn.cancel")}</Button>
          </div>
        </div>
      ) : appId ? (
        <div class="flex items-center gap-[10px]">
          <StatusDot tone={who?.problem ? "bad" : "good"} />
          <span class="flex-1 min-w-0">{t("fs.connected")} <b>{appName || appId}</b>{appName && <span class="text-text-2 text-[12px]"> · {appId}</span>}</span>
          <Button small onClick={start} disabled={busy}>{t("fs.connect_other")}</Button>
        </div>
      ) : (
        <>
          <Button kind="primary" icon="key" busy={busy} onClick={start}>{t("fs.connect")}</Button>
          <p class="text-text-2 text-[12px]">{t("fs.connect_help")}</p>
        </>
      )}
      {err && <Note tone="bad">{err}</Note>}
      {!err && who?.problem && <Note tone="bad">{t("fs.app_broken")}{who.problem}</Note>}
      <Disclosure
        class="mt-3"
        summaryClass="inline-flex items-center gap-[6px] text-text-2 text-[12.5px] hover:text-text"
        summary={<><Icon name="chevron" size={12} class="text-text-3 transition-transform duration-150 ease-ui group-open:rotate-90" />{t("fs.type_app")}</>}
      >
        <div class="grid grid-cols-[repeat(auto-fill,minmax(240px,1fr))] gap-x-4 gap-y-[14px] mt-[10px]">
          {fields.map((f) => (
            <Field key={f.key} label={f.label} tip={f.help} class="grid! row-span-3 grid-rows-subgrid gap-y-[5px]! content-start">
              <FieldInput f={f} value={getPath(draft, f.key)} secretName={pluginSecretName(f.key)}
                onChange={(v) => edit((c) => { setPath(c, f.key, v); setPath(c, "notify.feishu.app_name", ""); })} />
            </Field>
          ))}
        </div>
      </Disclosure>
    </>
  );
}

// ------------------------------------------------------------------ Feishu recipient

function FeishuRecipient({ f }: { f: PluginField }) {
  const { draft, edit, cleared } = useStore();
  const fs = (draft.notify.feishu ?? {}) as Record<string, string>;
  const recipient = String(fs.recipient ?? "").trim();
  const who = useFeishuWho();
  const name = String(fs.recipient_name ?? "") || who?.recipient_name || "";
  const [manual, setManual] = useState(false);
  const [url, setUrl] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const run = useRef(0);
  useEffect(() => () => { run.current++; }, []);
  const ready = !!String(fs.app_id ?? "").trim();
  const setRecipient = (r: string, n: string) => edit((c) => { setPath(c, "notify.feishu.recipient", r); setPath(c, "notify.feishu.recipient_name", n); });

  const start = async () => {
    setErr(null); setBusy(true);
    const me = ++run.current;
    try {
      const d = await api.feishuLoginStart(draft, cleared);
      if (me !== run.current) return;
      setUrl(d.verification_uri);
      api.url(d.verification_uri);
      let wait = Math.max(d.interval, 1);
      const until = Date.now() + d.expires_in * 1000;
      let failures = 0;
      let settled = false;
      while (me === run.current && Date.now() < until) {
        await new Promise((r) => setTimeout(r, wait * 1000));
        if (me !== run.current) return;
        let r;
        try { r = await api.feishuLoginPoll(draft, cleared, d.device_code); failures = 0; }
        catch (e) { if (++failures < 4) continue; settled = true; if (me === run.current) setErr(t("fs.poll_failed") + errText(e)); break; }
        if (me !== run.current) return;
        if (r.state === "pending") continue;
        if (r.state === "slow_down") { wait = Math.min(wait + 5, 60); continue; }
        settled = true;
        if (r.state === "done") { setRecipient(`open_id:${r.open_id}`, r.name); setManual(false); break; }
        setErr(r.state === "expired" ? t("fs.expired") : r.state === "denied" ? t("fs.denied") : r.message);
        break;
      }
      if (me === run.current && !settled && Date.now() >= until) setErr(t("fs.expired"));
    } catch (e) {
      if (me === run.current) setErr(errText(e));
    } finally {
      if (me === run.current) { setUrl(null); setBusy(false); }
    }
  };
  const cancel = () => { run.current++; setUrl(null); setBusy(false); };

  let body;
  if (url) {
    body = (
      <div class="flex flex-col gap-[10px]">
        <p class="m-0">{t("fs.waiting")}</p>
        <div class="flex gap-2 flex-wrap items-center">
          <Button small icon="external" onClick={() => api.url(url)}>{t("gh.reopen")}</Button>
          <Button small kind="quiet" onClick={cancel}>{t("btn.cancel")}</Button>
        </div>
      </div>
    );
  } else if (recipient && !manual) {
    body = (
      <>
        <div class="flex items-center gap-[10px]">
          <StatusDot tone="good" />
          <span class="flex-1 min-w-0">{t("fs.sends_to")} <b>{name === ME ? t("fs.you") : name || shortRecipient(recipient)}</b>{!name && <InfoTip text={t("fs.no_name")} />}</span>
          <Button small onClick={start} busy={busy} disabled={!ready}>{name ? t("fs.again") : t("fs.sign_in")}</Button>
        </div>
        <LinkButton small class="self-start" onClick={() => setManual(true)}>{t("fs.type_it")}</LinkButton>
      </>
    );
  } else {
    body = (
      <>
        <div class="flex items-center gap-[10px]">
          <Button kind={recipient ? undefined : "primary"} small={!!recipient} icon="key" busy={busy} disabled={!ready} onClick={start}>{t("fs.sign_in")}</Button>
          <span class="text-text-2 text-[12px] flex-1 min-w-0">{ready ? t("fs.sign_in_help") : t("fs.need_app")}</span>
        </div>
        {manual ? (
          <>
            <TextInput value={recipient} placeholder={f.placeholder} onInput={(v) => setRecipient(v, "")} />
            {f.help && <span class="text-text-2 text-[12px]">{f.help}</span>}
          </>
        ) : (
          <LinkButton small class="self-start" onClick={() => setManual(true)}>{t("fs.type_it")}</LinkButton>
        )}
      </>
    );
  }
  return (
    <Field label={f.label} as="div" class="col-span-full flex flex-col gap-2!">
      {body}
      {err && <Note tone="bad">{err}</Note>}
    </Field>
  );
}

// ------------------------------------------------------------------ panes that are not a single plugin

function AddAccount({ kinds, taken, onDone }: { kinds: Plugin[]; taken: string[]; onDone: (id: string | null) => void }) {
  const { edit } = useStore();
  const [kind, setKind] = useState(kinds.find((k) => k.id !== "github")?.id ?? kinds[0]?.id ?? "gitee");
  const [id, setId] = useState("");
  const ok = /^[A-Za-z0-9_-]+$/.test(id) && !taken.includes(id);
  return (
    <article class="flex flex-col gap-[14px] max-w-[740px]">
      <div class="flex flex-col gap-[10px] pb-1">
        <header class="flex gap-[14px] items-center">
          <span class="inline-grid place-items-center w-10 h-10 rounded-[9px] bg-surface-2 text-text-2 border border-border shrink-0"><Icon name="plus" size={20} /></span>
          <div class="flex-1 min-w-0"><h2 class="text-[18px] tracking-[-0.02em]">{t("pl.add_account")}</h2></div>
        </header>
      </div>
      <section class={PANE_CARD}>
        <div class="flex flex-col gap-2">
          {kinds.map((k) => (
            <ChoiceCard key={k.id} icon={k.icon} title={k.name} description={k.description} selected={k.id === kind} onPick={() => setKind(k.id)} />
          ))}
        </div>
        <Field label={t("pl.account_id")}>
          <TextInput value={id} onInput={setId} placeholder={kind.replace("ext:", "") + "-work"} mono autoFocus />
        </Field>
        <div class="flex gap-2 flex-wrap items-center">
          <Button kind="primary" disabled={!ok}
            onClick={() => { edit((c) => { materialize(c); c.forges!.push({ id, kind, url: "", enabled: true, token: "" } as Account); }); onDone(id); }}>
            {t("btn.add")}</Button>
          <Button kind="quiet" onClick={() => onDone(null)}>{t("btn.cancel")}</Button>
        </div>
      </section>
    </article>
  );
}

// ------------------------------------------------------------------ model API settings

const PROTOCOLS: [string, string, string][] = [
  ["openai", "OpenAI", "https://api.openai.com/v1"],
  ["openai-responses", "OpenAI Responses", "https://api.openai.com/v1"],
  ["anthropic", "Anthropic", "https://api.anthropic.com/v1"],
  ["google", "Google GenAI", "https://generativelanguage.googleapis.com/v1beta"],
];

function ApiForm({ p, engine, prefix, defaultName, secretName }: {
  p: Plugin; engine: string; prefix: string; defaultName: string; secretName: (k: string) => string;
}) {
  const { draft, edit, loaded, cleared } = useStore();
  const [syncVersion, setSyncVersion] = useState(0);
  const get = (k: string) => getPath(draft, `${prefix}.${k}`);
  const set = (k: string, v: unknown) => edit((c) => setPath(c, `${prefix}.${k}`, v));
  const field = (k: string) => p.fields.find((f) => f.key.endsWith(`.${k}`));
  const protocol = String(get("protocol") || "openai");
  const model = String(get("model") ?? "");
  const listed = (get("models") as ApiModel[] | undefined) ?? [];
  const rows: ApiModel[] = listed.length ? listed : model ? [{ id: model }] : [];
  const nextRowKey = useRef(1);
  const rowKeysRef = useRef<number[]>([]);
  while (rowKeysRef.current.length < rows.length) rowKeysRef.current.push(nextRowKey.current++);
  if (rowKeysRef.current.length > rows.length) rowKeysRef.current.length = rows.length;
  const pool = poolOf(draft, engine);
  const weightOf = (id: string) => pool.length ? pool.find((x) => x.model === id)?.weight ?? 0 : id === model && !!id ? 1 : 0;
  const drawn = rows.filter((r) => r.id && weightOf(r.id) > 0).map((r) => ({ model: r.id, weight: weightOf(r.id) }));
  const off = !engineOn(draft, engine);
  const save = (list: ApiModel[], draw: { model: string; weight: number }[], allowFallback = false) => edit((c) => {
    setPath(c, `${prefix}.models`, list);
    const kept = draw.filter((d) => d.model && list.some((r) => r.id === d.model));
    if (kept.length) {
      savePool(c, engine, kept);
    } else if (allowFallback) {
      const first = list.find((r) => r.id);
      savePool(c, engine, first ? [{ model: first.id, weight: 1 }] : []);
      if (!first) setPath(c, `${prefix}.model`, "");
    } else {
      savePool(c, engine, []);
      setPath(c, `${prefix}.model`, "");
    }
  });
  const choose = (id: string, m?: ApiModel) => {
    const has = rows.some((r) => r.id === id);
    const list = has ? rows.map((r) => (r.id === id && m ? { ...r, context: r.context || m.context || 0, name: r.name || m.name || "" } : r))
      : [...rows, { id, context: m?.context || 0, name: m?.name || "" }];
    save(list, drawn.some((d) => d.model === id) ? drawn : [...drawn, { model: id, weight: 1 }]);
  };
  const key = field("key"), params = field("params");
  const keyName = secretName(`${prefix}.key`);
  const base = String(get("base_url") ?? "");
  const native = protocol === "google" || rows.some((r) => /^(models\/)?gemini-/i.test(r.id))
    ? nativeGeminiBase(base) : undefined;
  const keyState = secretState(loaded, draft, cleared, keyName);
  const reuse = !get("key") && keyState === "moved" && protocol === "google" &&
    nativeGeminiBase(secretTarget(loaded.config, keyName)) === secretTarget(draft, keyName);
  const keep = !get("key") && (keyState === "saved" || reuse);
  const useNative = () => {
    if (!native && !reuse) return;
    edit((c) => {
      allowNativeKey(c, keyName, keep);
      setPath(c, `${prefix}.protocol`, "google");
      if (native) setPath(c, `${prefix}.base_url`, native);
    });
    setSyncVersion((n) => n + 1);
  };
  return (
    <div class="flex flex-col gap-[14px] max-w-[760px]">
      <Field label={t("api.name")} required>
        <TextInput value={String(get("name") ?? "")} placeholder={defaultName} onInput={(v) => set("name", v)} />
      </Field>
      <Field label={t("api.protocol")} required help={t(protocol === "google" ? "api.google_help" : "api.protocol_help")}>
        <Select value={protocol} options={PROTOCOLS.map(([id, label]) => [id, label])} onChange={(v) => edit((c) => {
          if (v !== protocol) allowNativeKey(c, keyName, false);
          const base = String(getPath(c, `${prefix}.base_url`) ?? "").trim();
          setPath(c, `${prefix}.protocol`, v);
          if (!base || PROTOCOLS.some(([, , u]) => u === base.replace(/\/$/, ""))) setPath(c, `${prefix}.base_url`, PROTOCOLS.find(([id]) => id === v)![2]);
        })} />
      </Field>
      <Field label={t("api.base_url")} required>
        <TextInput mono value={base} placeholder={PROTOCOLS.find(([id]) => id === protocol)?.[2]} onInput={(v) => edit((c) => {
          allowNativeKey(c, keyName, false);
          setPath(c, `${prefix}.base_url`, v);
        })} />
      </Field>
      {native && <Note>
        <b>{t("api.native_title")}</b>
        <p>{t("api.native_help")}</p>
        <p class="font-mono text-[12px] wrap-anywhere">{native}</p>
        <Button small onClick={useNative}>{t(keep ? "api.native_keep" : "api.native_switch")}</Button>
      </Note>}
      {syncVersion > 0 && protocol === "google" && base.trim().replace(/\/+$/, "").endsWith("/v1beta") &&
        <p class="text-text-2 text-[12px]">{t("api.native_draft")}</p>}
      {key && (
        <Field label={key.label}>
          <FieldInput f={key} value={get("key")} onChange={(v) => set("key", v)} secretName={keyName} />
        </Field>
      )}
      {reuse && <div><Button small onClick={useNative}>{t("api.native_reuse")}</Button></div>}

      <div class="flex flex-col gap-2">
        <div class="flex items-center justify-between">
          <span class="text-text-2 text-[12px] font-medium">{t("pool.title")}<i class="text-bad not-italic ml-[3px]">*</i> <span class="text-text-2">{t("api.n_models", { n: rows.length })}</span></span>
          <InfoTip text={t("pool.help")} />
        </div>
        {rows.length > 0 && (
          <div class="grid grid-cols-[auto_minmax(0,1.5fr)_72px_minmax(0,1fr)_56px_40px_auto] gap-x-2 gap-y-[6px] items-center">
            <span class="text-text-2 text-[12px]" title={t("pool.help")}>{t("pool.join")}</span>
            <span class="text-text-2 text-[12px]">{t("api.model_id")}<i class="text-bad not-italic ml-[3px]">*</i></span>
            <span class="text-text-2 text-[12px]" title={t("api.context_help")}>{t("api.context")}</span>
            <span class="text-text-2 text-[12px]">{t("api.display")}</span>
            <span class="text-text-2 text-[12px]">{t("pool.weight")}</span>
            <span class="text-text-2 text-[12px]" title={t("pool.chance_help")}>{t("pool.chance")}</span>
            <span />
            {rows.map((r, i) => {
              const w = r.id ? weightOf(r.id) : 0;
              const on = w > 0;
              const sameIdElsewhere = rows.some((x, j) => j !== i && x.id === r.id);
              const put = (patch: Partial<ApiModel>) => {
                const list = rows.map((x, j) => (j === i ? { ...x, ...patch } : x));
                const nextDraw = patch.id !== undefined
                  ? (r.id && !sameIdElsewhere ? drawn.map((d) => (d.model === r.id ? { ...d, model: patch.id! } : d)) : drawn)
                  : drawn;
                save(list, nextDraw);
              };
              const weigh = (n: number) => save(rows, on ? drawn.map((d) => (d.model === r.id ? { ...d, weight: n } : d)).filter((d) => d.weight > 0) : [...drawn, { model: r.id, weight: n }]);
              return <Fragment key={rowKeysRef.current[i]}>
                <input type="checkbox" checked={on} disabled={!r.id || (on && drawn.length === 1)} aria-label={t("pool.join")}
                  title={on && drawn.length === 1 ? t("pool.last") : undefined}
                  class="mx-[6px] accent-accent w-[15px] h-[15px]"
                  onChange={() => save(rows, on ? drawn.filter((d) => d.model !== r.id) : [...drawn, { model: r.id, weight: 1 }])} />
                <TextInput mono value={r.id} placeholder="model-id" onInput={(v) => put({ id: v })} />
                <TextInput type="number" value={r.context || ""} placeholder={t("api.auto")} class="text-right tabular-nums" onInput={(v) => put({ context: Number(v) || 0 })} />
                <TextInput value={r.name ?? ""} placeholder={r.id} onInput={(v) => put({ name: v })} />
                <WeightInput value={w} label={t("pool.weight")} disabled={!r.id} min={on && drawn.length === 1 ? 1 : 0} title={on && drawn.length === 1 ? t("pool.last") : undefined} onChange={weigh} />
                <span class={cx("h-[30px] inline-flex items-center justify-end tabular-nums text-[12.5px]", !on && "text-text-2")} title={off ? t("pool.off") : t("pool.chance_help")}>{off || !on ? "—" : chanceOf(draft, engine, w)}</span>
                <ModelTest key={keyState} engine={engine} model={r.id} endpoint={getPath(draft, prefix)}>
                  <IconButton icon="trash" label={t("btn.remove")} onClick={() => {
                    rowKeysRef.current.splice(i, 1);
                    save(rows.filter((_, j) => j !== i), sameIdElsewhere ? drawn : drawn.filter((d) => d.model !== r.id), true);
                  }} />
                </ModelTest>
              </Fragment>;
            })}
          </div>
        )}
        <div class="flex items-start gap-3 flex-wrap">
          <LinkButton small class="gap-1! self-start mt-[7px]" onClick={() => edit((c) => setPath(c, `${prefix}.models`, [...rows, { id: "" }]))}><Icon name="plus" size={13} />{t("api.add_model")}</LinkButton>
          <div class="flex-1 min-w-[220px] max-w-[360px]"><ModelPicker key={syncVersion} engine={engine} engineName={p.name} required value="" quiet onChange={choose} /></div>
        </div>
      </div>

      {params && <ApiParameters protocol={protocol} base={String(get("base_url") ?? "")}
        models={pool.length ? pool.filter((d) => d.weight > 0).map((d) => d.model) : [model]}
        raw={String(get("params") ?? "")} onChange={(value) => set("params", value)}>
        <Field label={params.label} tip={params.help}>
          <FieldInput f={params} value={get("params")} onChange={(v) => set("params", v)} />
        </Field>
      </ApiParameters>}
    </div>
  );
}

function Rules({ engines }: { engines: Plugin[] }) {
  const { draft, edit } = useStore();
  const rules = draft.review.per_repo ?? [];
  const on = engines.filter((e) => engineOn(draft, e.id));
  const other = engines.find((e) => e.id !== on[0]?.id);
  const [added, setAdded] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => { if (added) list.current?.querySelector<HTMLInputElement>("[data-rule]:last-child input")?.focus(); }, [added]);
  return (
    <article class="flex flex-col gap-[14px] max-w-[740px]">
      <div class="flex flex-col gap-[10px] pb-1">
        <header class="flex gap-[14px] items-center">
          <Tile icon="rules" size={40} />
          <div class="flex-1 min-w-0 flex items-center">
            <h2 class="text-[18px] tracking-[-0.02em]">{t("pl.per_repo")}</h2>
            <InfoTip text={t("pl.per_repo_help")} />
          </div>
        </header>
      </div>
      <section class={PANE_CARD}>
        {rules.length === 0 && <p class="text-text-2">{t("pl.rules_empty", { other: other?.name ?? "Codex" })}</p>}
        {rules.length > 0 && (
          <div class="flex flex-col gap-2 mb-[6px]" ref={list}>
            {rules.map((r, i) => (
              <div key={i} data-rule="" class="grid grid-cols-[1fr_auto_200px_auto] max-[760px]:grid-cols-[1fr_1fr_auto] gap-2 items-center text-text-3">
                <TextInput value={r.repo} mono placeholder={t("pl.repo_pattern")} onInput={(v) => edit((c) => { c.review.per_repo[i].repo = v; })} />
                <Icon name="arrow-right" size={14} class="max-[760px]:hidden" />
                <Select value={r.engine} options={engines.filter((e) => e.id === r.engine || engineOn(draft, e.id)).map((e) => [e.id, engineOn(draft, e.id) ? e.name : `${e.name} (${t("pl.disabled")})`])} onChange={(v) => edit((c) => { c.review.per_repo[i].engine = v; })} />
                <IconButton icon="trash" label={t("btn.remove")} onClick={() => edit((c) => { c.review.per_repo.splice(i, 1); })} />
              </div>
            ))}
          </div>
        )}
        {rules.length > 0 && <p class="text-text-2 text-[12px]">{t("pl.rules_rest")}</p>}
        <div class="flex gap-2 flex-wrap items-center">
          <Button icon="plus" onClick={() => { setAdded((n) => n + 1); edit((c) => { (c.review.per_repo ??= []).push({ repo: "", engine: enabledEngines(c)[0] ?? "claude" }); }); }}>{t("pl.add_rule")}</Button>
        </div>
      </section>
    </article>
  );
}

function Third({ plugins }: { plugins: Plugin[] }) {
  return (
    <article class="flex flex-col gap-[14px] max-w-[740px]">
      <div class="flex flex-col gap-[10px] pb-1">
        <header class="flex gap-[14px] items-center">
          <Tile icon="plugin" size={40} />
          <div class="flex-1 min-w-0"><h2 class="text-[18px] tracking-[-0.02em]">{t("pl.third")}</h2></div>
          <div class="flex items-center gap-2"><Button icon="folder" onClick={() => api.open("plugins")}>{t("btn.open_folder")}</Button></div>
        </header>
        <p class="m-0 text-text-2 leading-[1.6] text-pretty">{t("pl.third_help")}</p>
      </div>
      <section class={PANE_CARD}>
        {plugins.length === 0 ? (
          <Empty icon="puzzle" action={<Button kind="quiet" icon="external"
            onClick={() => api.url("https://github.com/larrygogo/nod/blob/main/docs/plugins.md")}>{t("pl.third_docs")}</Button>}>
            {t("pl.no_third_long")}
          </Empty>
        ) : (
          <div class="flex flex-col gap-[10px]">
            {plugins.map((p) => p.kind === "invalid"
              ? <Note key={p.name} tone="bad"><b>{p.name}</b> · {t("pl.invalid")}: {p.error}</Note>
              : <div key={p.name} class="flex items-center gap-[10px] py-1"><Tile icon={p.icon} size={24} /><span class="flex-1 min-w-0">{p.name}</span>
                <span class="text-text-2 text-[12px]">{t(p.kind === "forge" ? "pl.forges" : p.kind === "engine" ? "pl.engines" : "pl.channels")}</span></div>)}
          </div>
        )}
      </section>
    </article>
  );
}
