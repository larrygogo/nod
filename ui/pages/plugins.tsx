// Plugins: a list of everything that can be plugged in on the left (code-host accounts, review engines, notification
// channels, third-party plugins), the selected one on the right. Every form is built from the plugin's own field list
// (catalog), so a third-party plugin gets the same settings UI as a built-in one.
import { Fragment, type JSX } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { accounts, activeChannels, api, apiNamePath, enabledEngines, engineOn, getPath, hasAvatar, poolOf, setEngineOn, setPath, type Account, type ApiEndpoint, type ApiModel, type Avatar, type Check, type Config, type FeishuWho, type Field, type Plugin } from "../api";
import { healthOf, recordHealth, usePluginHealth } from "../health";
import { useStore } from "../store";
import { MODEL_FIELDS, ModelPicker } from "../components/engine-choice";
import { ModelPool, ModelTest, WeightInput, chanceOf, savePool } from "../components/model-pool";
import { AvatarEditor } from "../components/avatar-editor";
import { GithubSignIn } from "../components/github-signin";
import { Icon, Tile } from "../icons";
import { t } from "../i18n";
import { ApiParameters } from "./api-parameters";
import { allowNativeKey, nativeGeminiBase, nativeKeySelected } from "../gemini-native";
import { Badge, Button, Empty, Note, SecretInput, Select, Switch, TextInput, errText, isAddress, InfoTip } from "../ui";

// ------------------------------------------------------------------ shared pieces

/** One field of a plugin's settings. `secretName` is the keychain entry (to show "saved" instead of a value). */
function FieldInput({ f, value, onChange, secretName }: {
  f: Field; value: unknown; onChange: (v: unknown) => void; secretName?: string;
}) {
  const { loaded, draft, cleared, setCleared } = useStore();
  if (f.kind === "bool") return <Switch on={!!value} onChange={onChange} label={f.label} />;
  if (f.kind === "select") return <Select value={String(value ?? "")} options={f.options} onChange={onChange} />;
  const state = f.secret && secretName ? secretState(loaded, draft, cleared, secretName) : "none";
  // a key whose address changed is dropped on save (see `secretTarget`): show it as gone, not as saved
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
    <div class="secret-row">
      {input}
      <button class="link small" onClick={() => setCleared(secretName!, !clearing)}>{clearing ? t("pl.keep_secret") : t("pl.clear_secret")}</button>
    </div>
  );
}


/** `fold`: put the optional fields under one line (GitHub: Enterprise and a token are for a few people), open when
 *  one of them is already in use. Decided once, so clearing the last character there does not fold it away. */
