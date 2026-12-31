// Generated from the Rust types (src-tauri/src/bindings.rs). Do not edit: run
// `NOD_WRITE_BINDINGS=1 cargo test bindings` in src-tauri after changing them.

export type Overview = { revision: string, version: string, configured: boolean, status: Status, rows: Array<Row>, legacy: Array<string>, old_install: boolean, autostart: boolean, };

export type Status = {
/**
 * setup | paused | starting | idle | reviewing | error
 */
state: "setup" | "paused" | "starting" | "idle" | "reviewing" | "error",
/**
 * For "error": a plain explanation, the technical detail, and what the fix button does (see doctor::FIX_*).
 */
title: string | null, error: string | null, action: string | null, last_poll: number, active: number, };

export type DeliveryCheck = { id: string, head: string, event: string, };

export type TaskNote = {
/**
 * A short name from the lead. Empty for the fixed checks.
 */
title: string, focus: string,
/**
 * How many files it covers, and the first of them.
 */
count: number, files: Array<string>, result: string, };

export type ExecutionTask = { task: string, attempt: number, state: string, engine: string, model: string, requests: number,
/**
 * None for reviews from before Nod kept it.
 */
note: TaskNote | null, };

export type ExecutionView = { tasks: Array<ExecutionTask>, phases: Array<ExecutionTask>, started: number, requests: number, limit: number, attempts: number, interrupted: number, deadline: number, active: boolean, };

export type Row = {
/**
 * Code-host account id and its kind (github, gitee, …).
 */
account: string, platform: string,
/**
 * Engine that produced the verdict.
 */
engine: string, key: string, title: string, url: string, author: string, status: string,
/**
 * The pull request itself, apart from Nod's review: open | draft | merged | closed ("" = not known yet).
 */
pr_state: string, event: string | null, summary: string | null, findings: Array<FindingView>, reasons: Array<string>, review_url: string | null, error: string | null,
/**
 * While reviewing: the engine at it and its model ("" = the engine's own default).
 */
running_engine: string, running_model: string,
/**
 * A retry waits for the engine's quota until this time (unix seconds); 0 = not waiting for quota.
 */
wait_until: number,
/**
 * An interrupted review continues by itself at this time (unix seconds); 0 = no such pause.
 */
retry_at: number,
/**
 * While waiting: the engine cannot run (signed out, not installed) rather than out of quota.
 */
wait_signin: boolean,
/**
 * The commit this record is about (short), and in full (what "Approve" in the window approves).
 */
sha: string, head: string,
/**
 * The outcome of the last "Approve now" (an error, or why it was refused), and whether one is running.
 */
action_msg: string, direct_busy: boolean,
/**
 * Approvals Nod gave on this PR (its own or "Approve now") that "Withdraw approval" can dismiss.
 */
my_approvals: boolean,
/**
 * Every review of this PR, newest first.
 */
rounds: Array<RoundView>,
/**
 * This commit was not approved, but an earlier approval of yours (Nod's, or "Approve now") still counts on the
 * code host, so the PR can be merged on it.
 */
earlier_approved: boolean,
/**
 * The comments for this commit are on GitHub (posted while the approval waited for CI).
 */
commented: boolean,
/**
 * The approval on record is yours by hand ("Approve now"), after Nod itself did not approve: its reasons are why
 * Nod held back, not why the PR is unapproved.
 */
direct: boolean,
/**
 * The AI verdict itself blocked approval (high/medium PR finding, not recommended, or unable), as opposed to
 * policy/allowlist/CI rules alone.
 */
ai_blocked: boolean,
/**
 * On an "always approve" rule as the config stands now: approving it is the rule, not overruling the AI.
 */
always: boolean, at: number, queued_at: number, has_summary: boolean, delivery_checks: Array<DeliveryCheck>, execution: ExecutionView | null, checks: Array<string>, disputed: boolean, manual_review: boolean, native_gemini_required: Array<string>, linked: LinkedReview | null, linked_members: Array<[string, string, Array<ContractFact>]>, };

