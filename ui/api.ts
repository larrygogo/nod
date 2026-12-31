// Types and calls shared with the Rust side (src-tauri/src/app.rs).
import { invoke } from "@tauri-apps/api/core";

// What the commands return: generated from the Rust types (src-tauri/src/bindings.rs), never written by hand.
export type {
  Overview, Status, Row, RoundView, Check, Plugin, Field, Badge, GithubSession, DeviceCode, GithubPoll, FeishuDeviceCode,
  FeishuConnect, FeishuPoll, FeishuWho, UpdateState, ModelList, ApiModel, ApiEndpoint, Avatar, PoolModel,
} from "./bindings";
export type { FindingView as Finding } from "./bindings";
import { engineAvatars } from "./icons";
import type {
  ApiEndpoint, Avatar, PoolModel, Check, DeviceCode, FeishuConnect, FeishuDeviceCode, FeishuPoll, FeishuWho, GithubPoll, GithubSession,
  ModelList, Overview, Plugin, Row, UpdateState, FeedbackView, FeedbackRequest, Lesson, LinkedPreview,
} from "./bindings";

export interface Account { id: string; kind: string; url: string; enabled: boolean; token: string; settings?: Record<string, unknown> }
export interface ReviewProfile {
  id: string;
  name: string;
  description?: string;
  repos?: string[];
  mode: "single" | "smart" | "multi";
  followup?: "off" | "same_targeted" | "other_targeted" | "dual_full";
  callers?: "off" | "observe" | "on" | "required";
  deletion_checks?: boolean;
  smart?: { files: number; changed_lines: number; modules: number };
  context_lines?: number;
  engine?: string;
  preferred_models?: Record<string, { engine: string; model: string }>;
  timeout_min?: number;
  max_requests?: number;
  recheck_timeout_seconds?: number;
  max_children?: number;
  parallel_per_pr?: number;
  max_replans?: number;
  approve_mode?: "" | "auto" | "never";
}
// The configuration is edited as JSON; the Rust side validates it. Only the parts the window touches are typed.
export interface Config {
  _geminiNative?: string[];
  language: string;
  forges?: Account[];
  plugins?: Record<string, Record<string, unknown>>;
  review: Record<string, any> & { debug?: boolean; engines?: string[] | null; per_repo: { repo: string; engine: string }[] };
  review_profiles?: ReviewProfile[];
  default_profile?: string;
  scope: { repos: string[]; exclude_repos: string[]; authors?: string[]; exclude_authors?: string[]; team_requests: boolean };
  approve: { mode: string; repos: string[]; authors: string[]; exclude_repos: string[]; exclude_authors: string[]; always?: { repo: string; author: string }[] };
  daemon: { poll_seconds: number; refresh_seconds: number };
  notify: Record<string, any> & { channels: string[]; channel: string };
  [k: string]: unknown;
}
export interface LoadedConfig { config: Config; secrets: Record<string, boolean>; error: string | null }