function Fields({ fields, get, set, secretName, fold, custom }: {
  fields: Field[]; get: (k: string) => unknown; set: (k: string, v: unknown) => void; secretName: (k: string) => string;
  fold?: { label: string; open: boolean };
  /** a field drawn its own way (the Feishu recipient: a sign-in instead of an ID to type) */
  custom?: (f: Field) => JSX.Element | undefined;
}) {
  const [openAtFirst] = useState(() => !!fold?.open);
  if (!fields.length) return null;
  const list = (fs: Field[]) => (
    <div class="fields">
      {fs.map((f) => custom?.(f) ?? (f.kind === "bool" ? (
        <div key={f.key} class="field-switch">
          <div class="field-switch-text">
            <span class="field-label title-line">{f.label}{f.help && <InfoTip text={f.help} />}</span>
          </div>
          <FieldInput f={f} value={get(f.key)} onChange={(v) => set(f.key, v)} secretName={secretName(f.key)} />
        </div>
      ) : (
        <label key={f.key} class="field">
          <span class="field-label">{f.label}</span>
          <FieldInput f={f} value={get(f.key)} onChange={(v) => set(f.key, v)} secretName={secretName(f.key)} />
          {/* after the input: a label's click goes to its first control, which must stay the input */}
          {f.help && <InfoTip text={f.help} />}
        </label>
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
        <details class="more-opts" open={openAtFirst}>
          <summary><Icon name="chevron" size={12} />{fold.label}</summary>
          {list(opt)}
        </details>
      )}
    </>
  );
}

function Checks({ checks }: { checks: Check[] }) {
  return (
    <ul class="checks">
      {checks.map((c) => (
        <li class={c.ok ? (c.warn ? "warn" : "ok") : "fail"}>
          <span class="mark"><Icon name={c.ok ? (c.warn ? "alert" : "check") : "x"} size={12} /></span>
          <div class="grow">
            <div><b>{c.name}</b> <span class="muted">{c.detail}</span></div>
            {c.fix && <div class="muted small">{c.fix}</div>}
          </div>
          {c.action && c.action !== "plugins" && <Button small onClick={() => api.fix(c.action!)}>{t("btn.fix")}</Button>}
        </li>
      ))}
    </ul>
  );
}

/** The right-hand pane for one plugin: what it is, what it can do, its settings and its self-test. */
function Pane({ p, sub, status, control, children, onCheck, testLabel, extra, account, accountTitle, health, namesUser, onAvatar }: {
  p: Plugin;
  /** the picture can be changed (an API engine): clicking it opens the picture editor */
  onAvatar?: () => void; sub?: string; status?: preact.ComponentChildren; control?: preact.ComponentChildren; children?: preact.ComponentChildren; account?: preact.ComponentChildren; accountTitle?: string;
  onCheck?: () => Promise<Check[] | string>; testLabel?: string; extra?: preact.ComponentChildren;
  /** what the page found when it opened (saved settings, no model call), shown until the user runs a check */
  health?: Check[];
  /** the account section already says who is signed in (OAuth): a clean result found by itself would repeat it */
  namesUser?: boolean;
}) {
  const [ran, setResult] = useState<Check[] | string | null>(null);
  const result = ran ?? health ?? null;
  // something wrong is the first thing to read, above the settings that fix it; a clean result stays at the bottom
  const trouble = Array.isArray(result) && healthOf(result) !== null;
  const [err, setErr] = useState<string | null>(null);
  return (
    <article class="pane">
      <div class="pane-hero">
        <header class="pane-head">
          {onAvatar
            ? <button class="avatar-btn" aria-label={t("av.edit")} title={t("av.edit")} onClick={() => onAvatar()}>
                <Tile icon={p.icon} size={40} /><span class="avatar-badge"><Icon name="camera" size={12} /></span></button>
            : <Tile icon={p.icon} size={40} />}
          <div class="grow">
            <h2>{p.name} {!p.builtin && <Badge tone="info">{t("pl.third")}</Badge>}</h2>
            {status && <div class="pane-status">{status}</div>}
            {sub && <div class="muted small">{sub}</div>}
          </div>
          {control && <div class="pane-control">{control}</div>}
        </header>
        <p class="pane-desc">{p.description}</p>
        {p.badges.length > 0 && <div class="caps">{p.badges.map((b) => <Badge tone={b.tone === "warn" ? "warn" : "cap"}>{b.text}</Badge>)}</div>}
      </div>
      {trouble && <section class="pane-card pane-trouble"><Checks checks={result as Check[]} /></section>}
      {account && <section class="pane-card"><h3>{accountTitle ?? t("gh.account")}</h3>{account}</section>}
      <section class="pane-card">
        {children || <p class="muted">{t("pl.no_settings")}</p>}
      </section>
      {(onCheck || p.help_url) && (
        <section class="pane-card">
          <div class="pane-actions">
            {onCheck && <Button icon="check" onClick={async () => {
              setErr(null); setResult(null);
              try { setResult(await onCheck()); } catch (e) { setErr(errText(e)); }
            }}>{testLabel ?? t("pl.self_test")}</Button>}
            {p.help_url && <Button kind="quiet" icon="external" onClick={() => api.url(p.help_url)}>{t("btn.docs")}</Button>}
          </div>
          {err && <Note tone="bad">{err}</Note>}
          {typeof result === "string" && <Note tone="good">{t("btn.sent")}</Note>}
          {/* a clean result the page found by itself is only shown where nothing above says it already (GitHub's
              account section says who is signed in); one the user asked for is always shown */}
          {Array.isArray(result) && !trouble && (ran !== null || !namesUser) && <Checks checks={result} />}
        </section>
      )}
      {extra}
    </article>
  );
}

/** One line in the left-hand list. */
function Item({ icon, name, sub, state, selected, onClick }: {
  icon: string; name: string; sub?: preact.ComponentChildren; state?: preact.ComponentChildren; selected: boolean; onClick: () => void;
}) {
  return (
    <button class={`pl-item${selected ? " selected" : ""}`} onClick={onClick} aria-current={selected}>
      <Tile icon={icon} size={24} />
      <span class="grow">
        <span class="pl-name ellipsis">{name}</span>
        {sub && <span class="pl-sub ellipsis">{sub}</span>}
      </span>
      {state}
    </button>
  );
}

/** Switched on: a green dot (the words are its name for screen readers and the tooltip); off: nothing. */
const On = ({ on }: { on: boolean }) => <span class={`onoff${on ? " on" : ""}`} role="img" aria-label={on ? t("pl.enabled") : t("pl.disabled")} title={on ? t("pl.enabled") : t("pl.disabled")} />;

/** The fields a plugin needs filled in that are still empty (a secret kept in the keychain counts as filled). */
function missingFields(p: Plugin, get: (k: string) => unknown, secretName: (k: string) => string, kept: (name: string) => boolean): Field[] {
  return p.fields.filter((f) => {
    if (f.optional || f.kind === "bool" || f.kind === "select") return false;
    const v = get(f.key);
    if (v != null && String(v).trim() !== "") return false;
    const sn = secretName(f.key);
    return !(f.secret && sn && kept(sn));
  });
}

/** Whether it is set up, apart from whether it is switched on: broken (by the saved-settings check), not set up (a
 *  needed field is empty), or set up. */
function SetupState({ missing, health }: { missing: Field[]; health: "bad" | "warn" | null }) {
  if (health) return <span class={`setup-state ${health}`}>{t(health === "bad" ? "pl.broken" : "pl.attention")}</span>;
  return missing.length
    ? <span class="setup-state warn" title={t("pl.missing", { f: missing.map((f) => f.label).join(t("ov.broken_join")) })}>{t("pl.unset")}</span>
    : null;
}

/** A new extra API endpoint's id: api2, api3, … not taken yet. */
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
    <section class="pl-group">
      {(title || action) && <header title={help}><span>{title}</span>{action}</header>}
      {children}
    </section>
  );
}