export type LinkedMember = { key: string, head: string, base: string, base_sha: string, author: string, };

export type LinkedPlan = { account: string, policy: string, fields: Array<string>, criteria: Array<string>, members: Array<LinkedMember>, };

export type LinkedReview = { id: string, plan: LinkedPlan, state: string, facts: Array<ContractFact>, edges: Array<ContractEdge>, };

export type ContractFact = { field: string, path: string, line: number, types: Array<string>, previous: Array<string>, changed: boolean, };

export type ContractEdge = { field: string, consumer: string, result: string, order: string, };

export type LinkedPreview = { plan: LinkedPlan, issues: Array<string>, version: string, ticket: string, };

export type FeedbackView = { account: string, key: string, run: string, head: string, issue: string, event: string, label: string, evidence: string, guidance: string, expires: number, eligible: boolean, similar_prs: number, regression: boolean, };

export type FeedbackRequest = { account: string, key: string, run: string, head: string, issue: string, prev: string, event: string, action: string, note: string, };

export type Lesson = { event: string, key: string, guidance: string, expires: number, };

export type FindingView = { feedback: FeedbackView | null, issue_id: string, status: string, severity: string, title: string, body?: string, verification?: string, path: string, line: number, introduced_by_pr: boolean,
/**
 * Task names of the checks that reported it, in a split review.
 */
found_by: Array<string>, };

export type RoundView = {
/**
 * The local run id used to attach the task journal to this round detail.
 */
run_id: string,
/**
 * The commit, short.
 */
sha: string, at: number, engine: string, summary: string,
/**
 * Advisory checks for this run, included only when the detail view needs them.
 */
verification_notes?: Array<string>, event: string | null, url: string | null, comment_url: string | null, direct: boolean, withdrawn: boolean, model: string, error: string | null, tries: number, findings: Array<FindingView>,
/**
 * Input tokens of the review, how many of them came from the endpoint's prompt cache, and its output tokens; none
 * = not known.
 */
input_tokens: number | null, duration_s: number | null, cached_tokens: number | null, output_tokens: number | null, partial_usage: boolean, has_summary: boolean, comments_pending: boolean, current: boolean,
/**
 * Task and Agent records for this round. Loaded by the detailed review command.
 */
execution: ExecutionView | null, };

export type Check = { id: string, name: string, ok: boolean,
/**
 * not fatal
 */
warn: boolean, detail: string, fix: string, action: string | null,
/**
 * The code-host account the check is about (several accounts can be checked at once).
 */
account: string | null,
/**
 * An engine failure of the kind the backup engine takes over at review time (not installed, signed out: what
 * `reviewer::classify` calls Unavailable). Any other failure ends the review without trying the backup, so the
 * window must not promise it.
 */
fallback: boolean, };

export type Plugin = {
/**
 * `github`, `codex`, `feishu`, `ext:<name>` …
 */
id: string,
/**
 * forge | engine | notify (`invalid`: a third-party plugin whose plugin.toml cannot be read)
 */
kind: "forge" | "engine" | "notify" | "invalid", name: string, description: string,
/**
 * Icon name the window knows (brand or generic).
 */
icon: string, builtin: boolean, fields: Array<Field>, badges: Array<Badge>,
/**
 * Setup guide.
 */
help_url: string,
/**
 * Could not be loaded (external plugins).
 */
error: string | null, };

export type Field = {
/**
 * Config path for engines and channels (`review.codex.model`); a field of the account for code hosts (`url`).
 */
key: string, label: string,
/**
 * text | password | number | bool | select
 */
kind: "text" | "password" | "number" | "bool" | "select", options: Array<[string, string]>, placeholder: string, help: string,
/**
 * Stored in the system keychain; the window never receives the value.
 */
secret: boolean,
/**
 * Works when left as it is (detected or defaulted): first-run setup folds it away.
 */
optional: boolean, };