export const api = {
  overview: (knownRevision?: string) => invoke<Overview>("overview", { knownRevision }),
  authorAvatar: (account: string, author: string) => invoke<string | null>("author_avatar", { account, author }),
  reviewDetail: (account: string, key: string) => invoke<Row>("review_detail", { account, key }),
  linkedReview: (account: string, links: string[], fields: string[], version: string) =>
    invoke<LinkedPreview>("linked_review", {account, links, fields, version}),
  linkedReceipt: (ticket: string) => invoke<string | null>("linked_receipt", {ticket}),
  releaseLinked: (account:string, key:string, id:string) => invoke<string>("release_linked", {account,key,id}),
  previewReviewRules: (profile: { packs: Record<string, string>; rules: unknown[] }, path: string, sample: string) =>
    invoke<[string, string, string][] | null>("preview_review_rules", { profile, path, sample }),
  feedback: (request: FeedbackRequest) => invoke<FeedbackView>("review_feedback", { request }),
  lessons: (account: string, repo: string) => invoke<Lesson[]>("review_lessons", { account, repo }),
  revokeLesson: (account: string, repo: string, event: string) => invoke<void>("revoke_lesson", { account, repo, event }),
  config: () => invoke<LoadedConfig>("get_config"),
  save: (cfg: Config, clear: string[] = []) => invoke<string[]>("save_config", { cfg, clear }),
  catalog: (lang?: string) => invoke<Plugin[]>("catalog", { lang }),
  checkAll: (cfg: Config, live: boolean, clear: string[] = []) => invoke<Check[]>("check_tools", { cfg, live, clear }),
  /** An engine's model list: the last one kept (instant), or fetched now with the window's settings. */
  engineModelsCached: (engine: string) => invoke<ModelList | null>("engine_models_cached", { engine }),
  engineModels: (cfg: Config, engine: string, clear: string[] = []) => invoke<ModelList>("engine_models", { cfg, engine, clear }),
  testModel: (cfg: Config, engine: string, model: string, clear: string[]) => invoke<void>("test_model", { cfg, engine, model, clear }),
  checkPlugin: (cfg: Config, kind: string, id: string, clear: string[] = [], live = true) => invoke<Check[]>("check_plugin", { cfg, kind, id, clear, live }),
  testChannel: (cfg: Config, channel: string, clear: string[] = []) => invoke<string>("test_notification", { cfg, channel, clear }),
  fix: (action: string) => invoke<void>("fix", { action }),
  pause: (paused: boolean) => invoke<void>("set_paused", { paused }),
  restart: () => invoke<void>("restart_worker"),
  autostart: (on: boolean) => invoke<void>("set_autostart", { on }),
  /** `engine` (and `model`): review with that one first instead of one switched on at random. */
  track: (pr: string, again = false, engine = "", model = "", account?: string) => invoke<string>("track_pr", { pr, again, engine: engine || null, model: model || null, account }),
  importOld: () => invoke<string[]>("import_old"),
  open: (which: "data" | "log" | "plugins") => invoke<void>("open_location", { which }),
  exportConfig: () => invoke<string>("export_config"),
  importConfig: (text: string) => invoke<string[]>("import_config", { text }),
  url: (url: string) => invoke<void>("open_url", { url }).catch(() => {}),
  githubSession: (account: Account) => invoke<GithubSession>("github_session", { account }),
  githubLoginStart: (account: Account) => invoke<DeviceCode>("github_login_start", { account }),
  githubLoginPoll: (account: Account, deviceCode: string) => invoke<GithubPoll>("github_login_poll", { account, deviceCode }),
  feishuConnectStart: () => invoke<FeishuDeviceCode>("feishu_connect_start"),
  feishuConnectPoll: (deviceCode: string) => invoke<FeishuConnect>("feishu_connect_poll", { deviceCode }),
  feishuWho: (cfg: Config, clear: string[]) => invoke<FeishuWho>("feishu_who", { cfg, clear }),
  feishuLoginStart: (cfg: Config, clear: string[]) => invoke<FeishuDeviceCode>("feishu_login_start", { cfg, clear }),
  feishuLoginPoll: (cfg: Config, clear: string[], deviceCode: string) => invoke<FeishuPoll>("feishu_login_poll", { cfg, clear, deviceCode }),
  githubLogout: (account: Account) => invoke<void>("github_logout", { account }),
  approve: (account: string, key: string, sha: string) => invoke<void>("approve_pr", { account, key, sha }),
  withdraw: (account: string, key: string) => invoke<void>("withdraw_approval", { account, key }),
  resolveDelivery: (account: string, key: string, id: string, resume: boolean) =>
    invoke<void>("resolve_delivery", { account, key, id, resume }),
  updateStatus: () => invoke<UpdateState>("update_status"),
  checkUpdate: () => invoke<UpdateState>("check_update"),
  installUpdate: () => invoke<void>("install_update"),
};

/** The channels in effect (new list or the legacy single channel), like Notify::active in Rust. */
export function activeChannels(c: Config): string[] {
  if (c.notify.channels?.length) return c.notify.channels.filter((x) => x !== "none");
  return c.notify.channel && c.notify.channel !== "none" ? [c.notify.channel] : [];
}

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
  // An API engine the user named shows its initial instead of the shared plug, so two of them (a relay and a proxy,
  // say) are told apart in the engine table, the chain and the plugin list; unnamed ones keep the plug.
  // One given a picture of its own (avatar) shows that everywhere instead.
  engineAvatars.clear();
  const mark = (engine: string, a: ApiEndpoint | undefined, name: string) => {
    if (a && hasAvatar(a.avatar)) { engineAvatars.set(engine, { avatar: a.avatar!, name }); return `avatar:${engine}`; }
    return a?.name?.trim() ? `letter:${Array.from(a.name.trim())[0].toUpperCase()}` : base.icon;
  };
  const mainName = c.review.api?.name || base.name;
  const main: Plugin = { ...base, name: mainName, icon: mark("api", c.review.api as ApiEndpoint | undefined, mainName) };
  const extra = ((c.review.apis ?? []) as ApiEndpoint[]).map((a, i): Plugin => ({
    ...base, id: `api:${a.id}`, name: a.name || `${base.name} ${i + 2}`, icon: mark(`api:${a.id}`, a, a.name || `${base.name} ${i + 2}`),
    fields: base.fields.map((f) => ({ ...f, key: f.key.replace(/^review\.api\./, `review.apis.${i}.`) })),
  }));
  const at = catalog.indexOf(base);
  return [...catalog.slice(0, at), main, ...extra, ...catalog.slice(at + 1)];
}

/** Whether a picture was made (an image, text or a colour picked); an empty one is the same as none. */
export const hasAvatar = (a: Avatar | null | undefined) => !!a && !!(a.image || a.text?.trim() || a.color || a.style);

/** The models of `engine` in the draw and their weights, as the settings list them (`review.pool.<engine>`); empty =
 *  only the model the engine is set to use (src-tauri/src/reviewer/draw.rs). */
export function poolOf(c: Config, engine: string): PoolModel[] {
  return ((c.review.pool ?? {})[engine] ?? []) as PoolModel[];
}

/** Set the models of `engine` in the draw. The engine's own model setting follows the first one with a weight, so
 *  its self-test and older versions use a model that takes part. */
export function setPool(c: Config, engine: string, list: PoolModel[], modelPath: string | null) {
  const pool = { ...(c.review.pool ?? {}) };
  if (list.length) pool[engine] = list; else delete pool[engine];
  c.review.pool = pool;
  const first = list.find((m) => m.weight > 0);
  if (modelPath && first) setPath(c, modelPath, first.model);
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