/** Keychain name of a field: built-in fields use their config path; third-party plugin fields
 *  (`plugins.<name>.<key>`) are stored as `plugin.<name>.<key>`. */
const pluginSecretName = (k: string) => (k.startsWith("plugins.") ? "plugin." + k.slice("plugins.".length) : k);

/** What a stored secret belongs to, as the backend decides it (vault.rs `binding`): when this differs between the
 *  draft and the saved settings, saving does not carry the secret over and deletes it from the keychain. */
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

/** A stored secret as the next save will treat it: none stored, kept, deleted on request, or dropped because what it
 *  belongs to changed. */
function secretState(loaded: { config: Config; secrets: Record<string, boolean> }, draft: Config, cleared: string[], name: string) {
  if (!loaded.secrets[name]) return "none";
  if (cleared.includes(name)) return "clearing";
  const before = secretTarget(loaded.config, name), after = secretTarget(draft, name);
  return after === before || nativeKeySelected(draft, name, before, after) ? "saved" : "moved";
}

/** Older configurations have no [[forges]] (one implicit GitHub account): make it explicit before editing. */
function materialize(c: Config) {
  if (!c.forges || c.forges.length === 0) c.forges = accounts(c).map((a) => ({ ...a }));
}

function setChannels(c: Config, list: string[]) {
  c.notify.channels = list;
  c.notify.channel = "none"; // the list replaces the legacy single channel
}

const hostOf = (a: Account) => a.url || (["github", "gitlab", "gitee"].includes(a.kind) ? `${a.kind}.com` : "");

// ------------------------------------------------------------------ page