export type Badge = {
/**
 * good | warn | info
 */
tone: "good" | "warn" | "info", text: string, };

export type GithubSession = { signed_in: boolean, login: string,
/**
 * The account has an OAuth App client ID (its own, or Nod's).
 */
has_client_id: boolean, };

export type DeviceCode = { device_code: string, user_code: string, verification_uri: string,
/**
 * Seconds to wait between polls.
 */
interval: number, expires_in: number, };

export type GithubPoll = { state: "pending" | "slow_down" | "done" | "expired" | "denied" | "failed", interval: number, login: string, message: string, };

export type FeishuDeviceCode = { device_code: string, user_code: string,
/**
 * The page to open: the code is already filled in.
 */
verification_uri: string, interval: number, expires_in: number, };

export type FeishuConnect = { state: string, app_id: string, app_secret: string, domain: string, open_id: string, name: string,
/**
 * the app's name, from its bot
 */
app_name: string, message: string, };

export type FeishuPoll = { state: string, open_id: string, name: string, message: string, };

export type FeishuWho = {
/**
 * the app's name; empty when it cannot be read
 */
app_name: string,
/**
 * the recipient's name; empty when the app may not read it
 */
recipient_name: string,
/**
 * why the app cannot be used, when its token is refused (a wrong secret, a deleted app)
 */
problem: string, };

export type UpdateState = {
/**
 * This build's version.
 */
current: string,
/**
 * A newer version on GitHub, if one was found.
 */
available: string | null,
/**
 * Its release notes (from the CHANGELOG).
 */
notes: string | null,
/**
 * Last successful check (unix seconds; 0 = not yet).
 */
checked_at: number,
/**
 * The last check's error, if it failed (offline, GitHub unreachable).
 */
error: string | null,
/**
 * Downloading / installing right now.
 */
installing: boolean, };

export type ModelList = { models: Array<ApiModel>,
/**
 * When the list was fetched (seconds since the epoch).
 */
at: number,
/**
 * Why the last refresh failed, when it did (the list is then the one before).
 */
error?: string | null, };

export type ApiModel = { id: string,
/**
 * Context length in tokens; 0 = not known (the engine finds out by itself).
 */
context?: number,
/**
 * What the window shows; empty = the id.
 */
name?: string, };

export type ApiEndpoint = {
/**
 * For an endpoint in `review.apis`: its engine is `api:<id>`. Empty for `review.api` itself.
 */
id?: string,
/**
 * What the window calls it; empty = "OpenAI-compatible API".
 */
name?: string,
/**
 * The wire protocol, one of API_PROTOCOLS: "openai" (chat completions), "openai-responses", "anthropic"
 * (Messages) or "google" (Gemini generateContent).
 */
protocol: string, base_url: string, model: string,
/**
 * Stored in the system keychain; only kept here when the keychain is unavailable.
 */
key: string,
/**
 * A JSON object merged into every request (`{"temperature": 0.2, "top_p": 0.9}`); a `null` value takes a
 * default out (`{"temperature": null}`). Empty: the defaults alone.
 */
params: string,
/**
 * The endpoint's models as listed in the window; `model` is the one that reviews.
 */
models?: Array<ApiModel>,
/**
 * How the window draws it; none = its initial (or the plug, unnamed).
 */
avatar?: Avatar | null, };

export type Avatar = {
/**
 * Up to two characters; empty = the engine's initial.
 */
text?: string,
/**
 * "solid" (white text on the colour) or "outline" (coloured text and ring).
 */
style?: string,
/**
 * A colour of the window's palette, by name ("blue", "g-ocean", …).
 */
color?: string,
/**
 * A small picture (a data: URL, at most 96 px), drawn instead of the text.
 */
image?: string, };

export type PoolModel = {
/**
 * Empty = the engine's own default model.
 */
model: string, weight: number, };
