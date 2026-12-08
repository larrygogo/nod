// Types and calls shared with the Rust side (src-tauri/src/app.rs).
import { invoke } from "@tauri-apps/api/core";

export interface Status {
  state: "setup" | "paused" | "starting" | "idle" | "reviewing" | "error";
  title: string | null;
  error: string | null;
  action: string | null;
  last_poll: number;
  active: number;
}
export interface Finding { severity: string; title: string; path: string; line: number | null; introduced_by_pr: boolean }
export interface Row {
  account: string; platform: string; engine: string;
  key: string; title: string; url: string; author: string; status: string; pr_state: string; event: string | null;
  summary: string | null; findings: Finding[]; reasons: string[]; review_url: string | null; error: string | null; wait_until: number; wait_signin: boolean; running_engine?: string; running_model?: string; sha: string; head: string; action_msg: string; direct_busy: boolean; my_approvals: boolean;
  rounds: { sha: string; at: number; engine: string; summary: string; findings: Finding[]; event: string | null; url: string | null; comment_url: string | null; direct: boolean; withdrawn: boolean; model?: string; error?: string | null; tries?: number }[]; earlier_approved: boolean; commented: boolean; direct: boolean; ai_blocked?: boolean; always?: boolean; at: number;
}
export interface Overview {
  version: string; configured: boolean; status: Status; rows: Row[]; legacy: string[]; old_install: boolean; autostart: boolean;
}
export interface Check {
  id: string; name: string; ok: boolean; warn: boolean; detail: string; fix: string; action: string | null; account: string | null;
  /** an engine failure the backup engine takes over at review time (not installed, signed out) */
  fallback?: boolean;
}
export interface Field {
  key: string; label: string; kind: "text" | "password" | "number" | "bool" | "select";
  options: [string, string][]; placeholder: string; help: string; secret: boolean;
  /** works when left as it is; first-run setup folds it away */
  optional?: boolean;
}
export interface Plugin {
  id: string; kind: "forge" | "engine" | "notify" | "invalid"; name: string; description: string; icon: string;
  builtin: boolean; fields: Field[]; badges: { tone: "good" | "warn" | "info"; text: string }[]; help_url: string; error: string | null;
}
export interface Account { id: string; kind: string; url: string; enabled: boolean; token: string; settings?: Record<string, unknown> }
// The configuration is edited as JSON; the Rust side validates it. Only the parts the window touches are typed.
export interface Config {
  language: string;
  forges?: Account[];
  plugins?: Record<string, Record<string, unknown>>;
  review: Record<string, any> & { engines?: string[] | null; per_repo: { repo: string; engine: string }[] };
  scope: { repos: string[]; exclude_repos: string[]; authors?: string[]; exclude_authors?: string[]; team_requests: boolean };
  approve: { mode: string; repos: string[]; authors: string[]; exclude_repos: string[]; exclude_authors: string[]; always?: { repo: string; author: string }[] };
  daemon: { poll_seconds: number; refresh_seconds: number };
  notify: Record<string, any> & { channels: string[]; channel: string };
  [k: string]: unknown;
}
export interface GithubSession { signed_in: boolean; login: string; has_client_id: boolean }
export interface FeishuConnect { state: string; app_id: string; app_secret: string; domain: string; open_id: string; name: string; app_name: string; message: string }
export interface FeishuWho { app_name: string; recipient_name: string; problem: string }
export interface FeishuPoll { state: string; open_id: string; name: string; message: string }
export interface DeviceCode { device_code: string; user_code: string; verification_uri: string; interval: number; expires_in: number }
export interface GithubPoll { state: "pending" | "slow_down" | "done" | "expired" | "denied" | "failed"; interval: number; login: string; message: string }
export interface LoadedConfig { config: Config; secrets: Record<string, boolean>; error: string | null }