export function PluginsPage() {
  const { draft, edit, catalog, cleared, loaded } = useStore();
  const forgeKinds = catalog.filter((p) => p.kind === "forge");
  const engines = catalog.filter((p) => p.kind === "engine");
  const apis = (draft.review.apis ?? []) as ApiEndpoint[];
  // an extra endpoint's key is kept under its id (review.apis.<id>.key), like an account's token; its form edits it
  // by position (review.apis.<i>.key)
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
  // narrow windows show either the list or the pane
  const [showPane, setShowPane] = useState(false);
  const pick = (id: string) => { setAdding(false); setSel(id); setShowPane(true); };

  // Everything in use is checked when the page opens, with the saved settings and without calling a model: the list
  // then says which one is broken, instead of every line reading "On" until you think of pressing Self-test.
  const { health } = usePluginHealth(loaded.config);
  // a self-test on the saved settings is the newest answer: the list and the overview take it over
  const saved = !cleared.length && JSON.stringify(draft) === JSON.stringify(loaded.config);
  const selfTest = (k: string, run: () => Promise<Check[]>) => async () => {
    const r = await run();
    if (saved) recordHealth(loaded.config, k, r);
    return r;
  };
  // the overview's "Claude Code is not working" opens this page on that plugin
  const { review, go } = useStore();
  useEffect(() => {
    if (review?.startsWith("__plugin:")) { pick(review.slice(9)); go("plugins", null as unknown as string); }
  }, [review]);
  // a problem replaces the line's usual state word; a working one keeps it
  const flag = (k: string, normal?: preact.ComponentChildren) => {
    const h = healthOf(health[k]);
    return h ? <span class={`onoff ${h}`}>{t(h === "bad" ? "pl.broken" : "pl.attention")}</span> : normal;
  };

  // the selection may point at an account that was just removed: fall back to the first one
  const current = sel.startsWith("forge:") && !list.some((a) => `forge:${a.id}` === sel) ? `forge:${list[0]?.id}` : sel;
  const name = (id: string) => catalog.find((p) => p.id === id)?.name ?? id;

  let pane: preact.ComponentChildren = null;
  // a personal access token is in use: typed in, or kept in the keychain and not being cleared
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
        extra={list.length > 1 && <div class="pane-danger"><Button kind="danger" icon="trash" onClick={() => edit((c) => { materialize(c); c.forges!.splice(i, 1); })}>{t("pl.remove_account")}</Button></div>}>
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
    // reviews need at least one engine switched on
    const isLast = enabled && enabledEngines(draft).length === 1;
    const apiIndex = p ? apis.findIndex((a) => `api:${a.id}` === p.id) : -1;
    const namePath = p ? apiNamePath(draft, p.id) : null;
    const baseName = catalog.find((x) => x.id === "api")?.name ?? "";
    const prefix = namePath?.replace(/\.name$/, "");
    pane = p && (
      <Pane key={p.id} p={p} onAvatar={prefix ? () => setEditingAvatar(p.id) : undefined}
        status={<SetupState missing={missingOf(p)} health={healthOf(health[`engine:${p.id}`])} />}
        control={<>
          {/* switched on apart from its settings: every engine that is on takes reviews, drawn by weight */}
          <InfoTip text={t("pl.random_help")} />
          <span title={isLast ? t("pl.last_engine") : undefined}>
            <Switch on={enabled} label={t("pl.enabled")} disabled={isLast} onChange={(v) => edit((c) => setEngineOn(c, p.id, v))} />
          </span>
        </>}
        onCheck={selfTest(`engine:${p.id}`, () => api.checkPlugin(draft, "engine", p.id, cleared))} health={health[`engine:${p.id}`]}
        extra={apiIndex >= 0 && <div class="pane-danger"><Button kind="danger" icon="trash" disabled={isLast} title={isLast ? t("pl.last_engine") : undefined}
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
              // a div, not a label: a label passes every click inside it (picking a model) on to its button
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
    <div class={`split plugins${showPane ? " has-sel" : ""}`}>
      <div class="split-list pl-list">
        <div class="scroll">
          <Group title={t("pl.forges")} action={<button class="icon-btn" title={t("pl.add_account")} aria-label={t("pl.add_account")} onClick={() => { setAdding(true); setShowPane(true); }}><Icon name="plus" /></button>}>
            {list.map((a) => {
              const p = forgeKinds.find((k) => k.id === a.kind);
              return <Item key={`${a.id}|${a.kind}`} icon={p?.icon ?? "plugin"} name={p?.name ?? a.kind} sub={list.length > 1 ? `${a.id}${hostOf(a) ? " · " + hostOf(a) : ""}` : hostOf(a)}
                state={a.enabled ? flag(`forge:${a.id}`, <On on />) : <On on={false} />} selected={isSel(`forge:${a.id}`)} onClick={() => pick(`forge:${a.id}`)} />;
            })}
            {adding && <div class="pl-item selected"><span class="tile-icon small"><Icon name="plus" size={14} /></span><span class="pl-name">{t("pl.add_account")}</span></div>}
          </Group>
          <Group title={t("pl.engines")} action={<button class="icon-btn" title={t("pl.add_api")} aria-label={t("pl.add_api")} onClick={() => {
            const id = newApiId(draft);
            edit((c) => {
              (c.review.apis ??= []).push({ id, name: "", protocol: "openai", base_url: "", model: "", key: "", params: "" });
              setEngineOn(c, `api:${id}`, true);
            });
            pick(`engine:api:${id}`);
          }}><Icon name="plus" /></button>}>
            {/* two things apart: set up or not (under the name), switched on or not (on the right) */}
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
              state={third.some((p) => p.kind === "invalid") ? <span class="onoff bad">{t("pl.invalid_short")}</span> : undefined}
              selected={isSel("third")} onClick={() => pick("third")} />
          </Group>
        </div>
      </div>
      <div class="split-detail">
        <button class="link back" onClick={() => setShowPane(false)}><Icon name="chevron" size={14} /> {t("pl.title")}</button>
        {pane}
      </div>
    </div>
  );
}

// ------------------------------------------------------------------ Feishu app (connect instead of typing an ID)

/** The name kept for the person who connected the app when the app may not read names. */
const ME = "@me";
const APP_KEYS = ["notify.feishu.app_id", "notify.feishu.app_secret"];

/** The names of the app and the recipient, asked from Feishu once per app and recipient: the window shows names, also
 *  for settings saved before names were kept. Kept out of the settings, so opening the page changes nothing. */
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
    const t = setTimeout(() => {
      if (!whoCache.has(key)) {
        const req = api.feishuWho(draft, cleared).catch(() => {
          whoCache.delete(key);
          return { app_name: "", recipient_name: "", problem: "" };
        });
        whoCache.set(key, req);
      }
      whoCache.get(key)!.then((w) => { if (live) setWho(w); });
    }, 400);
    return () => { live = false; clearTimeout(t); };
  }, [key]);
  return who;
}

/** "on_7db72f…9a1b5" for an ID nobody gave a name to; an email stays whole. */
function shortRecipient(r: string): string {
  const id = r.includes(":") ? r.slice(r.indexOf(":") + 1) : r;
  return id.includes("@") || id.length <= 14 ? id : `${id.slice(0, 8)}…${id.slice(-5)}`;
}

/** Connect a Feishu app without typing its ID and secret: the Feishu page lets the user pick one of their apps or
 *  create one, and Nod fills in the app, its secret and the recipient (the person who connected it). The ID and
 *  secret can still be typed, folded under one line. */
function FeishuConnectApp({ fields }: { fields: Field[] }) {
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
        <div class="gh-device">
          <p>{t("fs.connect_waiting")}</p>
          <div class="pane-actions">
            <Button small icon="external" onClick={() => api.url(url)}>{t("gh.reopen")}</Button>
            <Button small kind="quiet" onClick={cancel}>{t("btn.cancel")}</Button>
          </div>
        </div>
      ) : appId ? (
        <div class="gh-signed">
          <span class={`state-dot ${who?.problem ? "bad" : "good"}`} />
          <span class="grow">{t("fs.connected")} <b>{appName || appId}</b>{appName && <span class="muted small"> · {appId}</span>}</span>
          <Button small onClick={start} disabled={busy}>{t("fs.connect_other")}</Button>
        </div>
      ) : (
        <>
          <Button kind="primary" icon="key" busy={busy} onClick={start}>{t("fs.connect")}</Button>
          <p class="muted small">{t("fs.connect_help")}</p>
        </>
      )}
      {err && <Note tone="bad">{err}</Note>}
      {!err && who?.problem && <Note tone="bad">{t("fs.app_broken")}{who.problem}</Note>}
      <details class="more-opts">
        <summary><Icon name="chevron" size={12} />{t("fs.type_app")}</summary>
        <div class="fields">
          {fields.map((f) => (
            <label key={f.key} class="field">
              <span class="field-label">{f.label}</span>
              <FieldInput f={f} value={getPath(draft, f.key)} secretName={pluginSecretName(f.key)}
                onChange={(v) => edit((c) => { setPath(c, f.key, v); setPath(c, "notify.feishu.app_name", ""); })} />
              {f.help && <InfoTip text={f.help} />}
            </label>
          ))}
        </div>
      </details>
    </>
  );
}

// ------------------------------------------------------------------ Feishu recipient (sign in instead of an ID)

/** Who gets the cards, shown by name: found by signing in to Feishu with the app above (device flow: Nod opens the
 *  Feishu page, the user taps "Authorize", Nod fills in the open_id and the name). Typing an ID stays, folded. */
function FeishuRecipient({ f }: { f: Field }) {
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
      <div class="gh-device">
        <p>{t("fs.waiting")}</p>
        <div class="pane-actions">
          <Button small icon="external" onClick={() => api.url(url)}>{t("gh.reopen")}</Button>
          <Button small kind="quiet" onClick={cancel}>{t("btn.cancel")}</Button>
        </div>
      </div>
    );
  } else if (recipient && !manual) {
    body = (
      <>
        <div class="gh-signed">
          <span class="state-dot good" />
          <span class="grow">{t("fs.sends_to")} <b>{name === ME ? t("fs.you") : name || shortRecipient(recipient)}</b>{!name && <InfoTip text={t("fs.no_name")} />}</span>
          <Button small onClick={start} busy={busy} disabled={!ready}>{name ? t("fs.again") : t("fs.sign_in")}</Button>
        </div>
        <button class="link small stack-link" onClick={() => setManual(true)}>{t("fs.type_it")}</button>
      </>
    );
  } else {
    body = (
      <>
        <div class="gh-signed">
          <Button kind={recipient ? undefined : "primary"} small={!!recipient} icon="key" busy={busy} disabled={!ready} onClick={start}>{t("fs.sign_in")}</Button>
          <span class="muted small grow">{ready ? t("fs.sign_in_help") : t("fs.need_app")}</span>
        </div>
        {manual ? (
          <>
            <TextInput value={recipient} placeholder={f.placeholder} onInput={(v) => setRecipient(v, "")} />
            {f.help && <span class="muted small">{f.help}</span>}
          </>
        ) : (
          <button class="link small stack-link" onClick={() => setManual(true)}>{t("fs.type_it")}</button>
        )}
      </>
    );
  }
  return (
    <div class="field stack">
      <span class="field-label">{f.label}</span>
      {body}
      {err && <Note tone="bad">{err}</Note>}
    </div>
  );
}

// ------------------------------------------------------------------ panes that are not a single plugin