export const api = {
  overview: () => invoke<Overview>("overview"),
  config: () => invoke<LoadedConfig>("get_config"),
  save: (cfg: Config, clear: string[] = []) => invoke<string[]>("save_config", { cfg, clear }),
  catalog: (lang?: string) => invoke<Plugin[]>("catalog", { lang }),
  checkAll: (cfg: Config, live: boolean, clear: string[] = []) => invoke<Check[]>("check_tools", { cfg, live, clear }),
  /** An engine's model list: the last one kept (instant), or fetched now with the window's settings. */
  engineModelsCached: (engine: string) => invoke<ModelList | null>("engine_models_cached", { engine }),
  engineModels: (cfg: Config, engine: string, clear: string[] = []) => invoke<ModelList>("engine_models", { cfg, engine, clear }),
  checkPlugin: (cfg: Config, kind: string, id: string, clear: string[] = [], live = true) => invoke<Check[]>("check_plugin", { cfg, kind, id, clear, live }),
  testChannel: (cfg: Config, channel: string, clear: string[] = []) => invoke<string>("test_notification", { cfg, channel, clear }),
  fix: (action: string) => invoke<void>("fix", { action }),
  pause: (paused: boolean) => invoke<void>("set_paused", { paused }),
  restart: () => invoke<void>("restart_worker"),
  autostart: (on: boolean) => invoke<void>("set_autostart", { on }),
  /** `engine` (and `model`): review with that one first instead of one switched on at random. */
  track: (pr: string, again = false, engine = "", model = "") => invoke<string>("track_pr", { pr, again, engine: engine || null, model: model || null }),
  importOld: () => invoke<string[]>("import_old"),
  open: (which: "data" | "log" | "plugins") => invoke<void>("open_location", { which }),
  exportConfig: () => invoke<string>("export_config"),
  importConfig: (text: string) => invoke<string[]>("import_config", { text }),
  url: (url: string) => invoke<void>("open_url", { url }).catch(() => {}),
  githubSession: (account: Account) => invoke<GithubSession>("github_session", { account }),
  githubLoginStart: (account: Account) => invoke<DeviceCode>("github_login_start", { account }),
  githubLoginPoll: (account: Account, deviceCode: string) => invoke<GithubPoll>("github_login_poll", { account, deviceCode }),
  feishuConnectStart: () => invoke<DeviceCode>("feishu_connect_start"),
  feishuConnectPoll: (deviceCode: string) => invoke<FeishuConnect>("feishu_connect_poll", { deviceCode }),
  feishuWho: (cfg: Config, clear: string[]) => invoke<FeishuWho>("feishu_who", { cfg, clear }),
  feishuLoginStart: (cfg: Config, clear: string[]) => invoke<DeviceCode>("feishu_login_start", { cfg, clear }),
  feishuLoginPoll: (cfg: Config, clear: string[], deviceCode: string) => invoke<FeishuPoll>("feishu_login_poll", { cfg, clear, deviceCode }),
  githubLogout: (account: Account) => invoke<void>("github_logout", { account }),
  approve: (account: string, key: string, sha: string) => invoke<void>("approve_pr", { account, key, sha }),
  withdraw: (account: string, key: string) => invoke<void>("withdraw_approval", { account, key }),
  updateStatus: () => invoke<UpdateState>("update_status"),
  checkUpdate: () => invoke<UpdateState>("check_update"),
  installUpdate: () => invoke<void>("install_update"),
};

export type UpdateState = {
  current: string; available: string | null; notes: string | null; checked_at: number; error: string | null; installing: boolean;
};

/** The channels in effect (new list or the legacy single channel), like Notify::active in Rust. */
export function activeChannels(c: Config): string[] {
  if (c.notify.channels?.length) return c.notify.channels.filter((x) => x !== "none");
  return c.notify.channel && c.notify.channel !== "none" ? [c.notify.channel] : [];
}

/** An extra OpenAI-compatible endpoint ([[review.apis]]): the engine `api:<id>`. */
/** An engine's models as last fetched; `error` when the last refresh failed (the list is the one before). */
export interface ModelList { models: ApiModel[]; at: number; error?: string | null }

export interface ApiModel { id: string; context?: number; name?: string }
export interface ApiEndpoint { id: string; name: string; protocol: string; base_url: string; model: string; key: string; params: string; models?: ApiModel[] }

/** The engines switched on (src-tauri/src/config.rs enabled_engines). Each review takes one at random and, when it
 *  fails, the next. Settings never read from text have no list yet: Claude Code, as there. */
export function enabledEngines(c: Config): string[] {
  return Array.isArray(c.review.engines) ? c.review.engines : ["claude"];
}
export const engineOn = (c: Config, e: string) => enabledEngines(c).includes(e);

export function setEngineOn(c: Config, e: string, on: boolean) {
  const cur = enabledEngines(c).filter((x) => x !== e);
  c.review.engines = on ? [...cur, e] : cur;
}

/** The catalog with one engine per extra API endpoint, right after the built-in one: same fields, pointed at that
 *  endpoint's settings (`review.apis.<i>.…`), so every page names and configures them like any other engine. */
export function withApis(catalog: Plugin[], c: Config | null): Plugin[] {
  const base = catalog.find((p) => p.id === "api");
  if (!base || !c) return catalog;
  // the name is edited in the pane's title (apiNamePath), not as a field
  const main: Plugin = { ...base, name: c.review.api?.name || base.name };
  const extra = ((c.review.apis ?? []) as ApiEndpoint[]).map((a, i): Plugin => ({
    ...base, id: `api:${a.id}`, name: a.name || `${base.name} ${i + 2}`,
    fields: base.fields.map((f) => ({ ...f, key: f.key.replace(/^review\.api\./, `review.apis.${i}.`) })),
  }));
  const at = catalog.indexOf(base);
  return [...catalog.slice(0, at), main, ...extra, ...catalog.slice(at + 1)];
}

/** Where an API engine's name is kept: `review.api.name`, or `review.apis.<i>.name`; null for other engines. */
export function apiNamePath(c: Config, engine: string): string | null {
  if (engine === "api") return "review.api.name";
  const i = ((c.review.apis ?? []) as ApiEndpoint[]).findIndex((a) => `api:${a.id}` === engine);
  return i >= 0 ? `review.apis.${i}.name` : null;
}

/** The accounts in effect: [[forges]], or the implicit GitHub account of older configurations. */
export function accounts(c: Config): Account[] {
  return c.forges?.length ? c.forges : [{ id: "github", kind: "github", url: "", enabled: true, token: "" }];
}

/** Read / write a dotted path ("review.codex.model") in the config draft. */
export function getPath(o: any, path: string): any {
  return path.split(".").reduce((x, k) => (x == null ? undefined : x[k]), o);
}
export function setPath(o: any, path: string, v: unknown) {
  const parts = path.split(".");
  let x = o;
  for (const k of parts.slice(0, -1)) x = x[k] ??= {};
  x[parts[parts.length - 1]] = v;
}