function AddAccount({ kinds, taken, onDone }: { kinds: Plugin[]; taken: string[]; onDone: (id: string | null) => void }) {
  const { edit } = useStore();
  const [kind, setKind] = useState(kinds.find((k) => k.id !== "github")?.id ?? kinds[0]?.id ?? "gitee");
  const [id, setId] = useState("");
  const ok = /^[A-Za-z0-9_-]+$/.test(id) && !taken.includes(id);
  return (
    <article class="pane">
      <div class="pane-hero">
        <header class="pane-head"><span class="tile-icon"><Icon name="plus" size={20} /></span>
          <div class="grow"><h2>{t("pl.add_account")}</h2></div></header>
      </div>
      <section class="pane-card">
        <div class="choices">
          {kinds.map((k) => (
            <button class={`choice${k.id === kind ? " selected" : ""}`} onClick={() => setKind(k.id)} aria-pressed={k.id === kind}>
              <Tile icon={k.icon} size={28} />
              <span class="grow"><span class="choice-name">{k.name}</span><span class="muted small">{k.description}</span></span>
              <span class="pick">{k.id === kind && <Icon name="check" size={12} />}</span>
            </button>
          ))}
        </div>
        <label class="field"><span class="field-label">{t("pl.account_id")}</span>
          <TextInput value={id} onInput={setId} placeholder={kind.replace("ext:", "") + "-work"} mono autoFocus /></label>
        <div class="pane-actions">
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
  // id, label, the address it usually has
  ["openai", "OpenAI", "https://api.openai.com/v1"],
  ["openai-responses", "OpenAI Responses", "https://api.openai.com/v1"],
  ["anthropic", "Anthropic", "https://api.anthropic.com/v1"],
  ["google", "Google GenAI", "https://generativelanguage.googleapis.com/v1beta"],
];

/** A model API's settings, laid out like the provider forms people know (name, protocol, address, key, a model
 *  table that can be fetched from the endpoint). Edits the draft at `prefix` (`review.api` or `review.apis.<i>`). */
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
  // a model set before the list existed shows as its first row
  const rows: ApiModel[] = listed.length ? listed : model ? [{ id: model }] : [];
  const nextRowKey = useRef(1);
  const rowKeysRef = useRef<number[]>([]);
  while (rowKeysRef.current.length < rows.length) rowKeysRef.current.push(nextRowKey.current++);
  if (rowKeysRef.current.length > rows.length) rowKeysRef.current.length = rows.length;
  // the models in the draw and their weights: the pool, or else the one model set
  const pool = poolOf(draft, engine);
  const weightOf = (id: string) => pool.length ? pool.find((x) => x.model === id)?.weight ?? 0 : id === model && !!id ? 1 : 0;
  const drawn = rows.filter((r) => r.id && weightOf(r.id) > 0).map((r) => ({ model: r.id, weight: weightOf(r.id) }));
  const off = !engineOn(draft, engine);
  /** Write the table and the draw together: `draw` lists the models taking part. Only fall back to the first non-empty
   *  row on explicit deletion, never while a row ID is temporarily cleared during editing. */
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
  // a model picked from the endpoint's list goes into the table too, with its context length and name, and takes part
  const choose = (id: string, m?: ApiModel) => {
    const has = rows.some((r) => r.id === id);
    const list = has ? rows.map((r) => (r.id === id && m ? { ...r, context: r.context || m.context || 0, name: r.name || m.name || "" } : r))
      : [...rows, { id, context: m?.context || 0, name: m?.name || "" }];
    save(list, drawn.some((d) => d.model === id) ? drawn : [...drawn, { model: id, weight: 1 }]);
  };
  const key = field("key"), params = field("params");
  const keyName = secretName(`${prefix}.key`);
  const base = String(get("base_url") ?? "");
  const native = protocol === "google" || rows.some(r => /^(models\/)?gemini-/i.test(r.id))
    ? nativeGeminiBase(base) : undefined;
  const keyState = secretState(loaded, draft, cleared, keyName);
  // A manually entered /v1beta can still use the same explicit confirmation
  // as the shortcut, but only for the saved endpoint of this engine.
  const reuse = !get("key") && keyState === "moved" && protocol === "google" &&
    nativeGeminiBase(secretTarget(loaded.config, keyName)) === secretTarget(draft, keyName);
  const keep = !get("key") && (keyState === "saved" || reuse);
  const useNative = () => {
    if (!native && !reuse) return;
    edit(c => {
      allowNativeKey(c, keyName, keep);
      setPath(c, `${prefix}.protocol`, "google");
      if (native) setPath(c, `${prefix}.base_url`, native);
    });
    // Refresh discovery on explicit selection, never on every URL keystroke.
    setSyncVersion(n => n + 1);
  };
  return (
    <div class="api-form">
      <label class="field">
        <span class="field-label">{t("api.name")}<i class="req">*</i></span>
        <TextInput value={String(get("name") ?? "")} placeholder={defaultName} onInput={(v) => set("name", v)} />
      </label>
      <label class="field">
        <span class="field-label">{t("api.protocol")}<i class="req">*</i></span>
        <Select value={protocol} options={PROTOCOLS.map(([id, label]) => [id, label])} onChange={(v) => edit((c) => {
          if (v !== protocol) allowNativeKey(c, keyName, false);
          const base = String(getPath(c, `${prefix}.base_url`) ?? "").trim();
          setPath(c, `${prefix}.protocol`, v);
          // an address that was empty or another protocol's usual one follows the protocol
          if (!base || PROTOCOLS.some(([, , u]) => u === base.replace(/\/$/, ""))) setPath(c, `${prefix}.base_url`, PROTOCOLS.find(([id]) => id === v)![2]);
        })} />
        <span class="muted small">{t(protocol === "google" ? "api.google_help" : "api.protocol_help")}</span>
      </label>
      <label class="field">
        <span class="field-label">{t("api.base_url")}<i class="req">*</i></span>
        <TextInput mono value={base} placeholder={PROTOCOLS.find(([id]) => id === protocol)?.[2]} onInput={(v) => edit(c => {
          allowNativeKey(c, keyName, false);
          setPath(c, `${prefix}.base_url`, v);
        })} />
      </label>
      {native && <Note>
        <b>{t("api.native_title")}</b>
        <p>{t("api.native_help")}</p>
        <p class="mono small" style={{ overflowWrap: "anywhere" }}>{native}</p>
        <Button small onClick={useNative}>{t(keep ? "api.native_keep" : "api.native_switch")}</Button>
      </Note>}
      {syncVersion > 0 && protocol === "google" && base.trim().replace(/\/+$/, "").endsWith("/v1beta") &&
        <p class="muted small">{t("api.native_draft")}</p>}
      {key && <label class="field">
        <span class="field-label">{key.label}</span>
        <FieldInput f={key} value={get("key")} onChange={(v) => set("key", v)} secretName={keyName} />
      </label>}
      {reuse && <div><Button small onClick={useNative}>{t("api.native_reuse")}</Button></div>}

      <div class="api-models">
        <div class="api-models-head">
          <span class="field-label">{t("pool.title")}<i class="req">*</i> <span class="muted">{t("api.n_models", { n: rows.length })}</span></span>
          <InfoTip text={t("pool.help")} />
        </div>
        {rows.length > 0 && <div class="api-model-grid">
          <span class="muted small" title={t("pool.help")}>{t("pool.join")}</span>
          <span class="muted small">{t("api.model_id")}<i class="req">*</i></span>
          <span class="muted small" title={t("api.context_help")}>{t("api.context")}</span>
          <span class="muted small">{t("api.display")}</span>
          <span class="muted small">{t("pool.weight")}</span>
          <span class="muted small" title={t("pool.chance_help")}>{t("pool.chance")}</span>
          <span />
          {rows.map((r, i) => {
            const w = r.id ? weightOf(r.id) : 0;
            const on = w > 0;
            const sameIdElsewhere = rows.some((x, j) => j !== i && x.id === r.id);
            const put = (patch: Partial<ApiModel>) => {
              const list = rows.map((x, j) => (j === i ? { ...x, ...patch } : x));
              // a renamed model keeps its place in the draw, without renaming duplicate rows sharing the old ID
              const nextDraw = patch.id !== undefined
                ? (r.id && !sameIdElsewhere ? drawn.map((d) => (d.model === r.id ? { ...d, model: patch.id! } : d)) : drawn)
                : drawn;
              save(list, nextDraw);
            };
            const weigh = (n: number) => save(rows, on ? drawn.map((d) => (d.model === r.id ? { ...d, weight: n } : d)).filter((d) => d.weight > 0) : [...drawn, { model: r.id, weight: n }]);
            return <Fragment key={rowKeysRef.current[i]}>
              <input type="checkbox" checked={on} disabled={!r.id || (on && drawn.length === 1)} aria-label={t("pool.join")}
                title={on && drawn.length === 1 ? t("pool.last") : undefined}
                onChange={() => save(rows, on ? drawn.filter((d) => d.model !== r.id) : [...drawn, { model: r.id, weight: 1 }])} />
              <TextInput mono value={r.id} placeholder="model-id" onInput={(v) => put({ id: v })} />
              <TextInput type="number" value={r.context || ""} placeholder={t("api.auto")} onInput={(v) => put({ context: Number(v) || 0 })} />
              <TextInput value={r.name ?? ""} placeholder={r.id} onInput={(v) => put({ name: v })} />
              <WeightInput value={w} label={t("pool.weight")} disabled={!r.id} min={on && drawn.length === 1 ? 1 : 0} title={on && drawn.length === 1 ? t("pool.last") : undefined} onChange={weigh} />
              <span class={`pool-chance${on ? "" : " muted"}`} title={off ? t("pool.off") : t("pool.chance_help")}>{off || !on ? "—" : chanceOf(draft, engine, w)}</span>
              <ModelTest key={keyState} engine={engine} model={r.id} endpoint={getPath(draft, prefix)}>
                <button class="icon-btn" aria-label={t("btn.remove")} title={t("btn.remove")} onClick={() => {
                  rowKeysRef.current.splice(i, 1);
                  save(rows.filter((_, j) => j !== i), sameIdElsewhere ? drawn : drawn.filter((d) => d.model !== r.id), true);
                }}><Icon name="trash" /></button>
              </ModelTest>
            </Fragment>;
          })}
        </div>}
        <div class="api-models-add">
          <button class="link small api-add-model" onClick={() => edit((c) => setPath(c, `${prefix}.models`, [...rows, { id: "" }]))}><Icon name="plus" size={13} />{t("api.add_model")}</button>
          <div class="api-models-pick"><ModelPicker key={syncVersion} engine={engine} engineName={p.name} required value="" quiet onChange={choose} /></div>
        </div>
      </div>

      {params && <ApiParameters protocol={protocol} base={String(get("base_url") ?? "")}
        models={pool.length ? pool.filter((d) => d.weight > 0).map((d) => d.model) : [model]}
        raw={String(get("params") ?? "")} onChange={(value) => set("params", value)}>
        <label class="field">
        <span class="field-label">{params.label}</span>
        <FieldInput f={params} value={get("params")} onChange={(v) => set("params", v)} />
        {params.help && <InfoTip text={params.help} />}
        </label>
      </ApiParameters>}
    </div>
  );
}

function Rules({ engines }: { engines: Plugin[] }) {
  const { draft, edit } = useStore();
  const rules = draft.review.per_repo ?? [];
  const on = engines.filter((e) => engineOn(draft, e.id));
  const other = engines.find((e) => e.id !== on[0]?.id);
  // a rule added here gets the cursor in its repository field; rules already there on opening do not
  const [added, setAdded] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => { if (added) list.current?.querySelector<HTMLInputElement>(".rule:last-child input")?.focus(); }, [added]);
  return (
    <article class="pane">
      <div class="pane-hero">
        <header class="pane-head"><Tile icon="rules" size={40} />
          <div class="grow title-line"><h2>{t("pl.per_repo")}</h2><InfoTip text={t("pl.per_repo_help")} /></div></header>
      </div>
      <section class="pane-card">
        {/* say what happens now, not "None": every repository goes to the default engine; an example shows what a
            rule is for */}
        {rules.length === 0 && <p class="muted">{t("pl.rules_empty", { other: other?.name ?? "Codex" })}</p>}
        {rules.length > 0 && <div class="rules" ref={list}>
          {rules.map((r, i) => (
            <div class="rule">
              <TextInput value={r.repo} mono placeholder={t("pl.repo_pattern")} onInput={(v) => edit((c) => { c.review.per_repo[i].repo = v; })} />
              <Icon name="arrow-right" size={14} />
              <Select value={r.engine} options={engines.filter((e) => e.id === r.engine || engineOn(draft, e.id)).map((e) => [e.id, engineOn(draft, e.id) ? e.name : `${e.name} (${t("pl.disabled")})`])} onChange={(v) => edit((c) => { c.review.per_repo[i].engine = v; })} />
              <button class="icon-btn" aria-label={t("btn.remove")} onClick={() => edit((c) => { c.review.per_repo.splice(i, 1); })}><Icon name="trash" /></button>
            </div>
          ))}
        </div>}
        {rules.length > 0 && <p class="muted small">{t("pl.rules_rest")}</p>}
        <div class="pane-actions">
          <Button icon="plus" onClick={() => { setAdded((n) => n + 1); edit((c) => { (c.review.per_repo ??= []).push({ repo: "", engine: enabledEngines(c)[0] ?? "claude" }); }); }}>{t("pl.add_rule")}</Button>
        </div>
      </section>
    </article>
  );
}

function Third({ plugins }: { plugins: Plugin[] }) {
  return (
    <article class="pane">
      <div class="pane-hero">
        <header class="pane-head"><Tile icon="plugin" size={40} /><div class="grow"><h2>{t("pl.third")}</h2></div>
          <div class="pane-control"><Button icon="folder" onClick={() => api.open("plugins")}>{t("btn.open_folder")}</Button></div></header>
        <p class="pane-desc">{t("pl.third_help")}</p>
      </div>
      <section class="pane-card">
        {/* empty: say what a plugin could add and where to read how, instead of a bare "None" */}
        {plugins.length === 0 ? <Empty icon="puzzle" action={<Button kind="quiet" icon="external"
            onClick={() => api.url("https://github.com/larrygogo/nod/blob/main/docs/plugins.md")}>{t("pl.third_docs")}</Button>}>
            {t("pl.no_third_long")}</Empty> : (
          <div class="stack">
            {plugins.map((p) => p.kind === "invalid"
              ? <Note tone="bad"><b>{p.name}</b> · {t("pl.invalid")}: {p.error}</Note>
              : <div class="third-row"><Tile icon={p.icon} size={24} /><span class="grow">{p.name}</span>
                <span class="muted small">{t(p.kind === "forge" ? "pl.forges" : p.kind === "engine" ? "pl.engines" : "pl.channels")}</span></div>)}
          </div>
        )}
      </section>
    </article>
  );
}
