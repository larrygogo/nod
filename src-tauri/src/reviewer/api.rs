//! Any OpenAI-compatible chat completions API (OpenAI, DeepSeek, Qwen/DashScope, OpenRouter, Ollama, LM Studio, …).
//!
//! The message carries the diff stat, the commit list and as many whole files of the diff as fit. The model also gets
//! read-only tools on the checkout (`api_tools`: get_diff, read_file, list_dir, search) and fetches the rest itself;
//! Nod runs them inside the checkout only, nothing is written or executed. An endpoint that rejects tools gets the
//! diff alone. Either way, changed files whose diff the model did not see are recorded in the verdict
//! (`meta.unseen`), and `review::decide` does not approve a review that did not see the whole change.
//!
//! There is no size setting. A review assumes the model's context has room for everything ([`OPEN_WINDOW`]; for a
//! model loaded in a local Ollama, the context it was loaded with) and learns otherwise from the endpoint: a request
//! refused as too long, or a local reply that counted far fewer prompt tokens than were sent (Ollama cuts a long prompt
//! silently), narrows the window and the request is sent again. To stay inside the window, the oldest tool results
//! are taken out of the conversation first (code read before diffs), then the diffs in the first message. What was
//! learned is kept for the next review of the same endpoint and model. The only limit on a review is its time
//! (`review.timeout_min`): past it the tools are withdrawn and the model is asked for its verdict.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use super::api_stream;
use super::api_tools::{
    covered, is_low_value, is_priority_path, is_secondary_path, opaque_section, pack, result_max,
    FileDiff, Tools,
};
use super::{verdict_from_text, Engine};
use crate::config::Config;
use crate::forge::Pr;
use crate::http_client::agent;
use crate::review::{build_prompt_with, trace, Verdict};

pub struct Api;

// Remember only rejected defaults for this process. User overrides always win.
type ParameterScope = (String, String, String, &'static str);

fn rejected_defaults() -> &'static Mutex<std::collections::HashSet<ParameterScope>> {
    static CACHE: OnceLock<Mutex<std::collections::HashSet<ParameterScope>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

// A protocol restriction needs a settings change. Never redirect a saved
// credential or the review payload to an address supplied in an error.
pub(crate) fn native_gemini_hint(
    a: &crate::config::ApiEngine,
    code: u16,
    text: &str,
) -> Option<&'static str> {
    if code == 405 && a.protocol == "google" && a.base_url.trim_end_matches('/').ends_with("/v1") {
        return Some("api.gemini_route");
    }
    if code == 400 {
        let text = text.to_ascii_lowercase();
        if text.contains("restricted to native agy harness protocols") && text.contains("/v1beta") {
            if a.protocol == "google" && a.base_url.trim_end_matches('/').ends_with("/v1beta") {
                return Some("api.gemini_relay_rejected");
            }
            return Some("api.native_gemini");
        }
    }
    None
}

// OpenAI-compatible relays can reject function tools with the default
// `reasoning_effort` on Chat Completions and ask callers to use /v1/responses.
pub(crate) fn openai_responses_hint(
    a: &crate::config::ApiEngine,
    code: u16,
    text: &str,
) -> Option<&'static str> {
    if !matches!(code, 400 | 422) || !matches!(a.protocol.as_str(), "" | "openai") {
        return None;
    }
    let parsed = serde_json::from_str::<Value>(text).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| v["error"]["message"].as_str())
        .unwrap_or(text)
        .to_ascii_lowercase();
    let param = parsed
        .as_ref()
        .and_then(|v| v["error"]["param"].as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mentions_effort = param == "reasoning_effort" || message.contains("reasoning_effort");
    let mentions_tools_or_responses = message.contains("function tools")
        || message.contains("tools conflict")
        || message.contains("/v1/responses")
        || message.contains("responses");
    (mentions_effort && mentions_tools_or_responses).then_some("api.openai_responses")
}

#[derive(Debug)]
struct NativeProtocolError(String);

impl std::fmt::Display for NativeProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NativeProtocolError {}

fn native_protocol_error(cfg: &Config, code: u16, hint: &str) -> anyhow::Error {
    let api = &cfg.review.api;
    let engine = if api.id.is_empty() {
        "api".to_owned()
    } else {
        format!("api:{}", api.id)
    };
    if let Some(failures) = cfg.task.as_ref().and_then(|t| t.protocols()) {
        failures.reject(&engine, &api.model);
    }
    anyhow::Error::new(NativeProtocolError(format!(
        "HTTP {code} · {}",
        crate::i18n::t(&cfg.language, hint)
    )))
}

fn rejects_tools(text: &str) -> bool {
    let text = text.to_lowercase();
    let message = serde_json::from_str::<Value>(&text).unwrap_or_default();
    let reason = message["error"]["message"].as_str().unwrap_or(&text);
    let param = message["error"]["param"].as_str();
    [
        "no tools",
        "does not support tools",
        "doesn't support tools",
        "tools not supported",
        "tools are not supported",
        "unsupported tools",
        "unsupported parameter: 'tools'",
        "unrecognized request argument supplied: tools",
        "function calling is not supported",
        "不支持工具",
    ]
    .iter()
    .any(|s| reason.contains(s))
        || (param == Some("tools")
            && (reason.contains("unsupported") || reason.contains("not supported")))
}

/// The size of the model's context, in bytes of the request, until the endpoint shows otherwise: about 256k tokens,
/// more than most models take, so in practice no limit.
pub const OPEN_WINDOW: usize = 1024 * 1024;
/// Bytes per token when a token count is turned into bytes (real text and code run 3–4).
const BYTES_PER_TOKEN: usize = 3;
/// Local servers such as Ollama may silently truncate prompts. Remote usage counts
/// vary with tokenization and gateway accounting, even for complete prompts.
const CUT_RATIO: usize = 6;
/// Below this many bytes sent a cut prompt is not looked for.
const CUT_MIN: usize = 12 * 1024;

fn suspect_truncation(url: &str, sent: usize, tokens: usize) -> bool {
    tokens > 0 && sent > CUT_MIN && sent > tokens.saturating_mul(CUT_RATIO) && is_local(url)
}

/// A window smaller than this cannot hold a review.
const MIN_WINDOW: usize = 2 * 1024;
/// The window narrows at most this many times in one review.
const MAX_NARROW: usize = 12;
/// Turns in a row in which the model only asked again for what it already got, before it is asked for its verdict.
const STALE_TURNS: usize = 3;
/// Maximum number of follow-up nudges when a model submits a verdict while unseen non-minor diffs remain and
/// plenty of review time is still left.
const MAX_CONTINUE_NUDGES: usize = 2;
/// How many unseen files to list in a reminder or follow-up nudge.
const UNSEEN_HINT_MAX: usize = 24;
/// Multi-pass batch review: at most this many module batches per PR so a giant PR stays bounded in time and cost.
const MAX_BATCHES: usize = 12;
/// Minimum leftover non-minor diff bytes (or file count) that justifies splitting into module-grouped review passes
/// instead of forcing one conversation to page through everything with `get_diff`.
const BATCH_MIN_LEFTOVER_FILES: usize = 8;
const BATCH_MIN_LEFTOVER_BYTES: usize = 256 * 1024;
/// Only split into multi-pass module batches when the pending diff exceeds this multiple of a single message's diff
/// room (so moderate PRs that fit in ~1–2 windows keep one continuous conversation and prompt cache).
const BATCH_MIN_OVERFLOW_NUM: usize = 3;
const BATCH_MIN_OVERFLOW_DEN: usize = 2;
/// Only enable multi-pass batching when the model's context window is at least this size (smaller windows are
/// typically local models or tight-window tests where single-conversation eviction handles paging).
const BATCH_MIN_WINDOW: usize = 512 * 1024;
/// Target diff payload per batch as a fraction of the message room, leaving space for tool lookups inside each batch.
const BATCH_ROOM_NUM: usize = 7;
const BATCH_ROOM_DEN: usize = 10;
/// Once the model has had several tool exchanges, ask it to batch remaining
/// questions. The tools stay available for follow-up evidence.
const BATCH_REMINDER_TURN: usize = 5;
/// After delivery of the entire assigned diff, allow a second round of
/// focused lookups after the batching reminder, then request a verdict.
const CHILD_CONTEXT_TURNS: usize = 2 * BATCH_REMINDER_TURN;
/// What a short answer to a call that was not run takes (the message around the text).
const SHORT_ANSWER: usize = 320;
/// Room kept beside a tool result for the messages around it (the "not run" answers of the same turn).
const ROOM_SLACK: usize = 1024;
/// The model's names for the files left out of the message are listed up to this many.
const LIST_MAX: usize = 200;
/// Room made at once is enough for about this many turns like the ones so far. Taking out one old result per turn
/// changes the start of every request, so the endpoint's prompt cache never matches and each turn is paid in full;
/// a cut changes the start once, and the turns after it only add to the end. The share of a review the cache can
/// serve grows with the turns between two cuts.
const TURNS_PER_CUT: usize = 30;
/// A cut keeps at least this share (of 10) of the room, so the model does not lose most of what it read at once.
const KEEP_MIN: usize = 4;
const SYSTEM: &str = "You are a meticulous code reviewer. Your final reply is a single JSON object and nothing else.";

#[cfg(test)]
thread_local! {
    /// Tests: the window a review starts with (0 = as in production).
    pub static START_WINDOW: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The prompt's line about tools when the model has none (also used by external plugins that see only the diff).
pub fn tools(lang: &str) -> &'static str {
    if lang == "en" {
        "You have no tools and cannot open any file. The diff stat, the commits and the diff are included at the end of this message instead of the files listed below."
    } else {
        "你没有任何工具，无法打开文件。下面列出的那些文件的内容（改动文件列表、提交列表和 diff）已经附在这条消息末尾。"
    }
}

/// The prompt's line about tools when the model has the read-only tools.
pub fn tools_on(lang: &str) -> &'static str {
    if lang == "en" {
        "You cannot open the paths below directly. Instead you have read-only tools on this PR's checkout, with paths relative to the repository root: get_diff (one file via `path`, or several small files at once via `paths`), read_file, list_dir and search. The diff stat, the commits and as much of the diff as fits are at the end of this message; fetch every diff marked as not included with get_diff (batching small files via `paths` and parallel tool calls) before you conclude. In a long conversation older tool results may be taken out to fit your context, so note what you find as you go. The tools cannot change or run anything."
    } else {
        "你不能直接打开下面提到的路径，但可以用只读工具访问这个 PR 的检出（路径相对仓库根目录）：get_diff 取改动文件 diff（传 `path` 取单个文件，或传 `paths` 数组一次批量取多个小文件），read_file 读文件，list_dir 列目录，search 搜索。改动文件列表、提交列表和放得下的 diff 已经附在消息末尾；标明没有附上的文件，下结论前要用 get_diff 批量取来看（小文件放进 `paths` 并在同一轮并行调用）。对话长了，较早的工具结果可能会被移出对话以放进你的上下文，所以边看边记下发现。工具不能修改或执行任何东西。"
    }
}

/// Whether `url` points at this machine, or at the usual port of a local model server (Ollama 11434, LM Studio 1234).
pub fn is_local(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |x| x.1);
    let hostport = rest.split(['/', '?']).next().unwrap_or("");
    let hostport = hostport.rsplit_once('@').map_or(hostport, |x| x.1);
    let (host, port) = match hostport.strip_prefix('[') {
        Some(h) => {
            let (h, p) = h.split_once(']').unwrap_or((h, ""));
            (h, p.trim_start_matches(':'))
        }
        None => hostport.rsplit_once(':').unwrap_or((hostport, "")),
    };
    let host = host.to_lowercase();
    host == "localhost"
        || host.starts_with("127.")
        || host == "::1"
        || host == "0.0.0.0"
        || host == "host.docker.internal"
        || port == "11434"
        || port == "1234"
}

/// Windows learned from earlier reviews, per (base URL, model).
fn learned() -> &'static Mutex<HashMap<(String, String), usize>> {
    static L: OnceLock<Mutex<HashMap<(String, String), usize>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

fn endpoint(cfg: &Config) -> (String, String) {
    (
        cfg.review.api.base_url.trim_end_matches('/').to_string(),
        cfg.review.api.model.clone(),
    )
}

/// The key of [`learned`]. Tests run in parallel and their fake servers can get a port another test's server had:
/// what one test learned must not reach another.
fn learned_key(cfg: &Config) -> (String, String) {
    #[allow(unused_mut)]
    let mut k = endpoint(cfg);
    #[cfg(test)]
    k.0.push_str(&format!("#{:?}", std::thread::current().id()));
    k
}

/// The window a review starts with: what an earlier review learned, else the context a local Ollama loaded the
/// model with, else [`OPEN_WINDOW`].
fn start_window(cfg: &Config) -> usize {
    #[cfg(test)]
    {
        let w = START_WINDOW.with(|w| w.get());
        if w > 0 {
            return w;
        }
    }
    if let Some(&w) = learned().lock().unwrap().get(&learned_key(cfg)) {
        return w;
    }
    // the context length listed with the model in the settings
    if let Some(t) = cfg.review.api.context() {
        return (t as usize * BYTES_PER_TOKEN).min(OPEN_WINDOW);
    }
    if is_local(&cfg.review.api.base_url) {
        if let Some(t) = ollama_context(cfg) {
            return (t * BYTES_PER_TOKEN).min(OPEN_WINDOW);
        }
    }
    OPEN_WINDOW
}

/// The context length (tokens) a local Ollama has the model loaded with (`/api/ps`), when it is loaded there.
fn ollama_context(cfg: &Config) -> Option<usize> {
    let (base, model) = endpoint(cfg);
    let root = base.strip_suffix("/v1").unwrap_or(&base);
    let v: Value = agent()
        .get(&format!("{root}/api/ps"))
        .timeout(Duration::from_secs(3))
        .call()
        .ok()?
        .into_json()
        .ok()?;
    let m = v["models"].as_array()?.iter().find(|m| {
        let n = m["name"].as_str().unwrap_or("");
        n == model || n.strip_suffix(":latest") == Some(model.as_str())
    })?;
    m["context_length"]
        .as_u64()
        .map(|t| t as usize)
        .filter(|&t| t > 0)
}

/// Room kept free in the window for the model's reply.
fn reserve(window: usize) -> usize {
    (window / 8).clamp(1024, 32 * 1024)
}

/// Whether an error answer says the request was too long for the model.
fn too_long(code: u16, body: &str) -> bool {
    let b = body.to_lowercase();
    code == 413
        || matches!(code, 400 | 422)
            && [
                "context length",
                "context_length",
                "context window",
                "maximum context",
                "too many tokens",
                "too long",
                "token limit",
                "reduce the length",
                "上下文",
                "过长",
                "太长",
            ]
            .iter()
            .any(|k| b.contains(k))
}

/// The window after the endpoint refused `sent` bytes as too long: in proportion when the answer gives both the count
/// and the limit ("maximum context length is 128000 tokens … resulted in 150000 tokens", "200100 tokens > 200000
/// maximum"), else half of what was sent.
fn after_refusal(body: &str, sent: usize) -> usize {
    let num = |re: &str| -> Option<u64> {
        regex_lite::Regex::new(re)
            .ok()?
            .captures(body)?
            .get(1)?
            .as_str()
            .parse()
            .ok()
    };
    let pair = regex_lite::Regex::new(r"(\d+) tokens? > (\d+)")
        .ok()
        .and_then(|r| r.captures(body))
        .and_then(|c| Some((c[1].parse::<u64>().ok()?, c[2].parse::<u64>().ok()?)))
        .or_else(|| {
            Some((
                num(r"(?i)(?:resulted in|requested) (\d+)")?,
                num(r"(?i)context length is (\d+)")?,
            ))
        });
    match pair {
        Some((count, limit)) if limit > 0 && count > limit => {
            (sent as u64 * limit / count * 85 / 100) as usize
        }
        _ => sent / 2,
    }
}

/// A single module batch in a multi-pass review of an oversized PR.
struct BatchSpec<'a> {
    index: usize,
    total: usize,
    label: String,
    paths: BTreeSet<String>,
    /// Files covered by earlier batches or an earlier review (left out of this batch's inline diff and unseen check).
    already_covered: &'a BTreeSet<String>,
    /// Compact findings from earlier batches so later batches can avoid duplicates and check cross-module contracts.
    prior_notes: &'a str,
}

/// The first user message, and the diff split into files.
pub struct Prepared {
    pub user: String,
    /// Files whose whole diff is in the message.
    pub included: Vec<String>,
    /// Changed files the last review saw and the newer commits did not touch (a review of what changed since).
    pub before: Vec<String>,
}

/// The user message, at most about `space` bytes: the prompt plus the change itself. With tools, a change that fits
/// with room for two tool results (`rmax` each) goes in whole; a bigger one leaves room for four results (but takes
/// at least half of what the prompt leaves). Without tools, all of the space.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn message(
    cfg: &Config,
    pr: &Pr,
    ctx: &Path,
    discussion: &str,
    platform: &str,
    with_tools: bool,
    space: usize,
    rmax: usize,
    incremental: bool,
) -> Prepared {
    message_for_batch(
        cfg,
        pr,
        ctx,
        discussion,
        platform,
        with_tools,
        space,
        rmax,
        incremental,
        None,
        &super::coverage::load(ctx).unwrap(),
    )
}

#[allow(clippy::too_many_arguments)]
fn message_for_batch(
    cfg: &Config,
    pr: &Pr,
    ctx: &Path,
    discussion: &str,
    platform: &str,
    with_tools: bool,
    space: usize,
    rmax: usize,
    incremental: bool,
    batch: Option<&BatchSpec<'_>>,
    files: &[FileDiff],
) -> Prepared {
    let read = |n: &str| std::fs::read_to_string(ctx.join(n)).unwrap_or_default();
    let en = cfg.language == "en";
    let line = if with_tools {
        tools_on(&cfg.language)
    } else {
        tools(&cfg.language)
    };
    // a review of what changed since the last one (see `builds_on_last`): that change goes in, with the PR's diffs of
    // the files it touches; the files it does not touch were seen by that review
    let since = read(crate::review::INCREMENTAL_PATCH);
    let prev = crate::review::Previous::read(ctx).filter(|_| incremental);
    let mut user = format!(
        "{}\n\n{}\n\n## diffstat.txt\n```\n{}\n```\n\n## commits.txt\n```\n{}\n```\n\n",
        build_prompt_with(cfg, pr, ctx, discussion, platform, line, prev.is_some()),
        // Leave room for tool responses even in small context windows.
        if cfg.language == "en" {
            "JSON only. Required fields and types"
        } else {
            "只输出 JSON。必填字段及类型"
        }
        .to_owned()
            + r#"
{summary:string,approve_recommended:boolean,unable_reason:string,verification_notes:[string],findings:[{issue_id:string,status:string,verification:string,severity:high|medium|low|nit,path:string,line:integer,title:string,body:string,introduced_by_pr:boolean}],resolved:[{issue_id:string,status:fixed|invalid,evidence:string}]}"#,
        read("diffstat.txt").trim(),
        read("commits.txt").trim(),
    );
    if let Some(inputs) = &cfg.inputs {
        if !inputs.windows.is_empty() {
            user.push_str(crate::review_context::Inputs::instruction(en));
            for w in inputs.windows.iter() {
                user.push_str(&w.render());
            }
        }
    }
    if let Some(b) = batch {
        user.push_str(&batch_banner(en, b));
    }
    let previous_unseen = prev.as_ref().map_or_else(BTreeSet::new, |p| {
        p.unseen
            .iter()
            .chain(p.unseen_minor.iter())
            .cloned()
            .collect()
    });
    let (now, before): (Vec<FileDiff>, Vec<FileDiff>) = if let Some(b) = batch {
        let now: Vec<FileDiff> = files
            .iter()
            .filter(|f| b.paths.contains(&f.path))
            .cloned()
            .collect();
        let before: Vec<FileDiff> = files
            .iter()
            .filter(|f| !b.paths.contains(&f.path) && b.already_covered.contains(&f.path))
            .cloned()
            .collect();
        (now, before)
    } else {
        match &prev {
            Some(_) => {
                let changed = crate::review::Previous::changed_files(ctx);
                files
                    .iter()
                    .cloned()
                    .partition(|f| changed.contains(&f.path) || previous_unseen.contains(&f.path))
            }
            None => (files.to_vec(), vec![]),
        }
    };
    if prev.is_some() {
        user.push_str("## incremental.patch\n```diff\n");
        user.push_str(&since);
        user.push_str("```\n\n");
    }
    let whole: usize = now.iter().map(|f| f.text.len()).sum();
    // JSON escaping makes the text longer on the wire: count it in
    let left = (space * 9 / 10).saturating_sub(user.len() + 64);
    let room = if !with_tools {
        left
    } else if whole + 2 * rmax <= left {
        whole
    } else {
        left.saturating_sub((4 * rmax).min(left / 2))
    };
    let p = pack(&now, room);
    user.push_str("## diff.patch\n```diff\n");
    user.push_str(&p.text);
    user.push_str("```\n");
    if !p.left_out.is_empty() {
        let head = match (with_tools, en) {
            (true, true) => "\nThe diffs of these changed files did not fit into this message. Fetch them with get_diff (pass `paths` to batch small files, and issue parallel tool calls per turn) before you conclude:",
            (true, false) => "\n下面这些改动文件的 diff 放不下，没有附在这条消息里。下结论前用 get_diff 批量取来看（小文件可传 `paths` 数组，并在同一轮并行发起多次调用）：",
            (false, true) => "\nThe diffs of these changed files did not fit and were not sent. Your verdict does not cover them and Nod will not approve on it; if what you can see is not enough for a trustworthy verdict, say so in unable_reason:",
            (false, false) => "\n下面这些改动文件的 diff 放不下，没有发给你。你的结论覆盖不到它们，Nod 不会据此 approve；如果看到的内容不足以给出可信的结论，在 unable_reason 里说明：",
        };
        user.push_str(head);
        user.push('\n');
        list_files(&mut user, &p.left_out, en);
    }
    if !before.is_empty() && batch.is_none() {
        user.push_str(if en {
            "\nThe diffs of these changed files are left out: the last review saw them and the newer commits do not touch them. Fetch one with get_diff only when you need it:"
        } else {
            "\n下面这些改动文件的 diff 没有附上：上一轮已经审过，新提交没有碰它们。确实需要时再用 get_diff 取："
        });
        user.push('\n');
        let sizes: Vec<(String, usize)> = before
            .iter()
            .map(|f| (f.path.clone(), f.text.len()))
            .collect();
        list_files(&mut user, &sizes, en);
    }
    // Only use patch content already supplied. Never displace a diff or a tool response.
    if !ctx.join(crate::review::RECHECK).is_file() {
        let checks =
            crate::review::checks::for_diff(if prev.is_some() { &since } else { &p.text }, en);
        if user.len() + checks.len() + 2 * rmax <= space * 9 / 10 {
            user.push_str(&checks);
        }
    }
    Prepared {
        user,
        included: p.included,
        before: before.into_iter().map(|f| f.path).collect(),
    }
}

fn batch_banner(en: bool, b: &BatchSpec<'_>) -> String {
    let mut out = if en {
        format!(
            "## Large-PR batch review ({}/{}: {})\n\n\
             This PR is too large for one context window, so Nod split the review into {} module batches and will merge your verdicts.\n\
             - Focus this pass on the files included below (and any listed as left out for this batch). You may still use read_file, search, or get_diff on other files when tracing callers or contracts across modules.\n\
             - Other batches are reviewed separately. Reserve unable_reason for missing static evidence in THIS batch. Suggest runtime checks in verification_notes.\n\
             - If there are earlier Nod findings (`PREVIOUS_REVIEW`), classify only the ones whose files belong to this batch (or were not yet covered); avoid contradicting verdicts from earlier batches.\n",
            b.index + 1,
            b.total,
            b.label,
            b.total
        )
    } else {
        format!(
            "## 大 PR 分批审查（第 {}/{} 批：{}）\n\n\
             这个 PR 超出单轮上下文容量，Nod 已按模块拆成 {} 批依次审查，最终会自动合并各批结论。\n\
             - 本批重点审查下方附上的文件（以及本批未附列表里的文件）。追踪跨模块调用链或接口契约时，仍可用 read_file / search / get_diff 查其他文件。\n\
             - 其他批次另行审查。只有本批缺少关键静态证据时才填 unable_reason。运行验证建议放入 verification_notes。\n\
             - 若存在上一轮 Nod 历史问题（`PREVIOUS_REVIEW`），重点核实并归类属于本批文件的历史问题，避免与前面批次的归类冲突。\n",
            b.index + 1,
            b.total,
            b.label,
            b.total
        )
    };
    if b.index + 1 == b.total {
        out.push_str(if en {
            "\nBefore the final verdict, cross-check contracts and data flow across batches using the file list, earlier notes and targeted get_diff calls. Report any missed interaction or changed severity with concrete evidence.\n"
        } else {
            "\n最终结论前，根据文件清单和前面各批的记录，定向调用 get_diff 交叉核对跨模块接口、数据流和状态变更。若发现遗漏的交互问题或需要调整评级，请给出具体证据。\n"
        });
    }
    if !b.prior_notes.is_empty() {
        out.push_str(if en {
            "\nFindings already recorded in earlier batches (do not duplicate; check interactions if relevant):\n"
        } else {
            "\n前面批次已记录的问题（无需重复报告，若涉及跨模块交互可核对）：\n"
        });
        out.push_str(b.prior_notes);
        out.push('\n');
    }
    out.push('\n');
    out
}

/// Whether the review builds on the last one: there is one to build on, the model can fetch the diffs left out, and
/// the change since fits into half of the message's `space` (it cannot be fetched). Otherwise the whole PR.
fn builds_on_last(ctx: &Path, with_tools: bool, space: usize) -> bool {
    with_tools
        && crate::review::Previous::read(ctx).is_some()
        && std::fs::metadata(ctx.join(crate::review::INCREMENTAL_PATCH))
            .is_ok_and(|m| m.len() as usize + 64 <= space * 9 / 10 / 2)
        && super::coverage::valid_increment(ctx)
}

/// List changed files with their sizes, up to [`LIST_MAX`].
fn list_files(user: &mut String, files: &[(String, usize)], en: bool) {
    for (path, size) in files.iter().take(LIST_MAX) {
        user.push_str(&format!("- {path} ({} KB)\n", size.div_ceil(1024)));
    }
    if files.len() > LIST_MAX {
        let more = files.len() - LIST_MAX;
        user.push_str(&if en {
            format!("- … and {more} more (see diffstat.txt)\n")
        } else {
            format!("- ……还有 {more} 个（见 diffstat.txt）\n")
        });
    }
}

type DecodeReply = fn(&Value) -> Value;

fn model_client(a: &crate::config::ApiEngine) -> &'static ureq::Agent {
    if a.protocol == "google" {
        crate::http_client::direct_agent()
    } else {
        agent()
    }
}

/// Both reviews and manual tests use the same endpoint, authentication and protocol adapters.
fn completion_request(
    a: &crate::config::ApiEngine,
    body: &Value,
    timeout: Duration,
) -> (ureq::Request, Value, DecodeReply) {
    let base = a.base_url.trim_end_matches('/');
    // other protocols: the same conversation, translated on the way out and back
    let (path, out, back): (String, Value, DecodeReply) = match a.protocol.as_str() {
        "anthropic" => (
            "messages".into(),
            super::api_anthropic::request(body),
            super::api_anthropic::response,
        ),
        "openai-responses" => (
            "responses".into(),
            super::api_responses::request(body),
            super::api_responses::response,
        ),
        "google" => (
            format!(
                "models/{}:generateContent",
                a.model.strip_prefix("models/").unwrap_or(&a.model)
            ),
            super::api_google::request(body),
            super::api_google::response,
        ),
        _ => ("chat/completions".into(), body.clone(), |v: &Value| {
            v.clone()
        }),
    };
    let url = format!("{base}/{path}");
    let req = signed(a, model_client(a).post(&url))
        .timeout(timeout)
        .set("Content-Type", "application/json");
    (req, out, back)
}

#[derive(Debug)]
enum PostError {
    Http(Box<ureq::Error>),
    RateLimited { retry_at: Option<f64> },
    Other(String),
}

impl std::fmt::Display for PostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(err) => err.fmt(f),
            Self::RateLimited { .. } => f.write_str("HTTP 429"),
            Self::Other(err) => f.write_str(err),
        }
    }
}

impl std::error::Error for PostError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(err) => Some(err.as_ref()),
            Self::RateLimited { .. } | Self::Other(_) => None,
        }
    }
}

impl From<ureq::Error> for PostError {
    fn from(err: ureq::Error) -> Self {
        Self::Http(Box::new(err))
    }
}

fn post(
    cfg: &Config,
    body: &Value,
    timeout: Duration,
    retry_transport: bool,
) -> std::result::Result<Value, PostError> {
    // A gateway timeout may already have consumed most of the review's remaining time.
    // Retrying must not give each attempt a fresh timeout.
    let start = Instant::now();
    let remaining = || timeout.saturating_sub(start.elapsed());
    let (req, out, back) = completion_request(&cfg.review.api, body, timeout);
    let streaming = out["stream"] == true;
    let req = if streaming {
        req.set("Accept", "text/event-stream, application/json")
    } else {
        req
    };
    let url = req.url();
    let mut tries = 0;
    let mut gw_tries = 0;
    let limit_key = limit_key(&cfg.review.api);
    let mut limited = (0u32, Duration::ZERO);
    loop {
        wait_for_limit(cfg, &limit_key, remaining())
            .map_err(|err| PostError::Other(err.to_string()))?;
        let remaining_request = cfg
            .reserve_request(remaining())
            .map_err(|err| PostError::Other(err.to_string()))?;
        match req.clone().timeout(remaining_request).send_json(&out) {
            // the request never got to the server (refused, no local port free, name not resolved): nothing was
            // asked of the model yet, so asking again costs nothing
            Err(ureq::Error::Transport(e))
                if retry_transport
                    && tries < CONNECT_RETRIES.len()
                    && not_connected(&e)
                    && remaining() > CONNECT_RETRIES[tries] =>
            {
                crate::warn!("cannot reach {url} ({e}); trying again");
                std::thread::sleep(CONNECT_RETRIES[tries]);
                tries += 1;
            }
            // transient upstream gateway blip (502/503/504): retry briefly before failing a long review
            Err(ureq::Error::Status(code @ (502..=504), _))
                if retry_transport
                    && gw_tries < GATEWAY_RETRIES.len()
                    && remaining() > GATEWAY_RETRIES[gw_tries] =>
            {
                crate::warn!("{url} returned HTTP {code}; trying again");
                std::thread::sleep(GATEWAY_RETRIES[gw_tries]);
                gw_tries += 1;
            }
            // Too many requests this minute. The conversation is intact, so wait and send the same request again.
            // A long wait or a used-up quota goes back to the caller, which can change models or pause.
            Err(ureq::Error::Status(429, res)) => {
                let retry_after = res.header("Retry-After").map(str::to_owned);
                let now = crate::util::now();
                let header = retry_after_header(retry_after.as_deref(), now).map(|(s, _)| s);
                let text = res.into_string().unwrap_or_default();
                let wait = limit_wait(header, &text, limited.0).filter(|wait| {
                    limited.1 + *wait <= LIMIT_TOTAL && remaining() > *wait + LIMIT_MARGIN
                });
                let Some(wait) = wait else {
                    return Err(PostError::RateLimited {
                        retry_at: rate_limit_at(retry_after.as_deref(), &text),
                    });
                };
                limited = (limited.0 + 1, limited.1 + wait);
                crate::warn!(
                    "{url} returned HTTP 429; trying again in {:.0}s",
                    wait.as_secs_f64().ceil()
                );
                hold_requests(&limit_key, wait);
            }
            Ok(res) => {
                // Some compatible endpoints ignore stream and return a regular JSON reply.
                if streaming
                    && res
                        .content_type()
                        .trim()
                        .eq_ignore_ascii_case("text/event-stream")
                {
                    return api_stream::read(res.into_reader())
                        .map_err(|err| PostError::Http(Box::new(err.into())));
                }
                let value = res
                    .into_json()
                    .map_err(|err| PostError::Http(Box::new(err.into())))?;
                return Ok(back(&value));
            }
            Err(e) => return Err(PostError::Http(Box::new(e))),
        }
    }
}

/// A single generation with the selected endpoint's protocol, credentials and explicit parameters.
/// Lead turns are tool-free. The caller validates a narrow JSON command
/// before it can become a checkpoint. No generated text can set an endpoint.
pub(crate) fn lead(
    cfg: &Config,
    pick: &crate::config::Pick,
    instruction: &str,
    data: &str,
    timeout: Duration,
) -> Result<Verdict> {
    let mut c = cfg.clone();
    c.review.api = cfg
        .api_for(&pick.engine)
        .ok_or_else(|| anyhow!("lead requires an API"))?
        .clone();
    c.review.api.model.clone_from(&pick.model);
    let mut body = json!({"model":pick.model, "messages":[
        {"role":"system","content":instruction},{"role":"user","content":data}
    ]});
    let en = cfg.language == "en";
    for (key, value) in c.review.api.extra().map_err(|_| {
        anyhow!(if en {
            "Invalid API parameters"
        } else {
            "API 参数格式无效"
        })
    })? {
        if !value.is_null()
            && !matches!(
                key.as_str(),
                "model"
                    | "messages"
                    | "tools"
                    | "tool_choice"
                    | "stream"
                    | "system"
                    | "instructions"
                    | "input"
            )
        {
            body[key] = value;
        }
    }
    let start = Instant::now();
    // Never retain the transport's URLs, raw response body or model output.
    let response = post(&c, &body, timeout, false).map_err(|err| {
        let non_status = || {
            if start.elapsed() >= timeout {
                let seconds = timeout.as_secs_f64();
                if en {
                    anyhow!("Timed out after {seconds:.1}s")
                } else {
                    anyhow!("请求超时（{seconds:.1} 秒）")
                }
            } else {
                super::TransientService::new(if en {
                    "Request failed or unreadable response"
                } else {
                    "请求失败或响应无法解析"
                })
                .into()
            }
        };
        match err {
            PostError::RateLimited { retry_at } => {
                super::TransientService::at("HTTP 429", retry_at).into()
            }
            PostError::Http(err) => match *err {
                ureq::Error::Status(code @ (400 | 405 | 422), response) => {
                    let body = response.into_string().unwrap_or_default();
                    if let Some(hint) = native_gemini_hint(&c.review.api, code, &body) {
                        native_protocol_error(&c, code, hint)
                    } else if let Some(hint) = openai_responses_hint(&c.review.api, code, &body) {
                        anyhow!("HTTP {code} · {}", crate::i18n::t(&c.language, hint))
                    } else {
                        anyhow!("HTTP {code}")
                    }
                }
                ureq::Error::Status(code @ (429 | 502..=504 | 529), _) => {
                    super::TransientService::new(format!("HTTP {code}")).into()
                }
                ureq::Error::Status(code, _) => anyhow!("HTTP {code}"),
                ureq::Error::Transport(_) => non_status(),
            },
            PostError::Other(_) => non_status(),
        }
    })?;
    let choice = &response["choices"][0];
    if choice["finish_reason"] == "length" || choice["message"]["tool_calls"].is_array() {
        bail!(if en {
            "Incomplete lead response"
        } else {
            "主 Agent 响应不完整"
        });
    }
    let summary = message_text(&choice["message"]);
    if summary.is_empty() || summary.len() > 32 * 1024 {
        bail!(if en {
            "Empty or oversized response"
        } else {
            "响应为空或超出长度限制"
        });
    }
    let u = &response["usage"];
    let input_tokens = u["prompt_tokens"].as_u64();
    let output_tokens = u["completion_tokens"].as_u64();
    Ok(Verdict {
        summary,
        meta: crate::review::Meta {
            engine: pick.engine.clone(),
            model: response["model"]
                .as_str()
                .unwrap_or(&pick.model)
                .to_string(),
            input_tokens,
            output_tokens,
            cached_tokens: cached_tokens(u),
            turns: Some(1),
            partial_usage: input_tokens.is_none() || output_tokens.is_none(),
            duration_s: start.elapsed().as_secs(),
            ..Default::default()
        },
        ..Default::default()
    })
}

fn key_hint(a: &crate::config::ApiEngine) -> &'static str {
    if a.key.trim().is_empty() {
        "probe.key_missing"
    } else {
        "probe.key"
    }
}

/// Keep credentials, response bodies and URLs out of the window's diagnostics.
pub(super) fn probe(a: &crate::config::ApiEngine, lang: &str) -> Result<()> {
    use crate::i18n::t;
    if a.base_url.trim().is_empty() || a.model.trim().is_empty() {
        bail!(t(lang, "probe.missing"));
    }
    if !a.protocol.is_empty() && !crate::config::API_PROTOCOLS.contains(&a.protocol.as_str()) {
        bail!(t(lang, "probe.protocol"));
    }
    let mut body = json!({
        "model": a.model,
        "messages": [{"role": "user", "content": super::probe::PROMPT}],
    });
    for (key, value) in a.extra()? {
        if !value.is_null() {
            body[key] = value;
        }
    }
    let (req, out, decode) = completion_request(a, &body, super::probe::TIMEOUT);
    let raw: Value = match req.send_json(out) {
        Ok(res) => res
            .into_json()
            .map_err(|_| anyhow!(t(lang, "probe.invalid")))?,
        Err(ureq::Error::Status(code, response)) => {
            let key = match code {
                401 => key_hint(a),
                403 => "probe.access",
                404 => "probe.not_found",
                429 => "probe.limit",
                400 | 405 | 422 => {
                    let body = response.into_string().unwrap_or_default();
                    native_gemini_hint(a, code, &body)
                        .or_else(|| openai_responses_hint(a, code, &body))
                        .unwrap_or(if matches!(code, 400 | 422) {
                            "probe.params"
                        } else {
                            "probe.rejected"
                        })
                }
                _ => "probe.rejected",
            };
            bail!("HTTP {code} · {}", t(lang, key));
        }
        Err(ureq::Error::Transport(e)) => bail!("{} ({:?})", t(lang, "probe.network"), e.kind()),
    };
    // Some relays report an error in a 200 response. Check it before translating the reply.
    if !raw["error"].is_null() {
        bail!(t(lang, "probe.rejected"));
    }
    let res = decode(&raw);
    let choice = &res["choices"][0];
    if message_text(&choice["message"]).trim().is_empty() {
        if choice["finish_reason"] == "length" {
            bail!(t(lang, "probe.length"));
        }
        bail!(t(lang, "probe.empty"));
    }
    Ok(())
}

/// How long to wait before each new try when an endpoint cannot be reached.
#[cfg(not(test))]
const CONNECT_RETRIES: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(8),
];
#[cfg(test)]
const CONNECT_RETRIES: [Duration; 3] = [
    Duration::from_millis(150),
    Duration::from_millis(400),
    Duration::from_millis(600),
];
/// Brief backoff for transient 502/503/504 gateway errors from API relays.
#[cfg(not(test))]
const GATEWAY_RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
#[cfg(test)]
const GATEWAY_RETRIES: [Duration; 2] = [Duration::from_millis(20), Duration::from_millis(40)];

/// The longest single wait and the most one request waits in total for a rate limit to lift.
const LIMIT_WAIT: Duration = Duration::from_secs(60);
const LIMIT_TOTAL: Duration = Duration::from_secs(180);
/// First wait when the limit is hit. It doubles, because tasks that wake together can hit the limit again.
#[cfg(not(test))]
const LIMIT_STEP: Duration = Duration::from_secs(2);
#[cfg(test)]
const LIMIT_STEP: Duration = Duration::from_millis(20);
/// Time that must be left for the answer after a wait.
#[cfg(not(test))]
const LIMIT_MARGIN: Duration = Duration::from_secs(15);
#[cfg(test)]
const LIMIT_MARGIN: Duration = Duration::from_millis(100);

/// How long to wait after an HTTP 429, or None when waiting here does not help.
fn limit_wait(retry_after: Option<u64>, body: &str, tries: u32) -> Option<Duration> {
    let step = LIMIT_STEP * 2u32.pow(tries.min(5));
    let now = crate::util::now();
    let body = body.to_lowercase();
    let hint = retry_after
        .map(Duration::from_secs)
        .or_else(|| Duration::try_from_secs_f64(super::reset_at(&body, now)? - now).ok());
    match hint {
        Some(hint) if hint <= LIMIT_WAIT => Some(hint.max(step).min(LIMIT_WAIT)),
        Some(_) => None,
        // No time given. Two short tries, unless the message says the quota is used up.
        None => {
            let spent = [
                "usage limit",
                "session limit",
                "quota",
                "billing",
                "credit",
                "balance",
                "余额",
                "额度",
            ];
            (tries < 2 && !spent.iter().any(|w| body.contains(w))).then_some(step * 3)
        }
    }
}

/// Parse a `Retry-After` header (seconds or RFC 2822 HTTP-date) into `(wait_secs, unix_retry_at)`.
fn retry_after_header(header: Option<&str>, now: f64) -> Option<(u64, f64)> {
    let h = header?.trim();
    if let Ok(seconds) = h.parse::<f64>() {
        if !seconds.is_finite() {
            return None;
        }
        let wait = seconds.max(0.);
        return Some((wait.ceil() as u64, now + wait));
    }
    let date = chrono::DateTime::parse_from_rfc2822(h).ok()?;
    let at = date.timestamp() as f64;
    Some(((at - now).max(0.).ceil() as u64, at))
}

/// Convert the server's reset hint to an absolute time without retaining its
/// response body. `Retry-After` permits either seconds or an HTTP date.
fn rate_limit_at(header: Option<&str>, body: &str) -> Option<f64> {
    let now = crate::util::now();
    if let Some((_, at)) = retry_after_header(header, now) {
        return Some(at);
    }
    super::reset_at(&body.to_lowercase(), now)
}

/// Endpoints with one address and key share a limit, whatever the model. Hold their requests together,
/// or each parallel task would use up the next minute's requests finding out for itself.
fn limit_key(a: &crate::config::ApiEngine) -> String {
    crate::util::digest(format!("{}\n{}", a.base_url.trim_end_matches('/'), a.key))
}

fn held() -> &'static Mutex<HashMap<String, Instant>> {
    static HELD: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    HELD.get_or_init(Mutex::default)
}

fn hold_requests(key: &str, wait: Duration) {
    let until = Instant::now() + wait;
    let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
    let at = held.entry(key.to_owned()).or_insert(until);
    *at = (*at).max(until);
}

/// Wait until requests with this key may go out again. Never use up the time left for the request itself.
fn wait_for_limit(cfg: &Config, key: &str, budget: Duration) -> Result<()> {
    let start = Instant::now();
    loop {
        let until = held()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .copied();
        let left = until.map_or(Duration::ZERO, |at| {
            at.saturating_duration_since(Instant::now())
        });
        if left.is_zero() || start.elapsed() + left + LIMIT_MARGIN > budget {
            return Ok(());
        }
        if crate::util::stop_requested("") {
            bail!("the review was stopped");
        }
        if let Some(task) = &cfg.task {
            task.active()?;
        }
        std::thread::sleep(left.min(Duration::from_millis(250)));
    }
}

// Let a relay recover once without restarting sibling tasks.
#[cfg(not(test))]
const CHILD_GATEWAY_DELAY: Duration = Duration::from_secs(12);
#[cfg(test)]
const CHILD_GATEWAY_DELAY: Duration = Duration::from_millis(60);

fn interrupted_response(e: &ureq::Transport) -> bool {
    use std::io::ErrorKind;
    std::error::Error::source(e)
        .and_then(|source| source.downcast_ref::<std::io::Error>())
        .is_some_and(|io| {
            matches!(
                io.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
            )
        })
}

fn wait_for_relay(cfg: &Config, key: &str) -> Result<()> {
    let wait = Instant::now();
    while wait.elapsed() < CHILD_GATEWAY_DELAY {
        if crate::util::stop_requested(key) {
            bail!("the review was stopped");
        }
        if let Some(task) = &cfg.task {
            task.remaining()?;
        }
        std::thread::sleep(
            CHILD_GATEWAY_DELAY
                .saturating_sub(wait.elapsed())
                .min(Duration::from_millis(250)),
        );
    }
    Ok(())
}

/// The connection failed: never made (refused, no local port free, name not resolved) or reset by the other end before
/// a reply came. A request cut off by its timeout is not asked again here: that time is the review's.
fn not_connected(e: &ureq::Transport) -> bool {
    match e.kind() {
        ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::Dns => true,
        ureq::ErrorKind::Io => {
            let s = e.to_string().to_lowercase();
            ["reset", "10054", "broken pipe", "aborted", "10053"]
                .iter()
                .any(|w| s.contains(w))
        }
        _ => false,
    }
}

/// The text of a reply: a string, or (some servers) a list of parts with text in them.
pub(super) fn message_text(m: &Value) -> String {
    match &m["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str().or_else(|| p.as_str()))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// An error object or message as the server worded it.
fn said(e: &Value) -> String {
    let text = e["message"]
        .as_str()
        .or_else(|| e.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| e.to_string());
    crate::util::truncate(&text, 300)
}

/// Why a reply has no text, from what is in it: where the output went and what the server said.
fn empty_reply(res: &Value) -> String {
    let c = &res["choices"][0];
    let m = &c["message"];
    let finish = c["finish_reason"].as_str().unwrap_or("");
    let thought = ["reasoning_content", "reasoning"]
        .iter()
        .any(|k| m[*k].as_str().is_some_and(|s| !s.trim().is_empty()));
    if finish == "length" {
        return if thought {
            "the model used up its output limit thinking and wrote no reply (finish_reason: length)"
                .into()
        } else {
            "the reply was cut off at the model's output limit before any text (finish_reason: length)".into()
        };
    }
    let mut parts = vec!["the API reply has no message content".to_string()];
    if !finish.is_empty() {
        parts.push(format!("finish_reason: {finish}"));
    }
    if let Some(r) = m["refusal"].as_str().filter(|r| !r.trim().is_empty()) {
        parts.push(format!("refusal: {}", crate::util::truncate(r, 200)));
    }
    if !res["error"].is_null() {
        parts.push(format!("error: {}", said(&res["error"])));
    }
    if res["choices"].as_array().is_none_or(|c| c.is_empty()) {
        parts.push(format!(
            "reply: {}",
            crate::util::truncate(&res.to_string(), 200)
        ));
    }
    parts.join(" · ")
}

/// Antigravity-compatible relays use a Bearer token on the native Gemini
/// route. Google's own API uses its API key header, including on /v1beta.
fn gemini_relay(a: &crate::config::ApiEngine) -> bool {
    if !a.base_url.trim_end_matches('/').ends_with("/v1beta") {
        return false;
    }
    model_client(a)
        .get(&a.base_url)
        .request_url()
        .is_ok_and(|url| {
            let host = url.host().trim_end_matches('.');
            host != "googleapis.com" && !host.ends_with(".googleapis.com")
        })
}

/// A request with the endpoint's key, the way its protocol takes it.
fn signed(a: &crate::config::ApiEngine, req: ureq::Request) -> ureq::Request {
    match a.protocol.as_str() {
        "anthropic" => {
            let req = req.set("anthropic-version", "2023-06-01");
            if a.key.is_empty() {
                req
            } else {
                req.set("x-api-key", &a.key)
            }
        }
        "google" => {
            let key = a.key.trim();
            if key.is_empty() {
                req
            } else if gemini_relay(a) {
                req.set("Authorization", &format!("Bearer {key}"))
            } else {
                req.set("x-goog-api-key", key)
            }
        }
        _ if a.key.is_empty() => req,
        _ => req.set("Authorization", &format!("Bearer {}", a.key)),
    }
}

/// The request that lists the endpoint's models (also how the health check sees it is reachable and the key works).
pub fn models_request(a: &crate::config::ApiEngine, timeout: Duration) -> ureq::Request {
    let base = a.base_url.trim_end_matches('/');
    let url = match a.protocol.as_str() {
        "anthropic" => format!("{base}/models?limit=1000"),
        "google" if !gemini_relay(a) => format!("{base}/models?pageSize=1000"),
        _ => format!("{base}/models"),
    };
    signed(a, model_client(a).get(&url))
        .set("Accept", "application/json")
        .timeout(timeout)
}

/// The endpoint's models: id, the context length when the endpoint says it, and its display name.
pub fn list_models(
    a: &crate::config::ApiEngine,
    lang: &str,
) -> Result<Vec<crate::config::ApiModel>> {
    let v: Value = match models_request(a, Duration::from_secs(20)).call() {
        Ok(r) => r.into_json()?,
        Err(ureq::Error::Status(401, _)) if a.protocol == "google" => {
            bail!("HTTP 401 · {}", crate::i18n::t(lang, key_hint(a)));
        }
        Err(ureq::Error::Status(code, r)) => {
            // the provider's own words when it gives them ({"error": {"message": …}} or {"message": …})
            let body = r.into_string().unwrap_or_default();
            if let Some(hint) = native_gemini_hint(a, code, &body) {
                bail!("HTTP {code} · {}", crate::i18n::t(lang, hint));
            }
            let said = serde_json::from_str::<Value>(&body).ok().and_then(|v| {
                v["error"]["message"]
                    .as_str()
                    .or_else(|| v["message"].as_str())
                    .or_else(|| v["error"].as_str())
                    .map(str::to_string)
            });
            bail!(
                "HTTP {code}: {}",
                crate::util::truncate(&said.unwrap_or(body), 300)
            )
        }
        Err(e) => bail!("{e}"),
    };
    let list = v["data"]
        .as_array()
        .or_else(|| v["models"].as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = vec![];
    for m in list {
        // Some relays list only a model name. If methods are explicitly
        // advertised, respect them and exclude embedding-only models.
        if a.protocol == "google"
            && m["supportedGenerationMethods"]
                .as_array()
                .is_some_and(|x| !x.iter().any(|g| g == "generateContent"))
        {
            continue;
        }
        let id = m["id"]
            .as_str()
            .or_else(|| m["name"].as_str())
            .unwrap_or("");
        let id = id.strip_prefix("models/").unwrap_or(id).to_string();
        if id.is_empty() {
            continue;
        }
        let context = [
            "context_length",
            "context_window",
            "max_model_len",
            "inputTokenLimit",
            "max_input_tokens",
        ]
        .iter()
        .find_map(|k| m[*k].as_u64())
        .unwrap_or(0);
        let name = m["display_name"]
            .as_str()
            .or_else(|| m["displayName"].as_str())
            .unwrap_or("")
            .to_string();
        out.push(crate::config::ApiModel { id, context, name });
    }
    Ok(out)
}

/// Whether two tool-call argument strings say the same (`{"a": 1}` and `{"a":1}` do).
fn same_args(a: &str, b: &str) -> bool {
    let p = |s: &str| serde_json::from_str::<Value>(s).ok();
    match (p(a), p(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a.trim() == b.trim(),
    }
}

fn cached_tokens(usage: &Value) -> Option<u64> {
    usage["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .or_else(|| usage["prompt_cache_hit_tokens"].as_u64())
        .or_else(|| usage["cached_tokens"].as_u64())
}

fn size(v: &Value) -> usize {
    serde_json::to_string(v).map_or(0, |s| s.len())
}

/// What one conversation ended with.
struct Outcome {
    verdict: Verdict,
    model: String,
    requests: u64,
    /// Input tokens of the requests, and those the endpoint read from its cache (None: it never said).
    input: u64,
    cached: Option<u64>,
    /// Output tokens of the requests (None: it never said).
    output: Option<u64>,
    partial_usage: bool,
    unseen: Vec<String>,
    unseen_minor: Vec<String>,
    /// Diagnostic offsets for partial files. These never confer coverage on a later batch.
    missing_ranges: HashMap<String, String>,
    /// Files whose whole diff reached the model during this conversation (including earlier batches).
    seen: BTreeSet<String>,
}

/// Only text can be fetched. Opaque sections are always marked for manual
/// review after the text passes this check, without asking for the same marker again.
fn unseen(tools: &Tools, seen: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    let (mut hold, mut minor) = (vec![], vec![]);
    for f in tools.files() {
        let opaque = opaque_section(&f.text);
        if opaque || seen.contains(&f.path) {
            continue;
        }
        if is_low_value(&f.path) {
            minor.push(f.path.clone());
        } else {
            hold.push(f.path.clone());
        }
    }
    (hold, minor)
}

enum Ended {
    Done(Box<Outcome>),
    /// The endpoint rejected the first request with tools: start over without.
    NoTools,
}

/// One tool call and where its result sits in the conversation.
struct Call {
    idx: usize,
    name: String,
    args: String,
    /// The parts of changed files' diffs the result holds (get_diff, single or batched).
    ranges: Vec<(String, usize, usize)>,
    /// Taken out of the conversation to fit the window.
    removed: bool,
    /// Its result reached the model (a request holding it was answered, and not cut).
    delivered: bool,
}

/// The conversation of one review, kept inside the model's window.
struct Talk<'a> {
    cfg: &'a Config,
    pr: &'a Pr,
    ctx: &'a Path,
    discussion: &'a str,
    platform: &'a str,
    with_tools: bool,
    /// The review builds on the last one (see `builds_on_last`).
    incremental: bool,
    batch: Option<&'a BatchSpec<'a>>,
    /// Bytes the model's turns added (its message and the results), and how many turns: see `low_water`.
    grown: usize,
    turns: usize,
    window: usize,
    narrowed: usize,
    defs: usize,
    msgs: Vec<Value>,
    calls: Vec<Call>,
    /// Files whose whole diff is in the first message.
    inline: Vec<String>,
    /// What of the change reached the model, whether or not it is still in the conversation.
    seen_ranges: Vec<(String, usize, usize)>,
    seen_inline: BTreeSet<String>,
    tools: Tools,
}

impl Talk<'_> {
    fn total(&self) -> usize {
        self.defs + self.msgs.iter().map(size).sum::<usize>()
    }

    fn removed_text(&self) -> &'static str {
        if self.cfg.language == "en" {
            "[Taken out of the conversation to fit the model's context. You saw it earlier; fetch it again only if you need it.]"
        } else {
            "[为了放进模型的上下文，这条结果已从对话中移除。你之前已经看过；确实还需要时再调用一次工具。]"
        }
    }

    /// Make the next request fit the window: take out the oldest tool results holding no diff, then rounds whose
    /// results are all out, then the oldest diffs, then diffs of the first message. Fails when even the prompt does
    /// not fit.
    fn fit(&mut self) -> Result<()> {
        let target = self.window.saturating_sub(reserve(self.window));
        loop {
            let total = self.total();
            if total <= target {
                return Ok(());
            }
            // results the model has not got yet go last: taking them out unread makes it ask again and again
            if self.cut_to(self.low_water(target), true) {
                continue;
            }
            // the first message changing makes the whole conversation new to the cache: once, for many turns. Diffs
            // the model has not got yet stay unless they must go
            let got_first = self.inline.iter().all(|f| self.seen_inline.contains(f));
            let by = if got_first {
                total - self.low_water(target).min(target)
            } else {
                total - target
            };
            if self.shrink_first(by) || self.remove_one(usize::MAX, true) {
                continue;
            }
            bail!(
                "the model's context holds only about {} KB, too little for this review (it needs at least {} KB); give the model a longer context (for Ollama: OLLAMA_CONTEXT_LENGTH)",
                self.window / 1024,
                (total + reserve(self.window)).div_ceil(1024)
            );
        }
    }

    /// The size a cut brings the conversation down to: room for [`TURNS_PER_CUT`] turns as long as the ones so far
    /// (before the first, as long as a whole tool result), and a quarter of `target` at least.
    fn low_water(&self, target: usize) -> usize {
        let turn = self
            .grown
            .checked_div(self.turns)
            .unwrap_or_else(|| result_max(self.window));
        let free = (target / 4).max(TURNS_PER_CUT * turn);
        target.saturating_sub(free).max(target * KEEP_MIN / 10)
    }

    /// Take out old results the model already got (no diff first; diffs only when `diffs`) until the conversation is
    /// at most `goal` bytes. Returns whether anything was taken out.
    fn cut_to(&mut self, goal: usize, diffs: bool) -> bool {
        let mut any = false;
        while self.total() > goal {
            // dropping a round moves the messages after it: find the latest round again each time
            let round = self.last_answer();
            if !(self.remove_one(round, false)
                || self.drop_stub_round()
                || diffs && self.remove_one(round, true)
                || self.drop_stub_round())
            {
                break;
            }
            any = true;
        }
        any
    }

    /// Make the first message about `by` bytes shorter by leaving out diffs it holds (listed for get_diff instead).
    /// The page size stays: page numbers the model was given keep their meaning.
    fn shrink_first(&mut self, by: usize) -> bool {
        if self.inline.is_empty() {
            return false;
        }
        let first = size(&self.msgs[1]);
        let p = message_for_batch(
            self.cfg,
            self.pr,
            self.ctx,
            self.discussion,
            self.platform,
            self.with_tools,
            first.saturating_sub(by),
            result_max(self.window),
            self.incremental,
            self.batch,
            self.tools.files(),
        );
        let m = json!({"role": "user", "content": p.user});
        if size(&m) >= first {
            return false;
        }
        self.msgs[1] = m;
        self.inline = p.included;
        true
    }

    /// Fix the get_diff page size so that one page always fits beside the system message, the first message and the
    /// tool list: a page that does not fit is taken out before the model gets it, and asked for again and again.
    fn size_pages(&mut self) {
        let target = self.window.saturating_sub(reserve(self.window));
        let base = self.defs + size(&self.msgs[0]) + size(&self.msgs[1]);
        let room = target.saturating_sub(base + 2 * ROOM_SLACK) * 4 / 5;
        self.tools
            .set_page_max(result_max(self.window).min(room).max(512));
    }

    /// Take the oldest tool result before message `before` out of the conversation: one holding no diff first, then
    /// (when `diffs`) one holding part of a diff.
    fn remove_one(&mut self, before: usize, diffs: bool) -> bool {
        let pick = |diff: bool| {
            self.calls
                .iter()
                .position(|c| !c.removed && c.idx < before && !c.ranges.is_empty() == diff)
        };
        let Some(i) = pick(false).or_else(|| if diffs { pick(true) } else { None }) else {
            return false;
        };
        let stub = self.removed_text();
        let c = &mut self.calls[i];
        c.removed = true;
        c.ranges.clear();
        self.msgs[c.idx]["content"] = json!(stub);
        true
    }

    /// Before a tool call of the latest round: make room for a whole result by taking out older
    /// results (a diff makes way only for another diff), and when there is still not enough,
    /// let this result be only as long as the room left.
    ///
    /// Returns false when this round's earlier results already fill the room: the call is then not run, and the model
    /// asks again in its next turn, after it got those results.
    /// `after` = calls of this turn still to come, each of which gets at least a short answer.
    fn make_room(&mut self, diff: bool, after: usize) -> bool {
        let target = self.window.saturating_sub(reserve(self.window));
        // a page is as long as it is (escaped on the wire); other results can be cut to the room left
        let rmax = if diff {
            self.tools.page_max() * 5 / 4
        } else {
            result_max(self.window)
        };
        loop {
            let fits = self.total() + rmax + ROOM_SLACK + after * SHORT_ANSWER <= target;
            // a get_diff page is never shortened: page numbers must keep their meaning
            let need =
                (self.total() + rmax + ROOM_SLACK + after * SHORT_ANSWER).saturating_sub(target);
            // diffs of the first message the model already got can go (they stay seen)
            let got_first = self.inline.iter().all(|f| self.seen_inline.contains(f));
            if fits {
                break;
            }
            // room has to be made: make it for many turns at once (see TURNS_PER_CUT)
            let goal = self
                .low_water(target)
                .saturating_sub(rmax + ROOM_SLACK + after * SHORT_ANSWER);
            // a diff makes way for another diff; other results only for each other. The first message gives up its
            // diffs down to the same mark: shortened by just what this call needs, it would change in every turn and
            // the endpoint could not read any of the conversation from its cache
            let by = need.max(self.total().saturating_sub(goal));
            if !(self.cut_to(goal, diff) || got_first && self.shrink_first(by)) {
                break;
            }
        }
        let fits = self.total() + rmax + ROOM_SLACK + after * SHORT_ANSWER <= target;
        let round = self.last_answer();
        let first_of_round = !self.calls.iter().any(|c| c.idx > round);
        if !fits && !first_of_round {
            return false;
        }
        if !diff {
            // newlines and tabs are escaped on the wire
            let room =
                target.saturating_sub(self.total() + ROOM_SLACK + after * SHORT_ANSWER) * 4 / 5;
            self.tools.set_max(rmax.min(room).max(512));
        }
        true
    }

    /// The index of the model's latest message (the tool calls being answered).
    fn last_answer(&self) -> usize {
        self.msgs
            .iter()
            .rposition(|m| m["role"] == "assistant")
            .unwrap_or(0)
    }

    /// Drop the oldest round of tool calls whose results were all taken out (never the latest round).
    fn drop_stub_round(&mut self) -> bool {
        let mut a = 0;
        while let Some(off) = self.msgs[a..]
            .iter()
            .position(|m| m["role"] == "assistant" && m["tool_calls"].is_array())
        {
            let start = a + off;
            let mut end = start + 1;
            while end < self.msgs.len() && self.msgs[end]["role"] == "tool" {
                end += 1;
            }
            if end >= self.msgs.len() {
                return false;
            }
            let all_removed = self
                .calls
                .iter()
                .filter(|c| c.idx > start && c.idx < end)
                .all(|c| c.removed);
            if all_removed {
                // what the model wrote along with its calls (its notes) stays
                let note = self.msgs[start]["content"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let from = if note.is_empty() {
                    start
                } else {
                    self.msgs[start] = json!({"role": "assistant", "content": note});
                    start + 1
                };
                let n = end - from;
                self.msgs.drain(from..end);
                self.calls.retain(|c| c.idx < start || c.idx >= end);
                for c in &mut self.calls {
                    if c.idx >= end {
                        c.idx -= n;
                    }
                }
                return true;
            }
            a = end;
        }
        false
    }

    /// The model's context turned out smaller: narrow the window to `to` bytes (half when that is no smaller), keep
    /// it for later reviews, and run the calls not yet answered again with the smaller result size.
    fn narrow(&mut self, to: usize, key: &str) -> Result<()> {
        let to = if to >= self.window {
            self.window / 2
        } else {
            to
        };
        self.narrowed += 1;
        if self.narrowed > MAX_NARROW || to < MIN_WINDOW {
            bail!(
                "the model's context is too small for this review (it refused or cut {} KB); give the model a longer context (for Ollama: OLLAMA_CONTEXT_LENGTH)",
                self.window / 1024
            );
        }
        crate::info!(
            "{key}: the model's context holds less than was sent; narrowing to about {} KB",
            to / 1024
        );
        self.window = to;
        learned().lock().unwrap().insert(learned_key(self.cfg), to);
        self.size_pages();
        let last = self
            .msgs
            .iter()
            .rposition(|m| m["role"] == "assistant")
            .unwrap_or(0);
        for c in self.calls.iter_mut().filter(|c| c.idx > last && !c.removed) {
            let out = self.tools.call(&c.name, &c.args);
            c.ranges = self.tools.last_ranges.clone();
            self.msgs[c.idx]["content"] = json!(out);
        }
        Ok(())
    }

    /// A request was answered and not cut: what it held reached the model.
    fn delivered(&mut self) -> Result<()> {
        use crate::review_context::{Read, Source};
        use crate::util::digest;
        let mut reads = Vec::new();
        let first_range = self.seen_ranges.len();
        for c in self.calls.iter_mut().filter(|c| !c.removed && !c.delivered) {
            c.delivered = true;
            self.seen_ranges.extend(c.ranges.iter().cloned());
        }
        // Neither a previous review's coverage nor an unanswered tool
        // call is a fresh read. Only journal bytes in an accepted request.
        if let Some(task) = &self.cfg.task {
            let new_inline = self
                .inline
                .iter()
                .filter(|path| !self.seen_inline.contains(*path));
            let ranges = &self.seen_ranges[first_range..];
            if !ranges.is_empty() || new_inline.clone().next().is_some() {
                let files: HashMap<_, _> = self
                    .tools
                    .files()
                    .iter()
                    .map(|f| (f.path.as_str(), f))
                    .collect();
                for path in new_inline {
                    if let Some(f) = files
                        .get(path.as_str())
                        .filter(|f| !opaque_section(&f.text))
                    {
                        reads.push(Read {
                            path,
                            source: Source::Inline,
                            start: 0,
                            end: f.text.len(),
                            sha256: digest(&f.text),
                        });
                    }
                }
                for (path, start, end) in ranges {
                    let Some(f) = files
                        .get(path.as_str())
                        .filter(|f| !opaque_section(&f.text))
                    else {
                        continue;
                    };
                    if let Some(bytes) = f.text.get(*start..*end).filter(|s| !s.is_empty()) {
                        reads.push(Read {
                            path,
                            source: Source::DiffTool,
                            start: *start,
                            end: *end,
                            sha256: digest(bytes),
                        });
                    }
                }
                task.record_reads(self.ctx.join(crate::review::RECHECK).is_file(), &reads)
                    .map_err(super::CoverageFailure::from)?;
            }
        }
        self.seen_inline.extend(self.inline.iter().cloned());
        Ok(())
    }

    /// The changed files whose whole diff reached the model: in the first message, or in get_diff results (also
    /// those taken out of the conversation later; the model read them and was told to note what it found).
    fn seen(&self) -> BTreeSet<String> {
        let mut s = covered(self.tools.files(), &self.seen_ranges);
        s.extend(self.seen_inline.iter().cloned());
        s
    }
    /// Changed files in `self.tools.files()` whose diff is not yet completely seen. In batch mode (`batch_scope` is
    /// Some), restricted to the current batch's files.
    fn remaining_unseen(&self, batch_scope: Option<&BTreeSet<String>>) -> Vec<String> {
        let seen = self.seen();
        let (mut hold, minor) = unseen(&self.tools, &seen);
        hold.extend(minor);
        hold.into_iter()
            .filter(|p| batch_scope.is_none_or(|scope| scope.contains(p)))
            .collect()
    }

    fn missing_ranges(&self) -> HashMap<String, String> {
        super::coverage::Intervals::from_ranges(&self.seen_ranges).partial_gaps(self.tools.files())
    }
}

fn describe_file(path: &str, gaps: &HashMap<String, String>) -> String {
    gaps.get(path)
        .map_or_else(|| path.to_string(), |missing| format!("{path} ({missing})"))
}

fn format_unseen_sample(files: &[String], gaps: &HashMap<String, String>, en: bool) -> String {
    let sep = if en { ", " } else { "、" };
    let mut s = files
        .iter()
        .take(UNSEEN_HINT_MAX)
        .map(|p| describe_file(p, gaps))
        .collect::<Vec<_>>()
        .join(sep);
    if files.len() > UNSEEN_HINT_MAX {
        let more = files.len() - UNSEEN_HINT_MAX;
        s.push_str(&if en {
            format!(" … and {more} more")
        } else {
            format!("……等还有 {more} 个")
        });
    }
    s
}

/// Group changed files into a coarse module label for large-PR batching (e.g. `crates/persistence`, `migrations`, `src`).
pub(crate) fn module_key(path: &str) -> String {
    let norm = path.replace('\\', "/");
    let parts: Vec<&str> = norm.split('/').collect();
    match parts.as_slice() {
        [root, sub, _, ..]
            if matches!(
                *root,
                "crates" | "packages" | "apps" | "services" | "modules" | "libs" | "src"
            ) =>
        {
            format!("{root}/{sub}")
        }
        [root, _, ..] => (*root).to_string(),
        _ => "root".to_string(),
    }
}

/// Plan module-grouped batches for an oversized PR whose pending non-minor diffs significantly overflow a single
/// message window. Returns `None` when a single conversation is enough.
fn plan_batches(
    files: &[FileDiff],
    already_covered: &BTreeSet<String>,
    base_room: usize,
) -> Option<Vec<(String, BTreeSet<String>)>> {
    if base_room < 16 * 1024 {
        return None;
    }
    let pending: Vec<&FileDiff> = files
        .iter()
        .filter(|f| !already_covered.contains(&f.path))
        .collect();
    let total_bytes: usize = pending.iter().map(|f| f.text.len()).sum();
    if pending.len() < BATCH_MIN_LEFTOVER_FILES
        || total_bytes * BATCH_MIN_OVERFLOW_DEN <= base_room * BATCH_MIN_OVERFLOW_NUM
    {
        return None;
    }
    let overflow = total_bytes.saturating_sub(base_room);
    let fitted = pack(
        &pending.iter().map(|f| (*f).clone()).collect::<Vec<_>>(),
        base_room,
    );
    if fitted.left_out.len() < BATCH_MIN_LEFTOVER_FILES || overflow < BATCH_MIN_LEFTOVER_BYTES {
        return None;
    }
    let batch_budget = (base_room * BATCH_ROOM_NUM / BATCH_ROOM_DEN).max(16 * 1024);

    // Order files by risk tier first, then group adjacent same-module files so related code stays together.
    let mut tier_modules: std::collections::BTreeMap<(u8, String), Vec<&FileDiff>> =
        std::collections::BTreeMap::new();
    for f in pending {
        let tier = if is_secondary_path(&f.path) {
            2
        } else if is_priority_path(&f.path) {
            0
        } else {
            1
        };
        tier_modules
            .entry((tier, module_key(&f.path)))
            .or_default()
            .push(f);
    }

    let mut batches: Vec<(Vec<String>, BTreeSet<String>, usize)> = Vec::new();
    for ((_tier, module), mod_files) in tier_modules {
        let mod_bytes: usize = mod_files.iter().map(|f| f.text.len()).sum();
        if mod_bytes <= batch_budget {
            let can_append = batches
                .last()
                .is_some_and(|(_, _, bytes)| *bytes + mod_bytes <= batch_budget);
            if can_append {
                let last = batches.last_mut().unwrap();
                if !last.0.contains(&module) {
                    last.0.push(module);
                }
                for f in mod_files {
                    last.1.insert(f.path.clone());
                }
                last.2 += mod_bytes;
            } else {
                let mut set = BTreeSet::new();
                for f in mod_files {
                    set.insert(f.path.clone());
                }
                batches.push((vec![module], set, mod_bytes));
            }
        } else {
            // Large single module: split across batches without splitting individual files.
            let mut cur_set = BTreeSet::new();
            let mut cur_bytes = 0usize;
            for f in mod_files {
                if !cur_set.is_empty() && cur_bytes + f.text.len() > batch_budget {
                    batches.push((vec![module.clone()], cur_set, cur_bytes));
                    cur_set = BTreeSet::new();
                    cur_bytes = 0;
                }
                cur_set.insert(f.path.clone());
                cur_bytes += f.text.len();
            }
            if !cur_set.is_empty() {
                batches.push((vec![module], cur_set, cur_bytes));
            }
        }
    }

    if batches.len() <= 1 {
        return None;
    }

    // Cap total batch count by merging trailing batches into the last one; get_diff handles any remainder there.
    while batches.len() > MAX_BATCHES {
        let tail = batches.pop().unwrap();
        let last = batches.last_mut().unwrap();
        for m in tail.0 {
            if !last.0.contains(&m) {
                last.0.push(m);
            }
        }
        last.1.extend(tail.1);
        last.2 += tail.2;
    }

    Some(
        batches
            .into_iter()
            .map(|(mods, paths, _)| {
                let label = if mods.len() <= 3 {
                    mods.join(", ")
                } else {
                    format!("{}, … (+{})", mods[..2].join(", "), mods.len() - 2)
                };
                (label, paths)
            })
            .collect(),
    )
}

fn summarize_prior_findings(findings: &[crate::review::Finding]) -> String {
    let mut out = String::new();
    for f in findings.iter().take(40) {
        out.push_str(&format!(
            "- [{}] {}:{} {}\n",
            f.severity, f.path, f.line, f.title
        ));
    }
    if findings.len() > 40 {
        out.push_str(&format!("- … and {} more\n", findings.len() - 40));
    }
    out
}

fn merge_batch_outcomes(
    outcomes: Vec<(String, Outcome)>,
    all_files: &[FileDiff],
    wt: &Path,
    extra_unable: Option<String>,
    en: bool,
) -> Outcome {
    let mut combined_seen = BTreeSet::new();
    let mut missing_ranges = HashMap::new();
    let mut findings: Vec<crate::review::Finding> = Vec::new();
    let mut by_location = HashMap::<_, usize>::new();
    let mut by_id = HashMap::<String, usize>::new();
    let mut resolved: Vec<crate::review::Resolution> = Vec::new();
    let mut seen_resolved = std::collections::HashSet::new();
    let mut summaries: Vec<String> = Vec::new();
    let mut unable_reasons: Vec<String> = Vec::new();
    let mut merged = Verdict::default();
    let mut approve_recommended = true;
    let mut requests = 0u64;
    let mut input = 0u64;
    let mut cached: Option<u64> = None;
    let mut output: Option<u64> = None;
    let mut partial_usage = false;
    let mut model = String::new();

    for (label, o) in outcomes {
        if model.is_empty() && !o.model.is_empty() {
            model = o.model;
        }
        requests += o.requests;
        input += o.input;
        if let Some(c) = o.cached {
            *cached.get_or_insert(0) += c;
        }
        if let Some(out) = o.output {
            *output.get_or_insert(0) += out;
        }
        partial_usage |= o.partial_usage;
        combined_seen.extend(o.seen);
        missing_ranges.extend(o.missing_ranges);
        merged.add_verification_notes(&o.verdict.verification_notes);
        approve_recommended &= o.verdict.approve_recommended;
        let s = o.verdict.summary.trim();
        if !s.is_empty() {
            summaries.push(format!("[{label}] {s}"));
        }
        let u = o.verdict.unable_reason.trim();
        if !u.is_empty() {
            unable_reasons.push(format!("[{label}] {u}"));
        }
        for f in o.verdict.findings {
            let (path, title) = f.subject();
            let key = (path.to_owned(), f.line, title.to_owned());
            let id = f.issue_id.trim().to_owned();
            let prior = by_id.get(&id).copied().or_else(|| {
                by_location.get(&key).copied().filter(|&i| {
                    id.is_empty() || findings[i].issue_id.is_empty() || findings[i].issue_id == id
                })
            });
            let i = prior.unwrap_or(findings.len());
            by_location.insert(key, i);
            if !id.is_empty() {
                by_id.insert(id, i);
            }
            if prior.is_none() {
                findings.push(f);
                continue;
            }
            if findings[i].merge_duplicate(f) {
                // Contradictory attribution needs a human decision, not a
                // synthetic finding combining unrelated evidence and severity.
                approve_recommended = false;
            }
        }
        for r in o.verdict.resolved {
            if seen_resolved.insert(r.issue_id.clone()) {
                resolved.push(r);
            }
        }
    }
    // If any batch kept an earlier issue open, drop conflicting resolutions from other batches
    // so review::reconcile never rejects the merged verdict for "finding both resolved and open".
    resolved.retain(|r| !by_id.contains_key(r.issue_id.trim()));
    if let Some(note) = extra_unable.filter(|s| !s.trim().is_empty()) {
        unable_reasons.push(note);
    }

    let tools = Tools::new(wt, all_files.to_vec(), result_max(OPEN_WINDOW));
    let (unseen_hold, unseen_minor) = unseen(&tools, &combined_seen);
    if !unseen_hold.is_empty()
        || !unseen_minor.is_empty()
        || findings.iter().any(crate::review::blocks_approval)
    {
        approve_recommended = false;
    }
    let sep = if en { " " } else { "；" };
    let summary = summaries.join(sep);
    let unable_reason = unable_reasons.join(sep);
    if !unable_reason.is_empty() {
        approve_recommended = false;
    }

    Outcome {
        verdict: Verdict {
            resolved,
            summary,
            findings,
            approve_recommended,
            unable_reason,
            ..merged
        },
        model,
        requests,
        input,
        cached,
        output,
        partial_usage,
        unseen: unseen_hold,
        unseen_minor,
        missing_ranges,
        seen: combined_seen,
    }
}

// Within the hard recheck deadline, reserve up to a minute for the verdict.
// Also cap the last tool-enabled request so a slow response cannot eat the reserve.
fn recheck_tool_limit(limit: Duration) -> Duration {
    limit - (limit / 3).min(Duration::from_secs(60))
}

#[allow(clippy::too_many_arguments)]
fn converse(
    cfg: &Config,
    pr: &Pr,
    wt: &Path,
    ctx: &Path,
    discussion: &str,
    platform: &str,
    with_tools: bool,
    start: Instant,
    batch: Option<&BatchSpec<'_>>,
    batch_deadline: Option<Duration>,
    files: &[FileDiff],
) -> Result<Ended> {
    let en = cfg.language == "en";
    let key = pr.tracking_key();
    // the review's time limit: past it the tools are withdrawn and one last request (at most 5 minutes) may answer,
    // which keeps the review well inside the limit after which the worker takes it for dead and queues it again
    let total_limit = Duration::from_secs_f64(cfg.review.timeout_min * 60.0);
    let limit = batch_deadline.map_or(total_limit, |d| d.min(total_limit));
    // The optional second pass shares the primary review's time limit.
    // No extra closing request or transport retries after exhausting it.
    let recheck = ctx.join(crate::review::RECHECK).is_file();
    let hard_deadline = recheck || cfg.task.is_some();
    let tool_limit = if hard_deadline {
        recheck_tool_limit(limit)
    } else {
        limit
    };
    let mut late_sent = false;
    // a request that broke off (timed out at the limit, or the network) after some reading: withdraw and ask once
    let mut broke_off = false;
    let mut gateway_recovery_available = !recheck && !cfg.assignment.is_empty();
    let mut recovering_gateway = false;
    let window = start_window(cfg);
    let defs = if with_tools { size(&Tools::defs()) } else { 0 };
    let rmax = result_max(window);
    let space = window.saturating_sub(reserve(window) + SYSTEM.len() + 64 + defs);
    let incremental = builds_on_last(ctx, with_tools, space);
    let prep = message_for_batch(
        cfg,
        pr,
        ctx,
        discussion,
        platform,
        with_tools,
        space,
        rmax,
        incremental,
        batch,
        files,
    );
    trace::emit(pr, "api.context", || {
        json!({
            "model": cfg.review.api.model, "protocol": cfg.review.api.protocol,
            "tools": with_tools, "incremental": incremental, "window_bytes": window,
            "prompt_bytes": prep.user.len(), "files": files.len(),
            "included": prep.included.len(), "previous": prep.before.len(),
            "discussion_bytes": discussion.len(),
            "batch": batch.map(|b| format!("{}/{}", b.index + 1, b.total))
        })
    });
    let batch_scope = batch.map(|b| &b.paths);
    let mut t = Talk {
        cfg,
        pr,
        ctx,
        discussion,
        platform,
        with_tools,
        incremental,
        batch,
        grown: 0,
        turns: 0,
        window,
        narrowed: 0,
        defs,
        msgs: vec![
            json!({"role": "system", "content": SYSTEM}),
            json!({"role": "user", "content": prep.user}),
        ],
        calls: vec![],
        inline: prep.included,
        seen_ranges: vec![],
        // what the last review or earlier batches saw counts as seen
        seen_inline: prep.before.into_iter().collect(),
        tools: Tools::new(wt, files.to_vec(), rmax),
    };
    t.size_pages();
    let mut requests = 0u64;
    let (mut input, mut cached, mut output) = (0u64, None::<u64>, None::<u64>);
    let mut partial_usage = false;
    // whether the endpoint has answered at all yet
    let mut answered = false;
    let (mut closing, mut json_mode, mut fixed) = (false, true, false);
    // how many times we nudged the model to keep reading unseen files instead of giving up early
    let mut continue_nudges = 0usize;
    let mut covered_turns = 0usize;
    let mut last_nudge_unseen = usize::MAX;
    // after the tools were withdrawn: how often the model still called one
    let mut ignored = 0;
    // calls already run (name and arguments), and how many turns in a row ran none that was new
    let mut ran: std::collections::HashSet<String> = Default::default();
    let mut stale = 0;
    let extra = cfg.review.api.extra()?;
    // temperature 0 unless review.api.params says otherwise
    let scope = |param: &'static str| {
        let (url, model) = endpoint(cfg);
        (url, model, cfg.review.api.protocol.clone(), param)
    };
    let use_default = |param| {
        !extra.contains_key(param) && !rejected_defaults().lock().unwrap().contains(&scope(param))
    };
    let mut temperature = use_default("temperature");
    let chat = matches!(cfg.review.api.protocol.as_str(), "" | "openai");
    let mut stream = chat && use_default("stream");
    let mut stream_options = use_default("stream_options");
    // OpenAI routes requests with the same key to the same cache, and relays keep them on the same upstream account:
    // without it the requests of one review can land where the conversation so far was never cached
    let mut cache_key = matches!(
        cfg.review.api.protocol.as_str(),
        "" | "openai" | "openai-responses"
    )
    .then(|| cache_key(pr, batch.map(|b| b.index)))
    .filter(|_| use_default("prompt_cache_key"));
    loop {
        if crate::util::stop_requested(&key) {
            bail!("the review was stopped");
        }
        let late = start.elapsed() >= limit;
        if late && (hard_deadline || late_sent) {
            bail!(
                "the API review did not finish within {} minutes",
                cfg.review.timeout_min
            );
        }
        let finish_recheck =
            hard_deadline && tool_limit.saturating_sub(start.elapsed()) <= Duration::from_secs(5);
        if with_tools && !closing && (late || finish_recheck) {
            closing = true;
            t.msgs.push(json!({"role": "user", "content": if en {
                "Time is up. Reply now with the JSON verdict, based on what you have seen; if files you did not see could change it, say so in unable_reason."
            } else {
                "时间到了。请根据已经看到的内容，现在只回复 JSON 结论；没看到的文件如果可能影响结论，在 unable_reason 里说明。"
            }}));
        }
        t.fit()?;
        let mut body = json!({
            "model": cfg.review.api.model,
            "messages": t.msgs,
        });
        if stream {
            body["stream"] = json!(true);
            if stream_options {
                body["stream_options"] = json!({"include_usage": true});
            }
        }
        if temperature {
            body["temperature"] = json!(0);
        }
        if let Some(k) = &cache_key {
            body["prompt_cache_key"] = json!(k);
        }
        if with_tools && ignored == 0 {
            body["tools"] = Tools::defs();
            body["tool_choice"] = json!(if closing { "none" } else { "auto" });
        } else if !with_tools && json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        if let Value::Object(b) = &mut body {
            for (k, v) in &extra {
                if v.is_null() || (chat && k == "stream_options" && !stream) {
                    b.remove(k);
                } else {
                    b.insert(k.clone(), v.clone());
                }
            }
        }
        let sent = size(&body["messages"]);
        let timeout = if hard_deadline {
            let deadline = if with_tools && !closing {
                tool_limit
            } else {
                limit
            };
            let left = deadline.saturating_sub(start.elapsed());
            if left.is_zero() {
                if with_tools && !closing {
                    // Building the request used the last of the tool budget.
                    continue;
                }
                bail!("no time left for recheck");
            }
            left
        } else if late {
            late_sent = true;
            limit.clamp(Duration::from_secs(60), Duration::from_secs(300))
        } else {
            let left = limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                continue;
            }
            left
        };
        requests += 1;
        trace::emit(pr, "api.request", || {
            json!({
                "request": requests, "messages_bytes": sent, "window_bytes": t.window,
                "tool_rounds": t.turns, "closing": closing, "stream": stream,
                "timeout_ms": timeout.as_millis()
            })
        });
        let request_started = Instant::now();
        // The delayed replay uses one normal, metered request without
        // starting another chain of short transport retries.
        let result = post(cfg, &body, timeout, !recheck && !recovering_gateway);
        recovering_gateway = false;
        trace::emit(pr, "api.response", || {
            let mut data =
                json!({"request": requests, "elapsed_ms": request_started.elapsed().as_millis()});
            match &result {
                Ok(response) => {
                    let choice = &response["choices"][0];
                    let usage = &response["usage"];
                    let finish = choice["finish_reason"]
                        .as_str()
                        .filter(|s| {
                            matches!(*s, "stop" | "length" | "tool_calls" | "content_filter")
                        })
                        .unwrap_or("other");
                    data["finish"] = json!(finish);
                    data["tool_calls"] = json!(choice["message"]["tool_calls"]
                        .as_array()
                        .map_or(0, Vec::len));
                    data["input_tokens"] = json!(usage["prompt_tokens"].as_u64());
                    data["output_tokens"] = json!(usage["completion_tokens"].as_u64());
                    data["cached_tokens"] = json!(cached_tokens(usage));
                }
                Err(PostError::Http(err)) => match err.as_ref() {
                    ureq::Error::Status(code, _) => data["http_error"] = json!(code),
                    ureq::Error::Transport(e) => {
                        data["transport_error"] = json!(true);
                        data["interrupted"] = json!(interrupted_response(e));
                    }
                },
                Err(PostError::RateLimited { .. }) => data["http_error"] = json!(429),
                Err(PostError::Other(_)) => {}
            }
            data
        });
        let retry = |reason: &'static str| {
            trace::emit(
                pr,
                "api.retry",
                || json!({"request": requests, "reason": reason}),
            );
        };
        // A first response cut off before [DONE] contains no usable
        // evidence. Discard it and repeat the original request, never a
        // JSON repair. Reject invalid streams and provider errors as usual.
        let recovery = match &result {
            Err(PostError::Http(err)) => match err.as_ref() {
                ureq::Error::Status(502..=504, _) => Some("child_gateway_recovery"),
                ureq::Error::Transport(e) if !answered && interrupted_response(e) => {
                    Some("child_first_response_interrupted")
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(reason) = recovery.filter(|_| {
            gateway_recovery_available
                && !late_sent
                && timeout.saturating_sub(request_started.elapsed())
                    > CHILD_GATEWAY_DELAY + Duration::from_secs(15)
        }) {
            drop(result);
            retry(reason);
            partial_usage = true;
            gateway_recovery_available = false;
            recovering_gateway = true;
            wait_for_relay(cfg, &key)?;
            continue;
        }
        let res = match result {
            Ok(v) => v,
            Err(PostError::RateLimited { retry_at }) => {
                return Err(super::TransientService::at("HTTP 429", retry_at).into());
            }
            Err(PostError::Http(err)) => match *err {
                ureq::Error::Status(code, r) => {
                    let text = r.into_string().unwrap_or_default();
                    if let Some(hint) = native_gemini_hint(&cfg.review.api, code, &text) {
                        return Err(native_protocol_error(cfg, code, hint));
                    }
                    if let Some(hint) = openai_responses_hint(&cfg.review.api, code, &text) {
                        bail!("HTTP {code} · {}", crate::i18n::t(&cfg.language, hint));
                    }
                    if too_long(code, &text) {
                        t.narrow(after_refusal(&text, sent), &key)?;
                        retry("context_limit");
                        late_sent = false;
                        continue;
                    }
                    if stream && matches!(code, 400 | 422) {
                        if let Some(param) = api_stream::rejected_parameter(&text)
                            .filter(|p| *p == "stream" || stream_options)
                        {
                            if param == "stream" {
                                stream = false;
                                retry("unsupported_stream");
                            } else {
                                stream_options = false;
                                retry("unsupported_stream_options");
                            }
                            rejected_defaults().lock().unwrap().insert(scope(param));
                            late_sent = false;
                            continue;
                        }
                    }
                    match code {
                        // a model that takes no temperature (newer reasoning models): the default goes, once
                        400 | 422 if temperature && text.to_lowercase().contains("temperature") => {
                            retry("unsupported_temperature");
                            crate::info!(
                                "{key}: the model does not take a temperature; asking again without it"
                            );
                            rejected_defaults()
                                .lock()
                                .unwrap()
                                .insert(scope("temperature"));
                            temperature = false;
                            late_sent = false;
                            continue;
                        }
                        // a server that does not know the cache key: without it, once
                        400 | 422 if cache_key.is_some() && text.contains("prompt_cache_key") => {
                            retry("unsupported_prompt_cache_key");
                            crate::info!("{key}: the API does not take prompt_cache_key; asking again without it");
                            rejected_defaults()
                                .lock()
                                .unwrap()
                                .insert(scope("prompt_cache_key"));
                            cache_key = None;
                            late_sent = false;
                            continue;
                        }
                        // tools not supported by this server: once, at the start
                        400 | 422 if with_tools && !answered && rejects_tools(&text) => {
                            retry("unsupported_tools");
                            return Ok(Ended::NoTools);
                        }
                        // a server that rejects tool_choice "none": ask once more without the tools
                        400 | 422
                            if with_tools
                                && closing
                                && ignored == 0
                                && text.contains("tool_choice") =>
                        {
                            retry("unsupported_tool_choice");
                            ignored = 1;
                            continue;
                        }
                        400 | 422
                            if !with_tools && json_mode && text.contains("response_format") =>
                        {
                            retry("unsupported_response_format");
                            json_mode = false;
                            continue;
                        }
                        _ => bail!(
                            "the API returned HTTP {code}: {}",
                            crate::util::truncate(text.trim(), 300)
                        ),
                    }
                }
                ureq::Error::Transport(e)
                    if with_tools
                        && !broke_off
                        && !late_sent
                        && (answered || (hard_deadline && start.elapsed() >= tool_limit))
                        && (!hard_deadline || (!closing && start.elapsed() < limit)) =>
                {
                    crate::warn!("{key}: an API request broke off ({e}); asking for the verdict");
                    retry("transport_interrupted");
                    broke_off = true;
                    if !closing {
                        closing = true;
                        t.msgs.push(json!({"role": "user", "content": if en {
                            "Time is up. Reply now with the JSON verdict, based on what you have seen; if files you did not see could change it, say so in unable_reason."
                        } else {
                            "时间到了。请根据已经看到的内容，现在只回复 JSON 结论；没看到的文件如果可能影响结论，在 unable_reason 里说明。"
                        }}));
                    }
                    // Only the primary review gets extra time past the limit.
                    late_sent = false;
                    continue;
                }
                e => bail!("cannot reach the API: {e}"),
            },
            Err(PostError::Other(msg)) => bail!("{msg}"),
        };
        // a server that cuts a long prompt silently (Ollama) still counts what it kept
        if let Some(n) = res["usage"]["prompt_tokens"].as_u64() {
            let n = n as usize;
            if suspect_truncation(&cfg.review.api.base_url, sent, n) {
                crate::warn!(
                    "{key}: the API counted {n} prompt tokens for {} KB; it cut the prompt",
                    sent / 1024
                );
                t.narrow(n * BYTES_PER_TOKEN * 9 / 10, &key)?;
                retry("prompt_truncated");
                late_sent = false;
                continue;
            }
        }
        answered = true;
        if let Some(inputs) = &cfg.inputs {
            inputs.reported(res["model"].as_str().unwrap_or_default());
            inputs
                .confirm(cfg.task.as_deref())
                .map_err(super::CoverageFailure::from)?;
        }
        t.delivered()?;
        let prompt = res["usage"]["prompt_tokens"].as_u64();
        partial_usage |= prompt.is_none() || res["usage"]["completion_tokens"].as_u64().is_none();
        input += prompt.unwrap_or(0);
        if let Some(n) = res["usage"]["completion_tokens"].as_u64() {
            *output.get_or_insert(0) += n;
        }
        // OpenAI's field; DeepSeek and Moonshot name it their own way
        let u = &res["usage"];
        if let Some(c) = cached_tokens(u) {
            *cached.get_or_insert(0) += c;
        }
        // a server that answers an error with status 200 (some relays do): say what it said
        if res["choices"].as_array().is_none_or(|c| c.is_empty()) && !res["error"].is_null() {
            bail!("the API replied with an error: {}", said(&res["error"]));
        }
        let m = &res["choices"][0]["message"];
        if let Some(calls) = m["tool_calls"].as_array().filter(|c| !c.is_empty()) {
            if !with_tools {
                bail!("the API reply has no message content");
            }
            if closing {
                // tool_choice "none" ignored: next time without the tools at all, then give up
                ignored += 1;
                if ignored > 1 {
                    bail!("the model kept calling tools after they were withdrawn");
                }
            }
            let mut fresh = false;
            let mut a = m.clone();
            a["role"] = json!("assistant");
            t.msgs.push(a);
            for (i, c) in calls.iter().enumerate() {
                let name = c["function"]["name"].as_str().unwrap_or("").to_string();
                let args = match &c["function"]["arguments"] {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    v => v.to_string(),
                };
                let out = if closing {
                    if en {
                        "No more tool calls. Reply now with the JSON verdict.".to_string()
                    } else {
                        "不能再调用工具了。现在只回复 JSON 结论。".to_string()
                    }
                } else {
                    // a call the model already got the result of (still above, or taken out after it got it): not run
                    // again, which in a small context would push out what it got next and go round in circles
                    let same = |x: &Call| x.name == name && same_args(&x.args, &args);
                    if let Some(x) = t
                        .calls
                        .iter()
                        .find(|x| same(x) && (x.delivered || !x.removed))
                    {
                        let text = match (x.removed, en) {
                            (false, true) => "Not run again: its result is already above in this conversation.",
                            (false, false) => "没有再执行：它的结果已经在上面的对话里了。",
                            (true, true) => "Not run again: you got its result earlier; it was taken out to fit your context. Go on with what you have not seen yet and rely on your notes.",
                            (true, false) => "没有再执行：你之前已经拿到过它的结果，为了放进上下文已移出。请继续看还没看过的内容，这部分靠你的笔记。",
                        };
                        trace::tool(pr, requests, &name, "duplicate", 0, Duration::ZERO);
                        t.msgs.push(
                            json!({"role": "tool", "tool_call_id": c["id"], "content": text}),
                        );
                        continue;
                    }
                    if !t.make_room(name == "get_diff", calls.len() - i - 1) {
                        trace::tool(pr, requests, &name, "deferred", 0, Duration::ZERO);
                        t.msgs.push(json!({"role": "tool", "tool_call_id": c["id"], "content": if en {
                            "Not run: the results of this turn already fill your context. Ask for it again in your next turn."
                        } else {
                            "未执行：这一轮的结果已经占满你的上下文。下一轮再调用一次。"
                        }}));
                        continue;
                    }
                    if ran.insert(format!("{name} {args}")) {
                        fresh = true;
                    }
                    let tool_started = Instant::now();
                    let out = t.tools.call(&name, &args);
                    let status = if out.starts_with("error:") {
                        "error"
                    } else {
                        "ok"
                    };
                    trace::tool(
                        pr,
                        requests,
                        &name,
                        status,
                        out.len(),
                        tool_started.elapsed(),
                    );
                    t.calls.push(Call {
                        idx: t.msgs.len(),
                        name,
                        args,
                        ranges: t.tools.last_ranges.clone(),
                        removed: false,
                        delivered: false,
                    });
                    out
                };
                t.msgs
                    .push(json!({"role": "tool", "tool_call_id": c["id"], "content": out}));
            }
            // this turn: the model's message and its results (making room only took out older ones)
            t.grown += t.msgs[t.last_answer()..].iter().map(size).sum::<usize>();
            t.turns += 1;
            // asking for the same things over and over (what it got does not stay in a small context): no progress
            stale = if fresh { 0 } else { stale + 1 };
            if !closing && !cfg.assignment.is_empty() && t.remaining_unseen(batch_scope).is_empty()
            {
                covered_turns += 1;
            }
            if !closing && covered_turns >= CHILD_CONTEXT_TURNS {
                closing = true;
                trace::emit(
                    pr,
                    "api.child_verdict",
                    || json!({"request": requests, "covered_turns": covered_turns}),
                );
                t.msgs.push(json!({"role":"user", "content": if en {
                    "All assigned diffs have been delivered. Give the JSON verdict now using the evidence collected. Reserve unable_reason for missing essential static evidence. Put optional runtime checks in verification_notes."
                } else {
                    "已送达全部分配的补丁。请根据已有证据给出 JSON 结论，缺少关键静态证据时填写 unable_reason，运行验证建议放入 verification_notes。"
                }}));
            } else if stale >= STALE_TURNS && !closing {
                crate::warn!(
                    "{key}: the model keeps asking for what it already got; asking for the verdict"
                );
                closing = true;
                t.msgs.push(json!({"role": "user", "content": if en {
                    "You keep asking for what you already got. Reply now with the JSON verdict, based on what you have seen; if files you did not see could change it, say so in unable_reason."
                } else {
                    "你一直在重复要已经给过的内容。请根据已经看到的内容，现在只回复 JSON 结论；没看到的文件如果可能影响结论，在 unable_reason 里说明。"
                }}));
            } else if !closing && t.turns == BATCH_REMINDER_TURN {
                let remaining = t.remaining_unseen(batch_scope);
                trace::emit(
                    pr,
                    "api.batch_reminder",
                    || json!({"request": requests, "turn": t.turns, "unseen": remaining.len()}),
                );
                let hint = if remaining.is_empty() {
                    if en {
                        "Check which changed files and earlier issues still need evidence. If coverage is complete, give the concise JSON verdict now. Otherwise batch independent lookups for the remaining questions in one turn. Use existing results for facts already checked. Record essential static gaps in unable_reason and runtime checks in verification_notes.".to_string()
                    } else {
                        "核对还有哪些改动文件和历史问题缺证据。已覆盖就直接给精简 JSON 结论。还有具体疑点时，把独立查询放在同一轮，已核实的事实复用已有结果。关键静态证据缺口写入 unable_reason，运行验证建议放入 verification_notes。".to_string()
                    }
                } else {
                    let sample = format_unseen_sample(&remaining, &t.missing_ranges(), en);
                    if en {
                        format!(
                            "You still have {} unread changed file(s) ({sample}) and plenty of review time left. Do NOT stop early or fill unable_reason yet—continue reading them by batching independent lookups in parallel (pass `paths` to get_diff to read several small files per call). Note findings as you go.",
                            remaining.len()
                        )
                    } else {
                        format!(
                            "还有 {} 个改动文件未读（{sample}），且审查时间还很充裕。不要提前结束或写 unable_reason，请把独立查询放在同一轮并行调用（小文件用 get_diff 的 `paths` 数组批量拉取）继续补读，并边看边记下发现。",
                            remaining.len()
                        )
                    }
                };
                t.msgs.push(json!({"role": "user", "content": hint}));
            }
            continue;
        }
        let text = &message_text(m);
        let finish = res["choices"][0]["finish_reason"].as_str().unwrap_or("");
        if text.trim().is_empty() && (fixed || finish == "length") {
            bail!("{}", empty_reply(&res));
        }
        match verdict_from_text(text) {
            Ok(verdict) => {
                let seen_set = t.seen();
                let (unseen_hold, unseen_minor) = unseen(&t.tools, &seen_set);
                let remaining = t.remaining_unseen(batch_scope);
                // Guard against premature give-up: when the model stops early while unread diffs remain
                // and plenty of time is left—either with `unable_reason` or after doing tool turns—nudge
                // it to keep reading instead of accepting a partial verdict.
                let time_left = limit.saturating_sub(start.elapsed());
                let enough_time = time_left >= Duration::from_secs(60)
                    && start.elapsed().as_secs_f64() < limit.as_secs_f64() * 0.75;
                let made_progress = remaining.len() < last_nudge_unseen;
                // Trigger on explicit `unable_reason`, or on silent early stop when the model skipped
                // whole files without fetching even a single page of them.
                let unstarted = remaining
                    .iter()
                    .any(|p| !t.seen_ranges.iter().any(|(sp, _, _)| sp == p));
                let early_stop = !verdict.unable_reason.trim().is_empty() || unstarted;
                if with_tools
                    && !closing
                    && early_stop
                    && !remaining.is_empty()
                    && enough_time
                    && continue_nudges < MAX_CONTINUE_NUDGES
                    && made_progress
                {
                    continue_nudges += 1;
                    last_nudge_unseen = remaining.len();
                    trace::emit(
                        pr,
                        "api.continue_nudge",
                        || json!({"request": requests, "nudge": continue_nudges, "unseen": remaining.len()}),
                    );
                    let sample = format_unseen_sample(&remaining, &t.missing_ranges(), en);
                    t.msgs.push(json!({"role": "assistant", "content": text}));
                    t.msgs.push(json!({"role": "user", "content": if en {
                        format!(
                            "You still have time left and {} changed file(s) whose diff has not been fetched yet ({sample}). Please do not give up early—continue inspecting the remaining diffs by calling get_diff (use `paths` to batch small files and issue multiple calls in one turn), then provide the complete JSON verdict.",
                            remaining.len()
                        )
                    } else {
                        format!(
                            "审查时间还充足，还有 {} 个改动文件的 diff 未读取（{sample}）。请不要提前放弃，继续用 get_diff 批量读取剩余文件（小文件传 `paths` 数组并在同一轮并行调用），审完后再给出完整的 JSON 结论。",
                            remaining.len()
                        )
                    }}));
                    continue;
                }
                return Ok(Ended::Done(Box::new(Outcome {
                    verdict,
                    model: res["model"].as_str().unwrap_or("").to_string(),
                    requests,
                    input,
                    cached,
                    output,
                    partial_usage,
                    unseen: unseen_hold,
                    unseen_minor,
                    missing_ranges: t.missing_ranges(),
                    seen: seen_set,
                })));
            }
            // cut off by the output limit: asking again gets the same cut
            Err(e) if finish == "length" => {
                trace::emit(
                    pr,
                    "api.truncated",
                    || json!({"request": requests, "reply_bytes": text.len()}),
                );
                bail!("the reply was cut off at the model's output limit (finish_reason: length) before the verdict was complete: {e}")
            }
            Err(e) if fixed => return Err(e),
            Err(_) => {
                // once: ask again for the JSON alone
                retry("invalid_verdict");
                fixed = true;
                closing = true;
                t.msgs.push(json!({"role": "assistant", "content": text}));
                t.msgs.push(json!({"role": "user", "content": if en {
                    "That was not the JSON verdict. Reply with exactly one JSON object that follows the schema, and nothing else."
                } else {
                    "上一条回复不是要求的 JSON 结论。只回复一个符合 Schema 的 JSON 对象，不要其他文字。"
                }}));
            }
        }
    }
}

/// The prompt cache key of a review: the same for every request about one commit of one PR (and batch, when split),
/// and saying nothing about the repository to the endpoint.
fn cache_key(pr: &Pr, batch: Option<usize>) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (pr.key(), &pr.head, batch).hash(&mut h);
    format!("nod-{:016x}", h.finish())
}

/// One of the extra endpoints (`api:<id>` from `review.apis`): the same engine, on that endpoint's settings.
pub struct ApiAt(pub String);

impl Engine for ApiAt {
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        platform: &str,
    ) -> Result<Verdict> {
        let a = cfg
            .api_for(&self.0)
            .ok_or_else(|| anyhow!("review engine {:?} is not set up", self.0))?;
        let mut c = cfg.clone();
        c.review.api = a.clone();
        let mut v = Api.ask(&c, pr, wt, ctx, discussion, platform)?;
        v.meta.engine = self.0.clone();
        Ok(v)
    }
}

impl Api {
    /// Run a large PR as module-grouped batches when its pending diffs far exceed a single message window.
    /// Returns `None` when a single conversation is enough.
    #[allow(clippy::too_many_arguments)]
    fn try_batched(
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        platform: &str,
        start: Instant,
        files: &[FileDiff],
    ) -> Result<Option<Outcome>> {
        let window = start_window(cfg);
        if window < BATCH_MIN_WINDOW {
            return Ok(None);
        }
        let defs = size(&Tools::defs());
        let space = window.saturating_sub(reserve(window) + SYSTEM.len() + 64 + defs);
        let incremental = builds_on_last(ctx, true, space);
        let mut covered_before: BTreeSet<String> = BTreeSet::new();
        if incremental {
            if let Some(prev) = crate::review::Previous::read(ctx) {
                let changed = crate::review::Previous::changed_files(ctx);
                let previous_unseen = prev
                    .unseen
                    .iter()
                    .chain(prev.unseen_minor.iter())
                    .collect::<BTreeSet<_>>();
                for f in files {
                    if !changed.contains(&f.path) && !previous_unseen.contains(&f.path) {
                        covered_before.insert(f.path.clone());
                    }
                }
            }
        }
        let estimate_room = |win: usize| -> usize {
            let rm = result_max(win);
            let sp = win.saturating_sub(reserve(win) + SYSTEM.len() + 64 + defs);
            let inc = builds_on_last(ctx, true, sp);
            let sample = message_for_batch(
                cfg, pr, ctx, discussion, platform, true, sp, rm, inc, None, files,
            );
            (sp * 9 / 10)
                .saturating_sub(
                    sample.user.len().saturating_sub(
                        files
                            .iter()
                            .filter(|f| sample.included.contains(&f.path))
                            .map(|f| f.text.len())
                            .sum::<usize>(),
                    ) + 64,
                )
                .saturating_sub((4 * rm).min(sp / 2))
        };
        let base_room = estimate_room(window);
        let Some(mut pending_batches) = plan_batches(files, &covered_before, base_room) else {
            return Ok(None);
        };
        let mut total = pending_batches.len();
        crate::info!(
            "{}: large PR ({} files); reviewing in {} module batches",
            pr.key(),
            files.len(),
            total
        );
        trace::emit(pr, "api.batch_plan", || {
            json!({
                "batches": total,
                "files": files.len(),
                "labels": pending_batches.iter().map(|(l, p)| format!("{l} ({})", p.len())).collect::<Vec<_>>()
            })
        });
        let total_limit = Duration::from_secs_f64(cfg.review.timeout_min * 60.0);
        let mut already_covered = covered_before;
        let history_ids = crate::review::Previous::issue_ids(ctx);
        let mut prior_findings: Vec<crate::review::Finding> = Vec::new();
        let mut outcomes: Vec<(String, Outcome)> = Vec::new();
        let mut extra_unable: Option<String> = None;
        let mut last_window = window;
        let mut idx = 0usize;
        let en = cfg.language == "en";

        while !pending_batches.is_empty() {
            if crate::util::stop_requested(&pr.tracking_key()) {
                bail!("the review was stopped");
            }
            if start.elapsed() >= total_limit {
                extra_unable = Some(if en {
                    format!(
                        "Completed {idx}/{total} batches before the review time limit; remaining batches were not run."
                    )
                } else {
                    format!("达到审查时间上限，已完成 {idx}/{total} 批，其余批次未执行。")
                });
                break;
            }
            let (label, paths) = pending_batches.remove(0);
            let remaining_batches = (pending_batches.len() + 1) as f64;
            let remaining_time = total_limit.saturating_sub(start.elapsed());
            // Give each batch its fair share plus a little slack, capped by the total review deadline.
            let slice = Duration::from_secs_f64(
                (remaining_time.as_secs_f64() / remaining_batches * 1.25).max(60.0),
            );
            let deadline = (start.elapsed() + slice).min(total_limit);
            let prior_notes = summarize_prior_findings(&prior_findings);
            let spec = BatchSpec {
                index: idx,
                total,
                label: label.clone(),
                paths,
                already_covered: &already_covered,
                prior_notes: &prior_notes,
            };
            match converse(
                cfg,
                pr,
                wt,
                ctx,
                discussion,
                platform,
                true,
                start,
                Some(&spec),
                Some(deadline),
                files,
            ) {
                Ok(Ended::Done(mut o)) => {
                    // Two batches may both number their first new issue "1".
                    // Discard untrusted IDs before grouping by ID can lose a finding.
                    for f in &mut o.verdict.findings {
                        f.normalize_open_id(&history_ids);
                    }
                    already_covered.extend(o.seen.iter().cloned());
                    prior_findings.extend(o.verdict.findings.iter().cloned());
                    outcomes.push((label, *o));
                    idx += 1;
                    // If the endpoint turned out to have a smaller context window than assumed,
                    // replan the remaining batches for the learned window so later batches fit cleanly.
                    let now_window = start_window(cfg);
                    if now_window < last_window && !pending_batches.is_empty() {
                        last_window = now_window;
                        if let Some(replanned) =
                            plan_batches(files, &already_covered, estimate_room(now_window))
                        {
                            let cap = MAX_BATCHES.saturating_sub(idx).max(1);
                            let mut next = replanned;
                            while next.len() > cap {
                                let tail = next.pop().unwrap();
                                let last = next.last_mut().unwrap();
                                last.0 = format!("{}, {}", last.0, tail.0);
                                last.1.extend(tail.1);
                            }
                            pending_batches = next;
                            total = idx + pending_batches.len();
                            crate::info!(
                                "{}: replanned remaining review into {} batch(es) for {} KB window",
                                pr.key(),
                                pending_batches.len(),
                                now_window / 1024
                            );
                        }
                    }
                }
                Ok(Ended::NoTools) => {
                    // Endpoint rejects tools: fall back to the normal single-pass no-tools path.
                    return Ok(None);
                }
                Err(e) => {
                    if crate::util::stop_requested(&pr.tracking_key())
                        || outcomes.is_empty()
                        || fatal_batch_error(&e)
                    {
                        return Err(e);
                    }
                    crate::warn!(
                        "{}: batch {}/{} ({label}) failed ({e:#}); keeping {} completed batch(es)",
                        pr.key(),
                        idx + 1,
                        total,
                        outcomes.len()
                    );
                    extra_unable = Some(if en {
                        format!(
                            "Batch {}/{} ({label}) failed ({e}); completed {} of {total} batches.",
                            idx + 1,
                            total,
                            outcomes.len()
                        )
                    } else {
                        format!(
                            "第 {}/{} 批（{label}）失败（{e}）；仅完成 {}/{total} 批。",
                            idx + 1,
                            total,
                            outcomes.len()
                        )
                    });
                    break;
                }
            }
        }
        if outcomes.is_empty() {
            return Ok(None);
        }
        Ok(Some(merge_batch_outcomes(
            outcomes,
            files,
            wt,
            extra_unable,
            en,
        )))
    }
}

fn fatal_batch_error(err: &anyhow::Error) -> bool {
    if err.is::<super::TransientService>() || err.is::<NativeProtocolError>() {
        return true;
    }
    let msg = err.to_string();
    msg.starts_with("the API returned HTTP 401:") || msg.starts_with("the API returned HTTP 403:")
}

impl Engine for Api {
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        platform: &str,
    ) -> Result<Verdict> {
        if cfg.review.api.model.is_empty() {
            return Err(anyhow!("review.api.model is not set"));
        }
        let start = Instant::now();
        // no child process to kill: a direct approval asks this review to stop between its requests
        let _running = crate::util::track_in_process(&pr.tracking_key());
        let files = super::coverage::load(ctx).map_err(super::CoverageFailure::from)?;
        let o = match Api::try_batched(cfg, pr, wt, ctx, discussion, platform, start, &files)? {
            Some(o) => Box::new(o),
            None => match converse(
                cfg, pr, wt, ctx, discussion, platform, true, start, None, None, &files,
            )? {
                Ended::Done(o) => o,
                Ended::NoTools => {
                    crate::warn!(
                        "{}: the API rejected the request with tools; reviewing with the diff alone",
                        pr.key()
                    );
                    match converse(
                        cfg, pr, wt, ctx, discussion, platform, false, start, None, None, &files,
                    )? {
                        Ended::Done(o) => o,
                        Ended::NoTools => unreachable!("only a request with tools ends this way"),
                    }
                }
            },
        };
        if !o.unseen.is_empty() || !o.unseen_minor.is_empty() {
            let mut files = o.unseen;
            files.extend(o.unseen_minor);
            let count = files.len();
            let listed = files
                .iter()
                .take(24)
                .map(|p| describe_file(p, &o.missing_ranges))
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if count > 24 {
                format!(" and {} more", count - 24)
            } else {
                String::new()
            };
            bail!(super::CoverageFailure(format!(
                "review did not cover {count} changed file(s): {listed}{suffix}"
            )));
        }
        let mut v = o.verdict;
        // the model's own "_meta", if it wrote one, is not trusted
        v.meta = Default::default();
        let opaque = files
            .into_iter()
            .filter(|f| opaque_section(&f.text))
            .map(|f| f.path)
            .collect();
        super::coverage::mark_opaque(&mut v, opaque, cfg.language == "en");
        v.meta.duration_s = start.elapsed().as_secs();
        v.meta.turns = Some(o.requests);
        v.meta.partial_usage = o.partial_usage;
        v.meta.output_tokens = o.output;
        if o.input > 0 {
            v.meta.input_tokens = Some(o.input);
            v.meta.cached_tokens = o.cached;
            crate::info!(
                "{}: {} requests, {} input tokens, {}",
                pr.key(),
                o.requests,
                o.input,
                match o.cached {
                    Some(c) => format!(
                        "{:.1}% read from the prompt cache",
                        c as f64 * 100.0 / o.input as f64
                    ),
                    None => "the endpoint did not say how many came from its cache".into(),
                }
            );
        }
        v.meta.model = if o.model.is_empty() {
            cfg.review.api.model.clone()
        } else {
            o.model
        };
        v.meta.engine = "api".into();
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::super::api_tools::split_diff;
    use super::*;
    use crate::forge::http::fake;
    use crate::review::tests::pr;
    use std::fs;

    fn verdict(approve: bool) -> String {
        json!({"summary": "fine", "findings": [], "approve_recommended": approve, "unable_reason": ""}).to_string()
    }

    fn reply(content: &str) -> String {
        json!({"model": "deepseek-chat", "choices": [{"message": {"role": "assistant", "content": content}}]})
            .to_string()
    }

    fn call(id: &str, name: &str, args: Value) -> String {
        json!({"model": "deepseek-chat", "choices": [{"message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]}}]})
        .to_string()
    }

    fn diff_of(path: &str, lines: usize) -> String {
        let body: String = (0..lines)
            .map(|i| format!("+line {i} of {path}\n"))
            .collect();
        format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1,{lines} @@\n{body}")
    }

    /// A checkout with src/main.rs and the context files of a change to `diff`.
    fn setup(diff: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let wt = d.path().join("wt");
        let ctx = d.path().join("wt-ctx");
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::create_dir_all(&ctx).unwrap();
        fs::write(wt.join("src/main.rs"), "fn main() {\n    run();\n}\n").unwrap();
        fs::write(ctx.join("diff.patch"), diff).unwrap();
        fs::write(
            ctx.join("changed-files.z"),
            split_diff(diff)
                .iter()
                .map(|f| format!("{}\0", f.path))
                .collect::<String>(),
        )
        .unwrap();
        fs::write(ctx.join("diffstat.txt"), "src/main.rs | 3 +").unwrap();
        fs::write(ctx.join("commits.txt"), "abc fix").unwrap();
        fs::write(ctx.join("merge_base.txt"), "test-base").unwrap();
        (d, wt, ctx)
    }

    /// An endpoint that is not up yet when the request goes out (refused, or no local port free) is asked again a few
    /// times; one that never comes up fails after the last try, without hanging.
    #[test]
    fn an_endpoint_that_cannot_be_reached_is_tried_again() {
        use std::io::{Read, Write};
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let up = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            let l = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
            let (mut c, _) = l.accept().unwrap();
            let mut buf = [0u8; 65536];
            let mut got = Vec::new();
            // read the headers and the body the length says
            loop {
                let n = c.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if got.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let body = reply("{}");
            write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let cfg = config(&format!("http://127.0.0.1:{port}"), 0);
        let t = Instant::now();
        let res = post(
            &cfg,
            &json!({"model": "m", "messages": []}),
            Duration::from_secs(5),
            true,
        )
        .unwrap();
        assert_eq!(res["model"], "deepseek-chat");
        assert!(t.elapsed() >= Duration::from_millis(150));
        up.join().unwrap();

        // nobody ever listens: every try fails, then the error comes out
        let gone = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let cfg = config(&format!("http://127.0.0.1:{gone}"), 0);
        let t = Instant::now();
        let err = post(
            &cfg,
            &json!({"model": "m", "messages": []}),
            Duration::from_secs(5),
            true,
        )
        .unwrap_err();
        assert!(matches!(err, PostError::Http(e) if matches!(*e, ureq::Error::Transport(_))));
        let waited: Duration = CONNECT_RETRIES.iter().sum();
        // Windows takes about 2 s to report a refused connection on its own
        assert!(t.elapsed() >= waited && t.elapsed() < waited + Duration::from_secs(15));
    }

    /// A reply without text says what was in it instead; text in parts is read.
    #[test]
    fn an_empty_reply_says_what_came_back() {
        let parts = json!({"content": [{"type": "text", "text": "{\"a\":"}, {"type": "text", "text": "1}"}]});
        assert_eq!(message_text(&parts), "{\"a\":1}");
        let thought = json!({"choices": [{"finish_reason": "length", "message": {"content": null, "reasoning_content": "hmm"}}]});
        assert!(empty_reply(&thought).contains("used up its output limit thinking"));
        let cut = json!({"choices": [{"finish_reason": "length", "message": {"content": ""}}]});
        assert!(empty_reply(&cut).contains("cut off at the model's output limit"));
        let refused = json!({"choices": [{"finish_reason": "content_filter", "message": {"content": "", "refusal": "no"}}]});
        assert_eq!(
            empty_reply(&refused),
            "the API reply has no message content · finish_reason: content_filter · refusal: no"
        );
        let bare = json!({"id": "x", "choices": []});
        assert!(empty_reply(&bare).contains("reply: {"));
        assert_eq!(
            said(&json!({"message": "no available account", "type": "server_error"})),
            "no available account"
        );
    }

    /// A relay that answers an error with status 200: its message, not "no message content".
    #[test]
    fn an_error_sent_with_status_200_is_reported() {
        let f = fake::serve(vec![(
            ROUTE,
            200,
            json!({"error": {"message": "all accounts busy", "type": "server_error"}}).to_string(),
        )]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let cfg = config(&f.url, 0);
        let err = Api
            .ask(&cfg, &pr("a"), &wt, &ctx, "", "github")
            .unwrap_err()
            .to_string();
        assert!(err.contains("all accounts busy"), "{err}");
    }

    /// Settings for the fake at `url`; the review starts with a window of `kb` KiB (0 = as in production).
    fn config(url: &str, kb: usize) -> Config {
        START_WINDOW.with(|w| w.set(kb * 1024));
        let mut cfg = Config {
            language: "en".into(),
            ..Default::default()
        };
        cfg.review.api.base_url = format!("{url}/v1");
        cfg.review.api.model = "deepseek-chat".into();
        cfg.review.api.key = "sk-test".into();
        cfg
    }

    /// The chat requests the fake got (not the probe for Ollama's /api/ps).
    fn bodies(f: &fake::Fake) -> Vec<Value> {
        f.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.path.ends_with("/chat/completions"))
            .map(|s| serde_json::from_str(&s.body).unwrap())
            .collect()
    }

    fn tool_results(b: &Value) -> Vec<String> {
        b["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].as_str().unwrap().to_string())
            .collect()
    }

    const ROUTE: &str = "POST /v1/chat/completions";

    #[test]
    fn native_gemini_restriction_explains_the_protocol_without_redirecting_or_echoing_secrets() {
        let rejected = json!({"error":{"message":
            "antigravity account pool is restricted to native AGY harness protocols (/v1beta and /v1internal:*); cross-protocol requests are disabled. sk-test"
        }}).to_string();
        let f = fake::serve(vec![
            (ROUTE, 400, rejected.clone()),
            (ROUTE, 400, rejected),
            (ROUTE, 400, "bad model".into()),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let cfg = config(&f.url, 0);
        let review = Api
            .ask(&cfg, &pr("a"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        let test = probe(&cfg.review.api, "zh-CN").unwrap_err();
        for err in [review, test] {
            let message = err.to_string();
            assert!(message.contains("HTTP 400") && message.contains("Google GenAI"));
            assert!(message.contains("/v1beta") && !message.contains("sk-test"));
        }
        let generic = probe(&cfg.review.api, "en").unwrap_err();
        assert!(generic
            .to_string()
            .contains(&crate::i18n::t("en", "probe.params")));
        assert_eq!(bodies(&f).len(), 3);
    }

    #[test]
    fn reasoning_effort_tool_conflict_hints_openai_responses_without_echoing_secrets() {
        let rejected = json!({"error":{
            "param":"reasoning_effort",
            "message":"On this model, function tools conflict with the default 'reasoning_effort' in Chat Completions. For reasoning across tool turns, check whether /v1/responses supports your model and settings. sk-test"
        }}).to_string();
        let mut api = crate::config::ApiEngine {
            protocol: "openai".into(),
            ..Default::default()
        };
        assert_eq!(
            openai_responses_hint(&api, 400, &rejected),
            Some("api.openai_responses")
        );
        api.protocol.clear();
        assert_eq!(
            openai_responses_hint(&api, 422, &rejected),
            Some("api.openai_responses")
        );
        api.protocol = "openai-responses".into();
        assert_eq!(openai_responses_hint(&api, 400, &rejected), None);
        api.protocol = "openai".into();
        assert_eq!(
            openai_responses_hint(&api, 400, r#"{"error":{"message":"bad model"}}"#),
            None
        );

        let f = fake::serve(vec![(ROUTE, 400, rejected.clone()), (ROUTE, 400, rejected)]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let cfg = config(&f.url, 0);
        let review = Api
            .ask(&cfg, &pr("a"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        let test = probe(&cfg.review.api, "zh-CN").unwrap_err();
        let expected_en = crate::i18n::t("en", "api.openai_responses");
        let expected_zh = crate::i18n::t("zh-CN", "api.openai_responses");
        assert!(review.to_string().contains("HTTP 400"));
        assert!(review.to_string().contains(&expected_en));
        assert!(!review.to_string().contains("sk-test"));
        assert!(test.to_string().contains("HTTP 400"));
        assert!(test.to_string().contains(&expected_zh));
        assert!(!test.to_string().contains("sk-test"));
        assert_eq!(bodies(&f).len(), 2);
    }

    fn stream(chunks: &[Value]) -> fake::Route<'static> {
        let mut body = String::from(": keep-alive\r\n\r\n");
        for chunk in chunks {
            body.push_str(&format!("data: {chunk}\r\n\r\n"));
        }
        body.push_str("data: [DONE]\r\n\r\n");
        (
            ROUTE,
            200,
            body,
            vec![("Content-Type", "text/event-stream; charset=utf-8")],
        )
    }

    #[test]
    fn streamed_tools_are_reassembled_before_execution_and_usage_is_counted_once() {
        let tools = stream(&[
            json!({"choices":[{"index":0, "delta":{"role":"assistant", "reasoning_content":"check "}}]}),
            json!({"choices":[{"delta":{"reasoning_content":"both", "tool_calls":[
                {"index":1,"id":"b","type":"function","function":{"name":"get_diff","arguments":"{\"path\":"}},
                {"index":0,"id":"a","type":"function","function":{"name":"read_","arguments":"{\"path\":\"src/"}}
            ]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"function":{"name":"file","arguments":"main.rs\"}"}}
            ]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[
                {"index":1,"function":{"arguments":"\"src/main.rs\"}"}}
            ]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":510}}),
            json!({"choices":[],"usage":{"prompt_tokens":510,"completion_tokens":17,"prompt_tokens_details":{"cached_tokens":300}}}),
        ]);
        let text = verdict(true).replace("fine", "通过");
        let answer = stream(&[
            json!({"model":"grok-4.7","choices":[{"delta":{"content":&text[..5]}}]}),
            json!({"choices":[{"delta":{"content":&text[5..]},"finish_reason":"stop"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":720,"completion_tokens":33,"prompt_cache_hit_tokens":500}}),
        ]);
        let f = fake::serve_with(vec![tools, answer]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        assert_eq!(v.summary, "通过");
        assert_eq!(v.meta.model, "grok-4.7");
        assert_eq!(v.meta.input_tokens, Some(1230));
        assert_eq!(v.meta.cached_tokens, Some(800));
        assert_eq!(v.meta.output_tokens, Some(50));
        assert!(!v.meta.partial_usage);
        let b = bodies(&f);
        assert_eq!(b.len(), 2);
        assert!(b
            .iter()
            .all(|r| r["stream"] == true && r["stream_options"]["include_usage"] == true));
        let messages = &b[1]["messages"];
        assert_eq!(messages[2]["reasoning_content"], "check both");
        let calls = &messages[2]["tool_calls"];
        assert_eq!(calls[0]["function"]["name"], "read_file");
        assert_eq!(calls[1]["function"]["name"], "get_diff");
        assert!(calls[0].get("index").is_none());
        assert_eq!(messages[3]["tool_call_id"], "a");
        assert_eq!(messages[4]["tool_call_id"], "b");
        let results = tool_results(&b[1]);
        assert!(results[0].contains("fn main"));
        assert!(results[1].contains("+line 2 of src/main.rs"));
    }

    #[test]
    fn an_interrupted_stream_cannot_supply_a_verdict_or_trigger_a_json_retry() {
        for suffix in [
            "",
            "data: {broken}\n\n",
            "data: {\"error\":{\"message\":\"failed\"}}\n\ndata: [DONE]\n\n",
        ] {
            let mut response = stream(&[json!({"choices":[{"delta":{"content":verdict(true)}}]})]);
            response.2 = response.2.replace("data: [DONE]\r\n\r\n", suffix);
            let f = fake::serve_with(vec![response]);
            let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
            assert!(Api
                .ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
                .is_err());
            assert_eq!(bodies(&f).len(), 1);
        }
    }

    #[test]
    fn child_replays_a_cut_first_stream_without_trusting_partial_content_or_retrying_bad_data() {
        for (tail, retry) in [("", true), ("data: {invalid}\n\n", false)] {
            let mut interrupted =
                stream(&[json!({"choices":[{"delta":{"content":verdict(true)}}]})]);
            interrupted.2 = interrupted.2.replace("data: [DONE]\r\n\r\n", tail);
            let f = fake::serve_with(vec![
                interrupted,
                (ROUTE, 200, reply(&verdict(false)), vec![]),
            ]);
            let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
            let mut cfg = config(&f.url, 200);
            cfg.assignment = "Host assignment (module)".into();
            let result = Api.ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub");
            let sent = bodies(&f);
            if retry {
                let v = result.unwrap();
                assert!(!v.approve_recommended && v.meta.partial_usage);
                assert_eq!(sent.len(), 2);
                assert_eq!(sent[0], sent[1]);
            } else {
                assert!(result.is_err());
                assert_eq!(sent.len(), 1);
            }
        }
    }

    #[test]
    fn unsupported_stream_defaults_are_learned_separately_per_model() {
        let f = fake::serve(vec![
            (
                ROUTE,
                422,
                r#"{"error":{"message":"Unknown field","param":"stream_options.include_usage"}}"#
                    .into(),
            ),
            (
                ROUTE,
                400,
                r#"{"error":{"message":"Streaming is not supported"}}"#.into(),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let mut cfg = config(&f.url, 200);
        let ask = |cfg: &Config| Api.ask(cfg, &pr("alice"), &wt, &ctx, "", "GitHub").unwrap();
        assert!(ask(&cfg).approve_recommended);
        assert!(ask(&cfg).approve_recommended);
        cfg.review.api.model = "other".into();
        assert!(ask(&cfg).approve_recommended);
        let b = bodies(&f);
        assert_eq!(b.len(), 5);
        assert_eq!(b[0]["stream_options"]["include_usage"], true);
        assert!(b[1]["stream"] == true && b[1].get("stream_options").is_none());
        for request in &b[2..4] {
            assert!(request.get("stream").is_none() && request.get("stream_options").is_none());
            assert_eq!(request["messages"], b[0]["messages"]);
        }
        assert_eq!(b[4]["stream_options"]["include_usage"], true);
    }

    fn sample_router(root: &Path) -> crate::reviewer::Router {
        crate::reviewer::Router {
            ws: std::sync::Arc::new(crate::reviewer::Workspace {
                root: root.into(),
                account: "test".into(),
                forge: std::sync::Arc::new(crate::forge::gitea::Gitea::new(
                    "https://example.invalid",
                    "",
                )),
            }),
            platform: "Gitea",
            me: "bob".into(),
        }
    }

    #[test]
    fn independent_recheck_compares_reported_identities_and_fails_closed_for_aliases() {
        use crate::config::{AlwaysRule, Followup, PoolModel};
        use crate::reviewer::Reviewer;
        let diff = diff_of("ui/tip.tsx", 2)
            .replace("line 0 of ui/tip.tsx", "onMouseEnter={show}")
            .replace("line 1 of ui/tip.tsx", "if (e.key === 'Escape') hide()");
        let (dir, wt, ctx) = setup(&diff);
        let router = sample_router(dir.path());
        let mut sample = pr("alice");
        sample.number = 7522;
        for (model, valid) in [
            ("model-b", true),
            ("provider/deepseek-chat-high", false),
            ("deepseek-chat-2025-01-01", false),
            ("shared", false),
            ("", false),
        ] {
            let response = reply(&verdict(true).replace(
                "fine",
                "ui/tip.tsx:2 Escape in input -> global handler closes",
            ));
            let server = fake::serve(vec![
                (
                    ROUTE,
                    200,
                    reply(&verdict(true).replace("fine", "primary-only-comment")),
                ),
                (ROUTE, 200, response.replace("deepseek-chat", model)),
            ]);
            let mut cfg = config(&server.url, 200);
            cfg.approve.always = vec![AlwaysRule {
                author: "alice".into(),
                ..Default::default()
            }];
            cfg.review.engines = Some(vec!["api".into()]);
            cfg.engine_first = "api".into();
            cfg.model_first = "deepseek-chat".into();
            cfg.review.pool.insert(
                "api".into(),
                vec![
                    PoolModel {
                        model: "deepseek-chat".into(),
                        weight: 1,
                    },
                    PoolModel {
                        model: "alias-b".into(),
                        weight: 1,
                    },
                    PoolModel {
                        model: "disabled".into(),
                        weight: 0,
                    },
                ],
            );
            cfg.review.orchestration.followup = Some(Followup::OtherTargeted);
            cfg.review.recheck_timeout_seconds = 15;
            cfg.review
                .orchestration
                .model_aliases
                .insert("shared".into(), "deepseek-chat".into());
            let v = router
                .ask(&cfg, &sample, &wt, &ctx, "", &mut vec![], &|_, _| {})
                .unwrap();
            let requests = bodies(&server);
            assert_eq!(requests.len(), 2, "{v:?}");
            assert_eq!(requests[1]["model"], "alias-b");
            assert!(!requests[1]["messages"]
                .to_string()
                .contains("primary-only-comment"));
            assert_eq!(v.approve_recommended, valid, "{model}: {v:?}");
            assert_eq!(v.meta.has_coverage_gap(), !valid);
            assert_eq!(
                crate::review::decide(&cfg, &sample, &v, "success", "bob").0 == "APPROVE",
                valid
            );
        }
    }

    #[test]
    fn strict_caller_input_reaches_the_api_and_observation_stays_local() {
        use crate::config::Callers;
        use crate::reviewer::Reviewer;
        let diff = diff_of("src/main.rs", 1).replace("line 0 of src/main.rs", "pub fn fee() {}");
        let (dir, wt, ctx) = setup(&diff);
        let router = sample_router(dir.path());
        fs::write(wt.join("src/main.rs"), "pub fn fee() {}\n").unwrap();
        fs::write(
            wt.join("src/client.rs"),
            "fn pay() {\n   fee(); // caller-specific-input\n}\n",
        )
        .unwrap();
        crate::reviewer::git(&["init", "-q", "--template="], &wt, 10, None).unwrap();
        crate::reviewer::git(&["add", "-f", "."], &wt, 10, None).unwrap();
        let server = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let mut cfg = config(&server.url, 200);
        cfg.review.engines = Some(vec!["api".into()]);
        cfg.review.orchestration.followup = Some(crate::config::Followup::OtherTargeted);
        let mut sample = pr("alice");
        sample.number = 7523;
        for mode in [Callers::Observe, Callers::Required] {
            cfg.review.orchestration.callers = mode;
            let v = router
                .ask(&cfg, &sample, &wt, &ctx, "", &mut vec![], &|_, _| {})
                .unwrap();
            assert!(v.approve_recommended && !v.partial(), "{v:?}");
            assert!(v.meta.checks[0].contains("Candidate calls 1"));
        }
        let b = bodies(&server);
        assert_eq!(b.len(), 2, "no risky changes should require another model");
        assert!(!b[0]["messages"]
            .to_string()
            .contains("caller-specific-input"));
        assert!(b[1]["messages"]
            .to_string()
            .contains("caller-specific-input"));
    }

    #[test]
    fn router_rechecks_in_a_fresh_context_and_honours_the_switch() {
        use crate::reviewer::{Reviewer, Router, Workspace};
        use std::sync::Arc;

        let diff = diff_of("ui/tip.tsx", 2)
            .replace("line 0 of ui/tip.tsx", "onMouseEnter={show}")
            .replace("line 1 of ui/tip.tsx", "if (e.key === 'Escape') hide()")
            + &diff_of("other.rs", 1);
        let (dir, wt, ctx) = setup(&diff);
        let router = Router {
            ws: Arc::new(Workspace {
                root: dir.path().into(),
                account: "test".into(),
                forge: Arc::new(crate::forge::gitea::Gitea::new(
                    "https://example.invalid",
                    "",
                )),
            }),
            platform: "Gitea",
            me: "bob".into(),
        };
        let mut first = crate::review::tests::clean();
        first.summary = "unique primary verdict".into();
        let primary = reply(&serde_json::to_string(&first).unwrap());
        let mut second = crate::review::tests::clean();
        second.summary = "ui/tip.tsx:2 only handles Escape inside the tip.".into();
        let mut issue = crate::review::tests::finding("medium", true, 2);
        issue.path = "ui/tip.tsx".into();
        issue.verification =
            "Hover leaves focus in the input. The tip never receives its keydown.".into();
        second.findings.push(issue);
        let server = fake::serve(vec![
            (ROUTE, 200, primary.clone()),
            (ROUTE, 200, reply(&serde_json::to_string(&second).unwrap())),
            (ROUTE, 200, primary),
        ]);
        let mut cfg = config(&server.url, 200);
        cfg.review.engines = Some(vec!["api".into()]);
        let mut sample = pr("alice");
        sample.number = 7521;
        let ask = |cfg: &Config| {
            router
                .ask(cfg, &sample, &wt, &ctx, "", &mut vec![], &|_, _| {})
                .unwrap()
        };
        let v = ask(&cfg);
        assert!(!v.approve_recommended);
        assert!(v.unable_reason.is_empty(), "{v:?}");
        assert_eq!(v.findings, second.findings);
        assert_eq!(v.summary, second.summary);
        assert_eq!(v.meta.turns, Some(2));
        let requests = bodies(&server);
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|r| r["stream"] == true));
        let first = requests[0]["messages"].to_string();
        let next = requests[1]["messages"].to_string();
        assert!(first.contains("other.rs") && first.contains("ui/tip.tsx"));
        assert!(!first.contains("Independent counterexample review"));
        assert!(next.contains("Independent counterexample review") && next.contains("ui/tip.tsx"));
        assert!(!next.contains("unique primary verdict") && !next.contains("other.rs"));
        assert_eq!(requests[0]["model"], requests[1]["model"]);
        assert_eq!(fs::read_to_string(ctx.join("diff.patch")).unwrap(), diff);
        cfg.review.targeted_recheck = false;
        assert!(ask(&cfg).approve_recommended);
        assert_eq!(bodies(&server).len(), 3);
    }

    /// The model list: OpenAI's ids, Gemini's names without "models/" and only those that generate content, with
    /// their context length and display name; the key goes the way the protocol takes it.
    #[test]
    fn models_are_listed_per_protocol() {
        let f = fake::serve(vec![(
            "GET /v1/models",
            200,
            json!({"data": [{"id": "deepseek-chat", "context_length": 65536}]}).to_string(),
        )]);
        let mut a = config(&f.url, 0).review.api;
        let m = list_models(&a, "en").unwrap();
        assert_eq!((m[0].id.as_str(), m[0].context), ("deepseek-chat", 65536));
        assert_eq!(f.seen.lock().unwrap()[0].auth, "Bearer sk-test");

        let g = fake::serve(vec![("GET /v1/models", 200, json!({"models": [
            {"name": "models/gemini-3-pro", "displayName": "Gemini 3 Pro", "inputTokenLimit": 1048576, "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/text-embedding-004", "supportedGenerationMethods": ["embedContent"]},
        ]}).to_string())]);
        a.base_url = format!("{}/v1", g.url);
        a.protocol = "google".into();
        let m = list_models(&a, "en").unwrap();
        assert_eq!(
            m,
            vec![crate::config::ApiModel {
                id: "gemini-3-pro".into(),
                context: 1048576,
                name: "Gemini 3 Pro".into()
            }]
        );
    }

    #[test]
    fn native_gemini_relay_sync_probe_lead_and_review_agree_on_the_endpoint() {
        let models = "GET /team/v1beta/models";
        let route = "POST /team/v1beta/models/gemini-helium-medium:generateContent";
        let result = |text: &str| {
            json!({
                "modelVersion":"reported-gemini",
                "candidates":[{"content":{"role":"model","parts":[{"text":text}]}}],
                "usageMetadata":{"promptTokenCount":9, "candidatesTokenCount":4}
            })
            .to_string()
        };
        let f = fake::serve(vec![
            (models,200,json!({"models":[
                {"name":"models/gemini-helium-medium","inputTokenLimit":1048576},
                {"name":"models/gemini-4-neon-high","supportedGenerationMethods":["generateContent"]},
                {"name":"models/embed","supportedGenerationMethods":["embedContent"]}
            ]}).to_string()),
            (route,200,result("OK")),
            (route,200,result("plan")),
            (route,200,result(&verdict(true)))
        ]);
        // Supply a context window so localhost does not trigger an unrelated Ollama probe.
        let mut cfg = config(&f.url, 200);
        let a = &mut cfg.review.api;
        a.protocol = "google".into();
        a.model = "models/gemini-helium-medium".into();
        a.base_url = format!("{}/team/v1beta/", f.url);
        let req = models_request(a, Duration::from_secs(1));
        assert_eq!(req.header("Accept"), Some("application/json"));
        let (post, _, _) = completion_request(a, &json!({}), Duration::from_secs(1));
        for request in [req, post] {
            assert_eq!(request.header("Authorization"), Some("Bearer sk-test"));
            assert_eq!(request.header("x-goog-api-key"), None);
        }
        let list = list_models(a, "zh-CN").unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "gemini-helium-medium");
        assert_eq!(list[0].context, 1048576);
        probe(a, "zh-CN").unwrap();
        let pick = crate::config::Pick {
            engine: "api".into(),
            model: list[0].id.clone(),
        };
        let plan = lead(&cfg, &pick, "plan", "input", Duration::from_secs(5)).unwrap();
        assert_eq!(plan.summary, "plan");
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        assert_eq!(v.meta.model, "reported-gemini");
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen[0].path, "/team/v1beta/models");
        assert!(seen.iter().all(|r| r.auth == "Bearer sk-test"));
        let sent: Vec<Value> = seen
            .iter()
            .filter(|r| r.method == "POST")
            .map(|r| serde_json::from_str(&r.body).unwrap())
            .collect();
        assert_eq!(sent.len(), 3);
        assert!(sent
            .iter()
            .all(|s| s["contents"].is_array() && s.get("messages").is_none()));
        assert!(sent[2]["tools"][0]["functionDeclarations"].is_array());
    }

    #[test]
    fn gemini_google_api_and_keyless_endpoints_keep_their_authentication() {
        let mut a = crate::config::ApiEngine {
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            key: "sk-test".into(),
            protocol: "google".into(),
            model: "gemini-4-neon-high".into(),
            ..Default::default()
        };
        let timeout = Duration::from_secs(1);
        let list = models_request(&a, timeout);
        assert!(list.url().ends_with("/v1beta/models?pageSize=1000"));
        for request in [list, completion_request(&a, &json!({}), timeout).0] {
            assert_eq!(request.header("x-goog-api-key"), Some("sk-test"));
            assert_eq!(request.header("Authorization"), None);
        }

        a.base_url = "https://relay.example/v1beta".into();
        a.key.clear();
        for request in [
            models_request(&a, timeout),
            completion_request(&a, &json!({}), timeout).0,
        ] {
            assert_eq!(request.header("Authorization"), None);
            assert_eq!(request.header("x-goog-api-key"), None);
        }
    }

    #[test]
    fn gemini_relay_errors_describe_the_current_settings_without_replaying() {
        let list = "GET /v1beta/models";
        let generate = "POST /v1beta/models/gemini-4-neon-high:generateContent";
        let f = fake::serve(vec![
            (
                list,
                400,
                "restricted to native AGY harness protocols (/v1beta) private-details".into(),
            ),
            (list, 401, "private-details".into()),
            (generate, 401, "private-details".into()),
        ]);
        let mut a = config(&f.url, 0).review.api;
        a.base_url = format!("{}/v1beta", f.url);
        a.protocol = "google".into();
        a.model = "gemini-4-neon-high".into();
        let error = list_models(&a, "zh-CN").unwrap_err().to_string();
        assert_eq!(
            error,
            format!(
                "HTTP 400 · {}",
                crate::i18n::t("zh-CN", "api.gemini_relay_rejected")
            )
        );
        for (key, hint) in [("", "probe.key_missing"), ("sk-test", "probe.key")] {
            a.key = key.into();
            let expected = format!("HTTP 401 · {}", crate::i18n::t("zh-CN", hint));
            assert_eq!(list_models(&a, "zh-CN").unwrap_err().to_string(), expected);
            assert_eq!(probe(&a, "zh-CN").unwrap_err().to_string(), expected);
        }
        assert_eq!(f.seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn gemini_wrong_version_reports_an_actionable_error_without_replaying() {
        let restriction = "antigravity account pool is restricted to native AGY harness protocols; use GET /v1beta/models or POST /v1internal:fetchAvailableModels private-details";
        let f = fake::serve(vec![
            ("GET /v1/models", 400, restriction.into()),
            (
                "POST /v1/models/gemini-test:generateContent",
                405,
                "private-details".into(),
            ),
        ]);
        let mut cfg = config(&f.url, 0);
        cfg.review.api.protocol = "google".into();
        cfg.review.api.model = "gemini-test".into();
        for msg in [
            list_models(&cfg.review.api, "zh-CN")
                .unwrap_err()
                .to_string(),
            probe(&cfg.review.api, "zh-CN").unwrap_err().to_string(),
        ] {
            assert!(
                msg.contains("/v1beta") && !msg.contains("private-details"),
                "{msg}"
            );
        }
        assert_eq!(f.seen.lock().unwrap().len(), 2);
    }

    /// An endpoint on the Anthropic protocol: the same review over /v1/messages, signed in with x-api-key.
    #[test]
    fn an_anthropic_endpoint_reviews_over_messages() {
        let body = json!({"model": "claude-opus-5-5", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": verdict(true)}], "usage": {"input_tokens": 10, "output_tokens": 5}});
        let f = fake::serve(vec![("POST /v1/messages", 200, body.to_string())]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let mut cfg = config(&f.url, 0);
        cfg.review.api.protocol = "anthropic".into();
        cfg.review.api.model = "claude-opus-5-5".into();
        let v = Api
            .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        assert_eq!(v.meta.model, "claude-opus-5-5");
        let seen = f.seen.lock().unwrap();
        let sent: Value = serde_json::from_str(&seen.last().unwrap().body).unwrap();
        assert!(sent["max_tokens"].is_u64() && sent["messages"][0]["role"] == "user");
        assert!(sent.get("response_format").is_none());
        assert!(sent.get("stream").is_none() && sent.get("stream_options").is_none());
    }

    #[test]
    fn review_debug_log_is_opt_in_and_excludes_payloads() {
        // The logger belongs to the whole process. Use the actual file writer in
        // isolated children so other tests keep their original logging settings.
        const CHILD: &str = "NOD_TEST_LOG_MODE";
        if let Ok(mode) = std::env::var(CHILD) {
            let settings = if mode == "on" {
                "[review]\ndebug = true"
            } else {
                "[review]"
            };
            let saved = crate::config::parse(settings).unwrap();
            let reloaded = crate::config::parse(&crate::config::dumps(&saved)).unwrap();
            assert_eq!(reloaded.review.debug, mode == "on");
            crate::util::setup_logging(reloaded.review.debug, true);
            let server = fake::serve(vec![
                (ROUTE, 400, "temperature unsupported: private-error".into()),
                (
                    ROUTE,
                    200,
                    call("c1", "search", json!({"pattern":"hidden-pattern"})),
                ),
                (ROUTE, 200, reply(&verdict(true))),
            ]);
            let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
            let pr = pr("alice");
            let v = Api
                .ask(
                    &config(&server.url, 0),
                    &pr,
                    &wt,
                    &ctx,
                    "private-discussion",
                    "GitHub",
                )
                .unwrap();
            trace::emit(&pr, "review.verdict", || trace::verdict(&v));
            assert_eq!(
                trace::reason_codes(&["unable:private details".into()]),
                ["unable"]
            );
            return;
        }
        for mode in ["off", "on"] {
            let dir = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "reviewer::api::tests::review_debug_log_is_opt_in_and_excludes_payloads",
                ])
                .env(CHILD, mode)
                .env("NOD_HOME", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            let log = fs::read_to_string(dir.path().join("autoreview.log")).unwrap();
            for private in [
                "hidden-pattern",
                "private-error",
                "private-discussion",
                "sk-test",
                "line 0 of src/main.rs",
            ] {
                assert!(!log.contains(private));
            }
            let events: Vec<Value> = log
                .lines()
                .filter_map(|s| s.split_once(" DEBUG "))
                .map(|(_, event)| serde_json::from_str(event).unwrap())
                .collect();
            if mode == "off" {
                assert!(events.is_empty());
            } else {
                assert!(events.iter().all(|e| e["pr"] == "acme/app#1"));
                #[cfg(windows)]
                assert!(events.iter().all(|e| e["process_private_bytes"]
                    .as_u64()
                    .is_some_and(|bytes| bytes > 0)));
                assert!(events.iter().any(|e| e["event"] == "api.retry"
                    && e["data"]["request"] == 1
                    && e["data"]["reason"] == "unsupported_temperature"));
                assert!(events
                    .iter()
                    .any(|e| e["event"] == "api.tool" && e["data"]["tool"] == "search"));
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e["event"] == "api.response")
                        .count(),
                    3
                );
                assert_eq!(events.last().unwrap()["event"], "review.verdict");
            }
        }
    }

    #[test]
    fn static_review_can_suggest_a_runtime_check_without_another_request() {
        let answer = json!({
            "summary":"Checked the build workflow", "findings":[], "resolved":[],
            "approve_recommended":true, "unable_reason":"",
            "verification_notes":["Confirm that CI uploads the Xcode archive"]
        });
        let f = fake::serve(vec![(ROUTE, 200, reply(&answer.to_string()))]);
        let (_d, wt, ctx) = setup(&diff_of("ci/release.yml", 3));
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended && !v.partial() && v.findings.is_empty());
        assert_eq!(
            v.verification_notes,
            ["Confirm that CI uploads the Xcode archive"]
        );
        let requests = bodies(&f);
        assert_eq!(requests.len(), 1);
        assert!(requests[0]["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("verification_notes:[string]"));
    }

    #[test]
    fn a_small_change_goes_whole_into_the_message_and_tools_are_offered() {
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended && v.meta.unseen.is_empty());
        assert_eq!(
            (v.meta.engine.as_str(), v.meta.model.as_str()),
            ("api", "deepseek-chat")
        );
        let auth = f.seen.lock().unwrap().last().unwrap().auth.clone();
        assert_eq!(auth, "Bearer sk-test");
        let b = &bodies(&f)[0];
        let user = b["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("+line 2 of src/main.rs") && !user.contains("did not fit"));
        let names: Vec<&str> = b["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["get_diff", "read_file", "list_dir", "search"]);
        assert_eq!(b["tool_choice"], "auto");
    }

    /// With no setting, a change of a few hundred KB goes into the first message whole.
    #[test]
    fn a_big_change_goes_whole_into_the_message_by_default() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 12_000); // about 300 KB
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let (_d, wt, ctx) = setup(&diff);
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        let user = b[0]["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("+line 11999 of src/big.rs") && !user.contains("did not fit"));
        assert!(v.meta.unseen.is_empty());
    }

    #[test]
    fn the_model_reads_code_and_fetches_what_did_not_fit() {
        // src/mid.rs takes most of the room, so src/big.rs (three pages) is left out but can still be fetched
        let diff = diff_of("src/main.rs", 3)
            + &diff_of("src/mid.rs", 1800)
            + &diff_of("src/big.rs", 1100)
            + &diff_of("Cargo.lock", 2000);
        let f = fake::serve(vec![
            (
                ROUTE,
                200,
                call("c1", "read_file", json!({"path": "src/main.rs"})),
            ),
            (
                ROUTE,
                200,
                call("c2", "get_diff", json!({"path": "src/big.rs"})),
            ),
            (
                ROUTE,
                200,
                call("c3", "get_diff", json!({"path": "src/big.rs", "page": 2})),
            ),
            (
                ROUTE,
                200,
                call("c4", "get_diff", json!({"path": "src/big.rs", "page": 3})),
            ),
            (
                ROUTE,
                200,
                call("c5", "read_file", json!({"path": "../wt-ctx/diff.patch"})),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff);
        let err = Api
            .ask(&config(&f.url, 140), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        let b = bodies(&f);
        assert_eq!(b.len(), 7);
        let first = b[0]["messages"][1]["content"].as_str().unwrap();
        // whole files only: src/big.rs is listed as left out, not cut in half
        assert!(
            first.contains("+line 2 of src/main.rs") && first.contains("+line 1799 of src/mid.rs")
        );
        assert!(!first.contains("of src/big.rs\n+line"));
        assert!(first.contains("- src/big.rs (") && first.contains("- Cargo.lock ("));
        // the tool result went back with its call id
        let after1 = b[1]["messages"].as_array().unwrap();
        let t = after1.last().unwrap();
        assert_eq!(
            (t["role"].as_str(), t["tool_call_id"].as_str()),
            (Some("tool"), Some("c1"))
        );
        assert!(t["content"].as_str().unwrap().contains("2\t    run();"));
        assert_eq!(after1[after1.len() - 2]["tool_calls"][0]["id"], "c1");
        // a path out of the checkout was refused
        let t5 = b[5]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool" && m["tool_call_id"] == "c5")
            .unwrap();
        assert!(
            t5["content"].as_str().unwrap().starts_with("error:"),
            "{t5}"
        );
        // Every page of src/big.rs was fetched. Cargo.lock was never fetched, so the complete-review contract rejects
        // the result and names the uncovered file instead of allowing a partial verdict through.
        assert!(err.to_string().contains("Cargo.lock"), "{err}");
        assert_eq!(b.len(), 7);
    }

    #[test]
    fn suggested_checks_follow_the_patch_under_review() {
        let diff = "diff --git a/dialog.tsx b/dialog.tsx\n--- a/dialog.tsx\n+++ b/dialog.tsx\n@@ -1 +1 @@\n+<div onMouseEnter={show} onKeyDown={dismiss} />\n";
        let (_d, _wt, ctx) = setup(diff);
        let cfg = config("http://localhost", 30);
        let make = |incremental, space| {
            message(
                &cfg,
                &pr("alice"),
                &ctx,
                "",
                "GitHub",
                true,
                space,
                4096,
                incremental,
            )
        };
        let full = make(false, 128_000);
        assert!(full.user.contains("Trace hover"));
        let tight = make(false, 10_000);
        assert!(!tight.user.contains("Trace hover"));
        fs::write(ctx.join(crate::review::INCREMENTAL_PATCH), "+unrelated\n").unwrap();
        fs::write(ctx.join(crate::review::INCREMENTAL_FILES), "dialog.tsx").unwrap();
        let prev = crate::review::Previous {
            sha: "abc12345".into(),
            ..Default::default()
        };
        assert!(prev.write(&ctx));
        assert!(!make(true, 128_000).user.contains("Trace hover"));
        assert!(make(false, 128_000).user.contains("Trace hover"));
    }

    /// A newer commit after a review: the change since goes into the message with the diffs of the files it touches;
    /// a file it does not touch stays out and counts as seen, unless the last review did not see it either.
    #[test]
    fn a_newer_commit_sends_what_changed_since() {
        for unseen_before in [false, true] {
            let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 2000);
            let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
            let (_d, wt, ctx) = setup(&diff);
            fs::write(
                ctx.join(crate::review::INCREMENTAL_PATCH),
                "diff --git a/src/main.rs b/src/main.rs\n+SINCE-LINE\n",
            )
            .unwrap();
            fs::write(ctx.join(crate::review::INCREMENTAL_FILES), "src/main.rs").unwrap();
            let prev = crate::review::Previous {
                sha: "c0ffee00".into(),
                unseen: if unseen_before {
                    vec!["src/big.rs".into()]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            assert!(prev.write(&ctx));
            let result = Api.ask(&config(&f.url, 30), &pr("alice"), &wt, &ctx, "", "GitHub");
            let user = bodies(&f)[0]["messages"][1]["content"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(user.contains("## incremental.patch") && user.contains("+SINCE-LINE\n"));
            assert!(user.contains("PREVIOUS_REVIEW") && user.contains("+line 2 of src/main.rs"));
            assert!(!user.contains("+line 0 of src/big.rs"));
            if unseen_before {
                let err = result.unwrap_err();
                assert!(err.to_string().contains("src/big.rs"), "{err}");
                assert!(!user.contains("newer commits do not touch"));
            } else {
                let v = result.unwrap();
                assert!(v.meta.unseen.is_empty(), "{:?}", v.meta.unseen);
                assert!(
                    user.contains("newer commits do not touch them")
                        && user.contains("- src/big.rs (")
                );
            }
        }
    }

    #[test]
    fn missing_or_mismatched_incremental_list_requires_the_full_diff() {
        let (_d, wt, ctx) = setup(&(diff_of("a.rs", 1) + &diff_of("b.rs", 1)));
        fs::write(
            ctx.join(crate::review::INCREMENTAL_PATCH),
            diff_of("b.rs", 1),
        )
        .unwrap();
        assert!(crate::review::Previous {
            sha: "abc12345".into(),
            ..Default::default()
        }
        .write(&ctx));
        for list in [None, Some("a.rs")] {
            if let Some(list) = list {
                fs::write(ctx.join(crate::review::INCREMENTAL_FILES), list).unwrap();
            }
            let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
            Api.ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
                .unwrap();
            let requests = bodies(&f);
            let user = requests[0]["messages"][1]["content"].as_str().unwrap();
            assert!(user.contains("+line 0 of a.rs") && user.contains("+line 0 of b.rs"));
            assert!(!user.contains("## incremental.patch"));
        }
    }

    /// The change since does not fit into the message: the whole PR, with the usual prompt.
    #[test]
    fn a_change_since_too_big_for_the_message_reviews_the_whole_pr() {
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        fs::write(
            ctx.join(crate::review::INCREMENTAL_PATCH),
            "+x\n".repeat(8000),
        )
        .unwrap();
        fs::write(ctx.join(crate::review::INCREMENTAL_FILES), "src/main.rs").unwrap();
        assert!(crate::review::Previous::default().write(&ctx));
        Api.ask(&config(&f.url, 30), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let user = bodies(&f)[0]["messages"][1]["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(!user.contains("incremental.patch") && !user.contains("PREVIOUS_REVIEW"));
        assert!(user.contains("+line 2 of src/main.rs"));
    }

    #[test]
    fn a_diff_the_model_never_fetched_is_recorded_as_unseen() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 1000);
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let (_d, wt, ctx) = setup(&diff);
        let err = Api
            .ask(&config(&f.url, 30), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(err.to_string().contains("src/big.rs"), "{err}");
    }

    /// A model that refuses a temperature is asked again without it, still with the tools.
    #[test]
    fn unsupported_model_does_not_disable_tools() {
        let f = fake::serve(vec![(
            ROUTE,
            400,
            r#"{"error":{"message":"unsupported model k3.1-pro"}}"#.into(),
        )]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let error = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(error.to_string().contains("unsupported model"));
        assert_eq!(bodies(&f).len(), 1);
    }

    #[test]
    fn a_model_without_temperature_is_asked_again_without_it() {
        let f = fake::serve(vec![
            (
                ROUTE,
                400,
                r#"{"error":{"message":"temperature is unavailable on this model","type":"invalid_request_error"}}"#.into(),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        let b = bodies(&f);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0]["temperature"], 0);
        assert!(b[1].get("temperature").is_none() && b[1]["tools"].is_array());
        let cfg = config(&f.url, 0);
        assert!(rejected_defaults().lock().unwrap().contains(&(
            cfg.review.api.base_url.trim_end_matches('/').to_string(),
            cfg.review.api.model,
            cfg.review.api.protocol,
            "temperature"
        )));
    }

    /// review.api.params goes into every request; null takes a default out.
    #[test]
    fn extra_parameters_go_into_the_request() {
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let mut cfg = config(&f.url, 0);
        cfg.review.api.params =
            r#"{"temperature": null, "top_p": 0.5, "reasoning_effort": "high"}"#.into();
        Api.ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = &bodies(&f)[0];
        assert!(b.get("temperature").is_none());
        assert_eq!(
            (b["top_p"].as_f64(), b["reasoning_effort"].as_str()),
            (Some(0.5), Some("high"))
        );
        assert!(b["tools"].is_array() && b["model"] == "deepseek-chat");
    }

    /// A temperature the settings chose is not taken out behind the user's back.
    #[test]
    fn a_chosen_temperature_is_kept_when_refused() {
        let refusal = r#"{"error":{"message":"temperature is unavailable on this model"}}"#;
        let f = fake::serve(vec![(ROUTE, 400, refusal.into())]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let mut cfg = config(&f.url, 0);
        cfg.review.api.params = r#"{"temperature": 0.3}"#.into();
        let e = Api
            .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(e.to_string().contains("temperature is unavailable"));
        let sent = bodies(&f);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["temperature"], 0.3);
    }

    #[test]
    fn an_endpoint_without_tools_gets_the_diff_alone() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 2000);
        let f = fake::serve(vec![
            (
                ROUTE,
                400,
                r#"{"error":{"message":"model does not support tools"}}"#.into(),
            ),
            (
                ROUTE,
                400,
                r#"{"error":{"message":"response_format not supported"}}"#.into(),
            ),
            (
                ROUTE,
                200,
                reply(&format!("Sure:\n```json\n{}\n```", verdict(true))),
            ),
        ]);
        let (_d, wt, ctx) = setup(&diff);
        let err = Api
            .ask(&config(&f.url, 30), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        let b = bodies(&f);
        assert!(b[0]["tools"].is_array());
        assert!(b[1]["tools"].is_null() && b[1]["response_format"]["type"] == "json_object");
        assert!(b[2]["tools"].is_null() && b[2]["response_format"].is_null());
        let user = b[2]["messages"][1]["content"].as_str().unwrap();
        assert!(
            user.contains("You have no tools")
                && user.contains("were not sent")
                && user.contains("- src/big.rs (")
        );
        // whole files only, and the request stayed within the window
        assert!(size(&b[2]["messages"]) <= 30 * 1024);
        assert!(err.to_string().contains("src/big.rs"), "{err}");
    }

    /// There is no limit on rounds or bytes sent: the model reads as long as it wants (within the time limit). The
    /// oldest code it read makes room in a small window; the diffs it fetched stay as long as possible.
    #[test]
    fn the_model_reads_as_long_as_it_wants_and_old_reads_make_room() {
        let lines: String = (0..3000).map(|i| format!("let v{i} = {i};\n")).collect();
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 190);
        let mut seq = vec![(
            ROUTE,
            200,
            call("d1", "get_diff", json!({"path": "src/big.rs"})),
        )];
        for i in 0..60 {
            // each read is a new one
            let args = json!({"path": "src/long.rs", "start_line": (i % 7) * 400 + 1, "max_lines": 400 - i});
            let mut c: Value =
                serde_json::from_str(&call(&format!("c{i}"), "read_file", args)).unwrap();
            if i == 0 {
                c["choices"][0]["message"]["content"] = json!("NOTE-1: v0 is never read");
            }
            seq.push((ROUTE, 200, c.to_string()));
        }
        seq.push((ROUTE, 200, reply(&verdict(true))));
        let f = fake::serve(seq);
        let (_d, wt, ctx) = setup(&diff);
        fs::write(wt.join("src/long.rs"), lines).unwrap();
        // with a long description, src/big.rs (one page of about 4 KB) does not go into the first message
        let mut p = pr("alice");
        p.body = "x".repeat(5300);
        let v = Api
            .ask(&config(&f.url, 24), &p, &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        assert_eq!(b.len(), 62);
        assert!(b.iter().all(|x| x["tool_choice"] == "auto"));
        for x in &b {
            let n = size(&x["messages"]) + size(&x["tools"]);
            assert!(n <= 24 * 1024, "{n}");
        }
        let last = tool_results(b.last().unwrap());
        // the old reads went out of the conversation, the model's note with them stayed
        assert!(last.len() < 10, "{} results still in", last.len());
        let msgs = b.last().unwrap()["messages"].as_array().unwrap().clone();
        assert!(msgs.iter().any(|m| m["role"] == "assistant"
            && m["content"] == "NOTE-1: v0 is never read"
            && m["tool_calls"].is_null()));
        // the fetched diff outlived the reads: still in the conversation, so seen
        assert!(last.iter().any(|r| r.contains("+line 0 of src/big.rs")));
        assert!(v.meta.unseen.is_empty(), "{:?}", v.meta.unseen);
        assert!(v.approve_recommended);
    }

    /// Once the conversation fills the window, room is made for many turns at once: most requests only add to the end
    /// of the one before, so the endpoint can read them from its prompt cache, and all carry the same cache key.
    #[test]
    fn a_full_conversation_keeps_its_start_for_the_cache() {
        let lines: String = (0..3000).map(|i| format!("let v{i} = {i};\n")).collect();
        let mut seq = vec![];
        for i in 0..120 {
            let args = json!({"path": "src/long.rs", "start_line": (i % 7) * 400 + 1, "max_lines": 400 - i});
            seq.push((ROUTE, 200, call(&format!("c{i}"), "read_file", args)));
        }
        seq.push((ROUTE, 200, reply(&verdict(true))));
        let f = fake::serve(seq);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        fs::write(wt.join("src/long.rs"), lines).unwrap();
        // about the context of a model that takes 128k tokens
        let v = Api
            .ask(&config(&f.url, 384), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        let b = bodies(&f);
        assert_eq!(b.len(), 121);
        let msgs = |x: &Value| x["messages"].as_array().unwrap().clone();
        let mut cut = 0;
        for w in b.windows(2) {
            let (before, now) = (msgs(&w[0]), msgs(&w[1]));
            if now.len() < before.len() || now[..before.len()] != before[..] {
                cut += 1;
            }
        }
        // the window fills more than once; taking out one read per turn would change nearly every request
        assert!(cut >= 2, "the window filled {cut} times");
        assert!(cut <= 6, "{cut} of 120 requests changed what came before");
        let r = reusable(&b);
        assert!(r >= 0.9, "only {:.1}% could come from the cache", r * 100.0);
        let key = &b[0]["prompt_cache_key"];
        assert!(key.as_str().is_some_and(|k| k.starts_with("nod-")));
        assert!(b.iter().all(|x| &x["prompt_cache_key"] == key));
    }

    /// The share of all bytes sent that repeat the start of the request before: what a prompt cache can serve.
    fn reusable(b: &[Value]) -> f64 {
        let len = |m: &Value| m.to_string().len();
        let (mut all, mut same) = (0, 0);
        for (i, x) in b.iter().enumerate() {
            let now = x["messages"].as_array().unwrap();
            all += now.iter().map(len).sum::<usize>();
            if i > 0 {
                let before = b[i - 1]["messages"].as_array().unwrap();
                same += now
                    .iter()
                    .zip(before)
                    .take_while(|(a, b)| a == b)
                    .map(|(a, _)| len(a))
                    .sum::<usize>();
            }
        }
        same as f64 / all as f64
    }

    /// A big PR: most of its diffs fetched one by one, with a search now and then. Diffs made way for each other one at
    /// a time, so the conversation stayed full, and each search then shortened the first message by what it needed:
    /// the whole conversation changed in nearly every request and nothing could come from the cache.
    #[test]
    fn a_long_review_can_be_read_from_the_cache() {
        let names: Vec<String> = (0..60).map(|i| format!("src/f{i:02}.rs")).collect();
        let mut seq = vec![];
        for (i, name) in names.iter().enumerate() {
            seq.push((
                ROUTE,
                200,
                call(&format!("d{i}"), "get_diff", json!({"path": name})),
            ));
            if i % 2 == 1 {
                let args = json!({"pattern": format!("line {i} of"), "path": "src"});
                seq.push((ROUTE, 200, call(&format!("s{i}"), "search", args)));
            }
        }
        seq.push((ROUTE, 200, reply(&verdict(true))));
        let n = seq.len();
        let f = fake::serve(seq);
        let diff: String = names.iter().map(|p| diff_of(p, 500)).collect();
        let (_d, wt, ctx) = setup(&diff);
        for name in &names {
            fs::write(wt.join(name), "line 1 of\n".repeat(50)).unwrap();
        }
        let result = Api.ask(&config(&f.url, 384), &pr("alice"), &wt, &ctx, "", "GitHub");
        let b = bodies(&f);
        result.unwrap();
        assert_eq!(b.len(), n);
        let first = |x: &Value| x["messages"][1].to_string();
        let changes = b
            .windows(2)
            .filter(|w| first(&w[0]) != first(&w[1]))
            .count();
        assert!(changes <= 3, "the first message changed {changes} times");
        let r = reusable(&b);
        assert!(r >= 0.9, "only {:.1}% could come from the cache", r * 100.0);
    }

    /// What the endpoint read from its prompt cache is added up over the review, under any of the names it goes by, and
    /// so is what it wrote back.
    #[test]
    fn the_review_records_what_came_from_the_cache() {
        let with = |body: String, usage: Value| {
            let mut v: Value = serde_json::from_str(&body).unwrap();
            v["usage"] = usage;
            v.to_string()
        };
        let read = call("c1", "read_file", json!({"path": "src/main.rs"}));
        let f = fake::serve(vec![
            (
                ROUTE,
                200,
                with(
                    read.clone(),
                    json!({"prompt_tokens": 1000, "completion_tokens": 40}),
                ),
            ),
            (
                ROUTE,
                200,
                with(
                    read.replace("c1", "c2").replace("main.rs", "lib.rs"),
                    json!({"prompt_tokens": 1000, "prompt_tokens_details": {"cached_tokens": 900}}),
                ),
            ),
            (
                ROUTE,
                200,
                with(
                    reply(&verdict(true)),
                    json!({"prompt_tokens": 1000, "prompt_cache_hit_tokens": 950, "completion_tokens": 300}),
                ),
            ),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert_eq!(
            (
                v.meta.input_tokens,
                v.meta.cached_tokens,
                v.meta.output_tokens
            ),
            (Some(3000), Some(1850), Some(340))
        );
        assert!(v.meta.partial_usage);
        // an endpoint that never says: not known, rather than none
        let f = fake::serve(vec![(
            ROUTE,
            200,
            with(reply(&verdict(true)), json!({"prompt_tokens": 10})),
        )]);
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert_eq!(
            (
                v.meta.input_tokens,
                v.meta.cached_tokens,
                v.meta.output_tokens
            ),
            (Some(10), None, None)
        );
    }

    #[test]
    fn an_endpoint_without_prompt_cache_key_is_asked_again_without_it() {
        let f = fake::serve(vec![
            (
                ROUTE,
                400,
                r#"{"error":{"message":"Unrecognized request argument supplied: prompt_cache_key"}}"#.into(),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        let b = bodies(&f);
        assert_eq!(b.len(), 2);
        assert!(b[0]["prompt_cache_key"].is_string());
        assert!(b[1].get("prompt_cache_key").is_none() && b[1]["tools"].is_array());
    }

    /// A small window holds one diff at a time: each fetch takes the one before out of the conversation. A diff the
    /// model got still counts as seen; one taken out before any answer came does not (see the cut-prompt test).
    #[test]
    fn diffs_taken_out_after_the_model_got_them_still_count_as_seen() {
        let diff = diff_of("src/main.rs", 3)
            + &diff_of("src/a.rs", 160)
            + &diff_of("src/b.rs", 160)
            + &diff_of("src/c.rs", 160);
        let seq = vec![
            (
                ROUTE,
                200,
                call("a", "get_diff", json!({"path": "src/a.rs"})),
            ),
            (
                ROUTE,
                200,
                call("b", "get_diff", json!({"path": "src/b.rs"})),
            ),
            (
                ROUTE,
                200,
                call("c", "get_diff", json!({"path": "src/c.rs"})),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ];
        let f = fake::serve(seq);
        let (_d, wt, ctx) = setup(&diff);
        // a long description leaves no room for the diffs in the first message; each diff is one page
        let mut p = pr("alice");
        // padding tuned so the rest of the window holds one diff: shrink it when the review prompt grows
        p.body = "x".repeat(2900);
        let v = Api
            .ask(&config(&f.url, 20), &p, &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        // the window holds one of these diffs at a time: each fetch takes the one before out
        let last = tool_results(b.last().unwrap());
        assert!(!last
            .iter()
            .any(|r| r.contains("src/a.rs") || r.contains("src/b.rs")));
        assert!(last.iter().any(|r| r.contains("+line 0 of src/c.rs")));
        assert!(v.meta.unseen.is_empty(), "{:?}", v.meta.unseen);
    }

    /// Live (24 KB window): the model asked for seven diffs at once, their results did not fit together and all were
    /// taken out before it got any, so it asked again for 25 minutes. Calls that do not fit beside the earlier ones of
    /// the same turn are not run; the model asks for them in its next turn.
    #[test]
    fn calls_that_do_not_fit_in_one_turn_wait_for_the_next() {
        let names = ["a", "b", "c", "d", "e"];
        let diff: String = diff_of("src/main.rs", 3)
            + &names
                .iter()
                .map(|n| diff_of(&format!("src/{n}.rs"), 160))
                .collect::<String>();
        let many = |ids: &[&str]| {
            let calls: Vec<Value> = ids
                .iter()
                .map(|n| {
                    json!({"id": n, "type": "function", "function": {"name": "get_diff",
                    "arguments": json!({"path": format!("src/{n}.rs")}).to_string()}})
                })
                .collect();
            json!({"model": "m", "choices": [{"message": {"role": "assistant", "content": null, "tool_calls": calls}}]})
                .to_string()
        };
        let f = fake::serve(vec![
            (ROUTE, 200, many(&names)),
            (ROUTE, 200, many(&names)),
            (ROUTE, 200, many(&names[2..])),
            (ROUTE, 200, many(&names[3..])),
            (ROUTE, 200, many(&names[4..])),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff);
        let mut p = pr("alice");
        // padding tuned so the rest of the window holds one diff: shrink it when the review prompt grows
        p.body = "x".repeat(2900);
        let v = Api
            .ask(&config(&f.url, 20), &p, &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        let second = tool_results(&b[1]);
        assert!(second[0].starts_with("[page 1/1.]"), "{}", second[0]);
        assert!(second[4].starts_with("Not run"), "{}", second[4]);
        // the whole list again: a is still above and is not run again, b gets the room
        let third = tool_results(&b[2]);
        assert!(
            third.iter().any(|r| r.starts_with("Not run again")),
            "{third:?}"
        );
        assert!(
            third.iter().any(|r| r.contains("+line 0 of src/b.rs")),
            "{third:?}"
        );
        for x in &b {
            let n = size(&x["messages"]) + size(&x["tools"]);
            assert!(n <= 20 * 1024, "{n}");
        }
        assert!(v.meta.unseen.is_empty(), "{:?}", v.meta.unseen);
    }

    #[test]
    fn child_closes_after_context_lookups_only_when_all_diffs_have_arrived() {
        for big in [false, true] {
            let mut responses = (0..CHILD_CONTEXT_TURNS)
                .map(|i| {
                    (
                        ROUTE,
                        200,
                        call(
                            &format!("c{i}"),
                            "search",
                            json!({"pattern":format!("term{i}")}),
                        ),
                    )
                })
                .collect::<Vec<_>>();
            if big {
                for page in 1..=8 {
                    responses.push((
                        ROUTE,
                        200,
                        call(
                            &format!("d{page}"),
                            "get_diff",
                            json!({"path":"src/big.rs","page":page}),
                        ),
                    ));
                }
            }
            responses.push((ROUTE, 200, reply(&verdict(true))));
            let f = fake::serve(responses);
            let mut diff = diff_of("src/main.rs", 3);
            if big {
                diff += &diff_of("src/big.rs", 2000);
            }
            let (_d, wt, ctx) = setup(&diff);
            let mut cfg = config(&f.url, 60);
            cfg.assignment = "Host assignment (module)".into();
            let v = Api
                .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
                .unwrap();
            let sent = bodies(&f);
            assert_eq!(
                sent[CHILD_CONTEXT_TURNS]["tool_choice"],
                if big { "auto" } else { "none" }
            );
            assert!(v.approve_recommended && !v.partial());
        }
    }

    #[test]
    fn batching_hint_leaves_follow_up_tools_available() {
        let mut responses = (0..BATCH_REMINDER_TURN + 1)
            .map(|i| {
                (
                    ROUTE,
                    200,
                    call(
                        &format!("c{i}"),
                        "search",
                        json!({"pattern":format!("term{i}")}),
                    ),
                )
            })
            .collect::<Vec<_>>();
        responses.push((ROUTE, 200, reply(&verdict(true))));
        let f = fake::serve(responses);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        Api.ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let sent = bodies(&f);
        for (turn, body) in sent.iter().enumerate() {
            assert_eq!(body["tool_choice"], "auto");
            let count = body["messages"]
                .to_string()
                .matches("batch independent")
                .count();
            assert_eq!(count, usize::from(turn >= BATCH_REMINDER_TURN));
        }
    }

    /// Live (24 KB window): the model asked for the same diffs about 160 times each for 25 minutes. After a few turns
    /// that ran nothing new, the tools are withdrawn and the model is asked for its verdict.
    #[test]
    fn a_model_going_round_in_circles_is_asked_for_its_verdict() {
        let again = || (ROUTE, 200, call("c", "list_dir", json!({"path": "src"})));
        let f = fake::serve(vec![
            again(),
            again(),
            again(),
            again(),
            (ROUTE, 200, reply(&verdict(false))),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(!v.approve_recommended);
        let b = bodies(&f);
        assert_eq!(b.len(), 5);
        assert_eq!(b[3]["tool_choice"], "auto");
        assert_eq!(b[4]["tool_choice"], "none");
    }

    /// Regression (redteam-1, V4): a long line in an ordinary file's diff came back cut, and the file still counted
    /// as seen. Fetching it page by page, as the model is told, now gets all of it; stopping early leaves it unseen.
    #[test]
    fn a_long_line_is_seen_only_when_all_of_it_was_fetched() {
        let long = format!(
            "diff --git a/src/data.rs b/src/data.rs
--- a/src/data.rs
+++ b/src/data.rs
@@ -0,0 +1 @@
+{}END_MARKER
",
            "x".repeat(60_000)
        );
        // src/mid.rs fills what the message may use, so src/data.rs (one 60 KB line) has to be fetched; src/other.rs
        // is never fetched
        let diff = diff_of("src/main.rs", 3)
            + &diff_of("src/mid.rs", 3800)
            + &long
            + &diff_of("src/other.rs", 3000);
        let (_d, wt, ctx) = setup(&diff);
        // more pages than there are: the extra asks get an error, the file is seen once the last page came
        let pages = 60_000 / (result_max(260 * 1024) - 100) + 3;
        let mut seq: Vec<(&str, u16, String)> = (1..=pages)
            .map(|p| {
                let args = json!({"path": "src/data.rs", "page": p});
                (ROUTE, 200, call(&format!("p{p}"), "get_diff", args))
            })
            .collect();
        seq.push((ROUTE, 200, reply(&verdict(true))));
        let f = fake::serve(seq);
        let err = Api
            .ask(&config(&f.url, 260), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        let b = bodies(&f);
        let first = b[0]["messages"][1]["content"].as_str().unwrap();
        assert!(first.contains("+line 3799 of src/mid.rs") && !first.contains("END_MARKER"));
        let results: String = tool_results(b.last().unwrap()).concat();
        assert!(results.contains("END_MARKER") && !results.contains("output cut"));
        assert!(err.to_string().contains("src/other.rs"), "{err}");
        // Only the first page of src/data.rs: the complete-review contract rejects the partial result.
        let f = fake::serve(vec![
            (
                ROUTE,
                200,
                call("p1", "get_diff", json!({"path": "src/data.rs"})),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let err = Api
            .ask(&config(&f.url, 260), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("src/data.rs (bytes [") && text.contains("src/other.rs"),
            "{err}"
        );
    }

    /// Regression (redteam-1): in a small window, a PR description of a few KB left no room for a single tool call.
    /// Tool results shrink with the window, so a few calls still fit.
    #[test]
    fn a_small_window_can_still_fetch_a_small_diff() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 60);
        let (_d, wt, ctx) = setup(&diff);
        let f = fake::serve(vec![
            (
                ROUTE,
                200,
                call("c1", "get_diff", json!({"path": "src/big.rs"})),
            ),
            (
                ROUTE,
                200,
                call("c2", "get_diff", json!({"path": "src/big.rs", "page": 2})),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let mut p = pr("alice");
        p.body = "背景说明。".repeat(180); // 3 KB
        let cfg = config(&f.url, 16);
        let v = Api.ask(&cfg, &p, &wt, &ctx, "", "GitHub").unwrap();
        let b = bodies(&f);
        assert_eq!(b[0]["tool_choice"], "auto");
        assert!(
            v.meta.unseen.is_empty(),
            "{:?} after {} requests",
            v.meta.unseen,
            b.len()
        );
        for x in &b {
            let n = size(&x["messages"]) + size(&x["tools"]);
            assert!(n <= 16 * 1024, "{n}");
        }
    }

    /// A request refused as too long narrows the window in proportion to what the error says and goes again; the next
    /// review of the same endpoint and model starts with the narrower window.
    #[test]
    fn a_request_refused_as_too_long_is_sent_again_smaller() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 12_000); // about 300 KB
        let refusal = json!({"error": {"message": "This model's maximum context length is 32768 tokens. However, your messages resulted in 98304 tokens. Please reduce the length of the messages.", "code": "context_length_exceeded"}}).to_string();
        let f = fake::serve(vec![
            (ROUTE, 400, refusal),
            (ROUTE, 200, reply(&verdict(true))),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff);
        let mut cfg = config(&f.url, 0);
        cfg.review.timeout_min = 0.5;
        let err = Api
            .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        let b = bodies(&f);
        assert_eq!(b.len(), 2);
        let sent = size(&b[0]["messages"]);
        let second = size(&b[1]["messages"]) + size(&b[1]["tools"]);
        assert!(sent > 250 * 1024);
        assert!(second <= sent / 3, "{second} after {sent}");
        assert!(b[1]["tools"].is_array(), "still with tools");
        let user = b[1]["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("- src/big.rs ("));
        assert!(err.to_string().contains("src/big.rs"), "{err}");
        // learned
        let err = Api
            .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(err.to_string().contains("src/big.rs"), "{err}");
        let b = bodies(&f);
        assert_eq!(b.len(), 3);
        assert!(size(&b[2]["messages"]) <= second);
    }

    #[test]
    fn remote_usage_counts_do_not_shrink_the_window() {
        // Two complete Grok prompts and the usage count from the failed review.
        for tokens in [32_141, 9_761, 15_955] {
            assert!(!suspect_truncation(
                "https://relay.example/v1",
                118 * 1024,
                tokens
            ));
        }
    }

    /// Ollama cuts a long prompt silently; the prompt tokens it counted give it away, and the request goes again
    /// within what it kept. A model already loaded tells its context through /api/ps.
    #[test]
    fn a_prompt_the_server_cut_silently_is_sent_again_smaller() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 4000); // about 100 KB
        let cut = json!({"model": "deepseek-chat", "usage": {"prompt_tokens": 4096},
            "choices": [{"message": {"role": "assistant", "content": verdict(true)}}]})
        .to_string();
        let fine = json!({"model": "deepseek-chat", "usage": {"prompt_tokens": 2500},
            "choices": [{"message": {"role": "assistant", "content": verdict(true)}}]})
        .to_string();
        let f = fake::serve(vec![(ROUTE, 200, cut), (ROUTE, 200, fine)]);
        let (_d, wt, ctx) = setup(&diff);
        let mut cfg = config(&f.url, 0);
        cfg.review.timeout_min = 0.5;
        let err = Api
            .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        let b = bodies(&f);
        assert_eq!(b.len(), 2);
        assert!(size(&b[0]["messages"]) > 90 * 1024);
        let n = size(&b[1]["messages"]) + size(&b[1]["tools"]);
        assert!(n <= 4096 * BYTES_PER_TOKEN, "{n}");
        assert!(
            err.to_string().contains("src/big.rs"),
            "the cut verdict was not used: {err}"
        );

        // loaded in Ollama with 8192 tokens: the first request already fits
        let ps = json!({"models": [{"name": "deepseek-chat:latest", "context_length": 8192}]})
            .to_string();
        let f = fake::serve(vec![
            ("GET /api/ps", 200, ps),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let err = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(err.to_string().contains("src/big.rs"), "{err}");
        let b = bodies(&f);
        assert!(!b.is_empty());
        let last = b.last().unwrap();
        assert!(size(&last["messages"]) + size(&last["tools"]) <= 8192 * BYTES_PER_TOKEN);
    }

    #[test]
    fn a_window_too_small_for_the_prompt_says_so() {
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let mut p = pr("alice");
        p.body = "x".repeat(8000);
        let err = Api
            .ask(&config(&f.url, 4), &p, &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(
            err.to_string().contains("too little for this review"),
            "{err}"
        );
        assert!(bodies(&f).is_empty());
    }

    #[test]
    fn what_the_endpoint_says_about_length() {
        assert!(too_long(
            400,
            r#"{"error":{"code":"context_length_exceeded"}}"#
        ));
        assert!(too_long(
            400,
            "prompt is too long: 210000 tokens > 200000 maximum"
        ));
        assert!(too_long(413, "Request Entity Too Large"));
        assert!(too_long(400, "输入内容过长"));
        assert!(!too_long(429, "rate limit: too many tokens per minute"));
        assert!(!too_long(400, "model does not support tools"));
        assert!(!too_long(403, "超出额度"));
        assert_eq!(
            after_refusal("prompt is too long: 200000 tokens > 100000 maximum", 1000),
            425
        );
        assert_eq!(
            after_refusal(
                "maximum context length is 1000 tokens. However, your messages resulted in 4000 tokens",
                8000
            ),
            1700
        );
        assert_eq!(after_refusal("too long", 8000), 4000);
    }

    #[test]
    fn recheck_reserves_a_verdict_request_inside_the_deadline() {
        let seconds = Duration::from_secs;
        assert_eq!(recheck_tool_limit(seconds(15)), seconds(10));
        assert_eq!(recheck_tool_limit(seconds(90)), seconds(60));
        assert_eq!(recheck_tool_limit(seconds(300)), seconds(240));
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let patch = diff_of("src/main.rs", 3);
        let (_d, wt, ctx) = setup(&patch);
        fs::write(ctx.join(crate::review::RECHECK), "Check this change").unwrap();
        let mut cfg = config(&f.url, 200);
        cfg.review.timeout_min = 1.5;
        let run = |elapsed| {
            converse(
                &cfg,
                &pr("alice"),
                &wt,
                &ctx,
                "",
                "GitHub",
                true,
                Instant::now() - seconds(elapsed),
                None,
                None,
                &split_diff(&patch),
            )
        };
        assert!(matches!(run(61).unwrap(), Ended::Done(_)));
        assert!(run(91).is_err());
        let sent = bodies(&f);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["tool_choice"], "none");
    }

    /// Regression (redteam-2): a server that rejects the closing request (tool_choice "none") failed the review.
    #[test]
    fn a_rejected_closing_request_is_sent_again_without_tools() {
        let f = fake::serve(vec![
            (ROUTE, 200, reply("Looks good to me!")),
            (
                ROUTE,
                400,
                r#"{"error":{"message":"tool_choice none not supported"}}"#.into(),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        let b = bodies(&f);
        assert_eq!(b[1]["tool_choice"], "none");
        assert!(b[2]["tools"].is_null());
    }

    /// Regression (redteam-2): a long review had no overall time limit and could not be stopped, while the worker
    /// queues a review again once it runs past the limit. Past the limit the tools are withdrawn and one last request
    /// may answer; a stop request ends it between requests.
    #[test]
    fn the_review_keeps_to_its_time_limit_and_can_be_stopped() {
        let calls = || -> Vec<(&str, u16, String)> {
            (0..30)
                .map(|i| {
                    (
                        ROUTE,
                        200,
                        call(
                            &format!("c{i}"),
                            "list_dir",
                            json!({"path": format!("src/{i}")}),
                        ),
                    )
                })
                .collect()
        };
        let f = fake::serve(calls());
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let mut cfg = config(&f.url, 200);
        cfg.review.timeout_min = 0.0; // already past it
        let err = Api
            .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(err.to_string().contains("did not finish within"), "{err}");
        let b = bodies(&f);
        assert_eq!(b.len(), 1, "only the last request was sent");
        assert_eq!(b[0]["tool_choice"], "none");

        // stopped from outside (a direct approval) while it runs
        let f = fake::serve(calls());
        let cfg = config(&f.url, 200);
        let mut p = pr("alice");
        p.number = 9701; // a key of its own: tests run side by side and a stop is per PR
        let key = p.key();
        let seen = f.seen.clone();
        let stopper = std::thread::spawn(move || {
            while seen.lock().unwrap().len() < 3 {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                crate::util::abort(&key),
                "a running API review counts as stoppable"
            );
        });
        let err = Api.ask(&cfg, &p, &wt, &ctx, "", "GitHub").unwrap_err();
        stopper.join().unwrap();
        assert!(err.to_string().contains("stopped"), "{err}");
        assert!(f.seen.lock().unwrap().len() < 30);
        assert!(!crate::util::abort_target_exists(&p.key()));
    }

    /// Even an image with binary content needs manual verification. One
    /// model response suffices for the other changes, with or without tools.
    #[test]
    fn binary_assets_and_hidden_source_require_manual_review_without_nudges() {
        let bin = |p: &str| {
            format!(
                "diff --git a/{p} b/{p}
index 1..2 100644
Binary files a/{p} and b/{p} differ
"
            )
        };
        let diff = diff_of("src/main.rs", 3)
            + &diff_of(".gitattributes", 1)
            + &bin("src/auth.rs")
            + &bin("img/logo.png")
            + &bin("img/fake.png")
            + &bin("img/gone.png");
        let (_d, wt, ctx) = setup(&diff);
        fs::write(
            wt.join("src/auth.rs"),
            "fn check(t: &str) -> bool { t == \"letmein\" }
",
        )
        .unwrap();
        fs::create_dir_all(wt.join("img")).unwrap();
        fs::write(wt.join("img/logo.png"), [0x89u8, b'P', b'N', b'G', 0, 0, 1]).unwrap();
        fs::write(
            wt.join("img/fake.png"),
            "fn main() {}
",
        )
        .unwrap();
        for with_tools in [true, false] {
            let mut routes = vec![];
            if !with_tools {
                routes.push((
                    ROUTE,
                    400,
                    r#"{"error":{"message":"no tools"}}"#.to_string(),
                ));
            }
            routes.push((ROUTE, 200, reply(&verdict(true))));
            let f = fake::serve(routes);
            let v = Api
                .ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
                .unwrap();
            assert!(!v.approve_recommended);
            assert_eq!(v.meta.unseen.len(), 4);
            assert_eq!(bodies(&f).len(), if with_tools { 1 } else { 2 });
            let text = v.unable_reason;
            assert!(text.contains("src/auth.rs"), "tools: {with_tools}, {text}");
            assert!(text.contains("img/fake.png"), "tools: {with_tools}, {text}");
            assert!(text.contains("img/logo.png"), "tools: {with_tools}, {text}");
            assert!(text.contains("img/gone.png"), "tools: {with_tools}, {text}");
        }
    }

    /// Regression (redteam-3): a request that broke off near the time limit (or on a network error) failed the whole
    /// review and threw away what was read. Now the tools are withdrawn and one last request asks for the verdict.
    #[test]
    fn a_request_that_breaks_off_is_followed_by_one_for_the_verdict() {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let replies = [
            Some(call("c1", "list_dir", json!({"path": "src"}))),
            None, // the connection drops without an answer
            Some(reply(&verdict(true))),
        ];
        let server = std::thread::spawn(move || {
            let mut bodies = vec![];
            for answer in replies {
                let (mut s, _) = listener.accept().unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut b = vec![0; len];
                r.read_exact(&mut b).unwrap();
                bodies.push(String::from_utf8(b).unwrap());
                if let Some(a) = answer {
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK
Content-Type: application/json
Content-Length: {}
Connection: close

{a}",
                        a.len()
                    );
                }
            }
            bodies
        });
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        let bodies = server.join().unwrap();
        let last: Value = serde_json::from_str(&bodies[2]).unwrap();
        assert_eq!(last["tool_choice"], "none");
        let m = last["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(
            m["content"].as_str().unwrap().starts_with("Time is up"),
            "{m}"
        );
    }

    /// Live check against the endpoint in your own settings (it costs tokens): reviews one commit of this repository.
    /// `NOD_LIVE_API=1 cargo test live_review -- --ignored --nocapture`; `NOD_LIVE_COMMIT` (default ec6cdaf) picks
    /// the commit, `NOD_LIVE_KB` starts the review with a window of that many KiB (a small one makes the model fetch
    /// diffs with get_diff and take old results out).
    #[test]
    #[ignore]
    fn live_review_against_the_configured_endpoint() {
        if std::env::var("NOD_LIVE_API").as_deref() != Ok("1") {
            return;
        }
        let commit = std::env::var("NOD_LIVE_COMMIT").unwrap_or_else(|_| "ec6cdaf".into());
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let git = |args: &[&str], cwd: &Path| {
            let o = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            String::from_utf8_lossy(&o.stdout).into_owned()
        };
        let d = tempfile::tempdir().unwrap();
        let wt = d.path().join("wt");
        let ctx = d.path().join("wt-ctx");
        git(
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                wt.to_str().unwrap(),
                &commit,
            ],
            &repo,
        );
        fs::create_dir_all(&ctx).unwrap();
        let base = format!("{commit}^");
        super::super::coverage::generate(&wt, &ctx, &base, None, false).unwrap();
        fs::write(
            ctx.join("diffstat.txt"),
            git(&["diff", "--stat=200", &base, &commit], &wt),
        )
        .unwrap();
        fs::write(
            ctx.join("commits.txt"),
            git(
                &["log", "--format=%h %an %s", &format!("{base}..{commit}")],
                &wt,
            ),
        )
        .unwrap();
        let cfg = crate::vault::load().unwrap();
        if let Ok(kb) = std::env::var("NOD_LIVE_KB") {
            START_WINDOW.with(|w| w.set(kb.parse::<usize>().unwrap() * 1024));
        }
        let mut p = pr("live");
        p.repo = "larrygogo/nod".into();
        p.title = git(&["log", "-1", "--format=%s", &commit], &wt)
            .trim()
            .to_string();
        p.head = commit.clone();
        // NOD_LIVE_ENGINE picks another engine (antigravity, kimi, …) for the same check
        let engine = std::env::var("NOD_LIVE_ENGINE").unwrap_or_else(|_| "api".into());
        let res = crate::reviewer::engine_named(&cfg, &engine)
            .unwrap()
            .ask(&cfg, &p, &wt, &ctx, "", "GitHub");
        let _ = git(
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
            &repo,
        );
        let v = res.unwrap();
        eprintln!(
            "LIVE model={} requests={:?} {}s unseen={:?} minor={:?}
summary: {}
findings: {}
approve_recommended: {} unable: {:?}",
            v.meta.model,
            v.meta.turns,
            v.meta.duration_s,
            v.meta.unseen,
            v.meta.unseen_minor,
            v.summary,
            v.findings.len(),
            v.approve_recommended,
            v.unable_reason
        );
        for f in &v.findings {
            eprintln!("  [{}] {}:{} {}", f.severity, f.path, f.line, f.title);
        }
    }

    #[test]
    fn a_reply_that_is_not_json_gets_one_more_chance() {
        let f = fake::serve(vec![
            (ROUTE, 200, reply("Looks good to me!")),
            (ROUTE, 200, reply(&verdict(false))),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(!v.approve_recommended);
        let b = bodies(&f);
        assert_eq!(b[1]["tool_choice"], "none");
        let f = fake::serve(vec![(ROUTE, 200, reply("nope"))]);
        assert!(Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .is_err());
    }

    #[test]
    fn the_same_arguments_in_other_spacing_are_the_same_call() {
        assert!(same_args(r#"{"path": "a.rs"}"#, r#"{"path":"a.rs"}"#));
        assert!(!same_args(
            r#"{"path": "a.rs"}"#,
            r#"{"path":"a.rs","page":2}"#
        ));
        assert!(same_args("", " "));
    }

    #[test]
    fn local_endpoints() {
        for url in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:8080/v1",
            "http://[::1]:9000/v1",
            "http://gpu-box:11434/v1",
            "http://10.0.0.5:1234/v1",
        ] {
            assert!(is_local(url), "{url}");
        }
        for url in [
            "https://api.deepseek.com/v1",
            "https://user:pw@api.openai.com/v1",
            "https://localhost.example.com/v1",
        ] {
            assert!(!is_local(url), "{url}");
        }
    }

    #[test]
    fn batch_reminder_keeps_reading_when_unseen_diffs_remain() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 2000);
        let mut seq: Vec<(&str, u16, String)> = (0..BATCH_REMINDER_TURN)
            .map(|i| {
                (
                    ROUTE,
                    200,
                    call(
                        &format!("s{i}"),
                        "search",
                        json!({"pattern": format!("term{i}")}),
                    ),
                )
            })
            .collect();
        for (id, page) in [
            ("d1", 1),
            ("d2", 2),
            ("d3", 3),
            ("d4", 4),
            ("d5", 5),
            ("d6", 6),
            ("d7", 7),
            ("d8", 8),
        ] {
            seq.push((
                ROUTE,
                200,
                call(id, "get_diff", json!({"path": "src/big.rs", "page": page})),
            ));
        }
        seq.push((ROUTE, 200, reply(&verdict(true))));
        let f = fake::serve(seq);
        let (_d, wt, ctx) = setup(&diff);
        let v = Api
            .ask(&config(&f.url, 60), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let sent = bodies(&f);
        let reminder = sent[BATCH_REMINDER_TURN]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            reminder.contains("Do NOT stop early") && reminder.contains("src/big.rs"),
            "{reminder}"
        );
        assert!(v.approve_recommended);
    }

    #[test]
    fn early_unable_verdict_is_nudged_to_fetch_unseen_files() {
        // src/mid.rs fits into the first message room (~45 KB) leaving too little room for extra_a and extra_b,
        // yet extra_a + extra_b together fit in one batched `get_diff(paths: [...])` page (~16 KB).
        let diff = diff_of("src/main.rs", 3)
            + &diff_of("src/mid.rs", 1800)
            + &diff_of("src/extra_a.rs", 250)
            + &diff_of("src/extra_b.rs", 250);
        let unable = json!({
            "summary": "partial",
            "findings": [],
            "approve_recommended": false,
            "unable_reason": "too many files left"
        })
        .to_string();
        let f = fake::serve(vec![
            (ROUTE, 200, reply(&unable)),
            (
                ROUTE,
                200,
                call(
                    "b1",
                    "get_diff",
                    json!({"paths": ["src/extra_a.rs", "src/extra_b.rs"]}),
                ),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff);
        let v = Api
            .ask(&config(&f.url, 120), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let sent = bodies(&f);
        assert_eq!(sent.len(), 3);
        let nudge = sent[1]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            nudge.contains("do not give up early") && nudge.contains("src/extra_a.rs"),
            "{nudge}"
        );
        assert!(v.approve_recommended);
        assert!(v.unable_reason.is_empty());
        assert!(v.meta.unseen.is_empty(), "{:?}", v.meta.unseen);
    }

    #[test]
    fn early_unable_nudge_stops_when_model_makes_no_progress() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 2000);
        let unable = json!({
            "summary": "partial",
            "findings": [],
            "approve_recommended": false,
            "unable_reason": "still cannot read"
        })
        .to_string();
        let f = fake::serve(vec![
            (ROUTE, 200, reply(&unable)),
            (ROUTE, 200, reply(&unable)),
        ]);
        let (_d, wt, ctx) = setup(&diff);
        let err = Api
            .ask(&config(&f.url, 30), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        // Nudged once; second reply made zero progress on unseen count, so accepted immediately.
        assert_eq!(bodies(&f).len(), 2);
        assert!(err.to_string().contains("src/big.rs"), "{err}");
    }

    #[test]
    fn oversized_pr_is_reviewed_in_module_batches_and_merged() {
        let mut diff = String::new();
        for i in 0..8 {
            diff.push_str(&diff_of(&format!("migrations/m{i:02}.sql"), 1600));
        }
        for i in 0..8 {
            diff.push_str(&diff_of(
                &format!("crates/persistence/src/p{i:02}.rs"),
                1600,
            ));
        }
        for i in 0..8 {
            diff.push_str(&diff_of(&format!("crates/api/src/a{i:02}.rs"), 1600));
        }
        let (_d, wt, ctx) = setup(&diff);
        let finding_verdict = json!({
            "summary": "checked migrations",
            "findings": [{
                "issue_id": "1",
                "status": "new",
                "severity": "medium",
                "path": "migrations/m00.sql",
                "line": 1,
                "title": "missing index",
                "body": "what / fix",
                "introduced_by_pr": true,
                "verification": "verified in sql"
            }],
            "approve_recommended": false,
            "unable_reason": ""
        })
        .to_string();
        let second_verdict = finding_verdict
            .replace("migrations/m00.sql", "crates/api/src/a00.rs")
            .replace("missing index", "invalid response");
        // Plan creates 3 module batches at 512 KB window (each module ~400 KB > ~300 KB batch budget or 3 batches).
        let responses: Vec<(&str, u16, String)> = (0..12)
            .map(|i| {
                if i == 0 {
                    (ROUTE, 200, reply(&finding_verdict))
                } else if i == 1 {
                    (ROUTE, 200, reply(&second_verdict))
                } else {
                    (ROUTE, 200, reply(&verdict(true)))
                }
            })
            .collect();
        let f = fake::serve(responses);
        let v = Api
            .ask(&config(&f.url, 512), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let sent = bodies(&f);
        assert!(
            sent.len() >= 2,
            "expected multiple batches, got {}",
            sent.len()
        );
        let first_prompt = sent[0]["messages"][1]["content"].as_str().unwrap();
        assert!(
            first_prompt.contains("Large-PR batch review (1/"),
            "{first_prompt}"
        );
        // Batch 1 should start with priority modules (persistence/migrations).
        assert!(
            first_prompt.contains("migrations/m00.sql")
                || first_prompt.contains("crates/persistence/src/p00.rs"),
            "{first_prompt}"
        );
        // Later batch carries prior finding notes so the model avoids duplicates.
        let second_prompt = sent[1]["messages"][1]["content"].as_str().unwrap();
        assert!(second_prompt.contains("missing index"), "{second_prompt}");
        // Both batches numbered their finding "1". Neither may erase the other.
        assert!(v.meta.unseen.is_empty(), "unseen={:?}", v.meta.unseen);
        assert_eq!(v.findings.len(), 2);
        assert_eq!(v.findings[0].path, "migrations/m00.sql");
        assert_eq!(v.findings[1].path, "crates/api/src/a00.rs");
        assert!(!v.approve_recommended);
    }

    #[test]
    fn silent_early_stop_with_unstarted_files_is_nudged() {
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/extra_a.rs", 5000);
        // Model does 1 search turn, then returns a clean verdict (empty unable_reason) without fetching extra_a.rs.
        let f = fake::serve(vec![
            (ROUTE, 200, call("s1", "search", json!({"pattern": "main"}))),
            (ROUTE, 200, reply(&verdict(true))),
            (
                ROUTE,
                200,
                call("d1", "get_diff", json!({"paths": ["src/extra_a.rs"]})),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff);
        let err = Api
            .ask(&config(&f.url, 120), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(err.to_string().contains("src/extra_a.rs"), "{err}");
        assert!(bodies(&f).len() >= 3);
    }

    #[test]
    fn gateway_retries_share_the_request_deadline() {
        let f = fake::serve(vec![
            (ROUTE, 504, r#"{"error":{"message":"timeout"}}"#.into()),
            (ROUTE, 504, r#"{"error":{"message":"timeout"}}"#.into()),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        // The second backoff alone would exhaust the original budget.
        let result = post(
            &config(&f.url, 0),
            &json!({"model":"m","messages":[],"stream":true}),
            GATEWAY_RETRIES[1],
            true,
        );
        assert!(result.is_err());
        assert!(bodies(&f).len() <= 2);
    }

    #[test]
    fn child_replays_only_the_interrupted_turn_once_after_a_gateway_outage() {
        for recover in [true, false] {
            let mut script = vec![
                (ROUTE, 200, call("c1", "search", json!({"pattern":"run"}))),
                (ROUTE, 502, "bad gateway".into()),
                (ROUTE, 503, "unavailable".into()),
                (ROUTE, 502, "bad gateway".into()),
            ];
            script.push(if recover {
                (ROUTE, 200, reply(&verdict(true)))
            } else {
                (ROUTE, 502, "still unavailable".into())
            });
            let f = fake::serve(script);
            let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
            let mut cfg = config(&f.url, 200);
            cfg.assignment = "Host assignment (module)".into();
            let result = Api.ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub");
            let sent = bodies(&f);
            assert_eq!(sent.len(), 5);
            assert!(!tool_results(&sent[1]).is_empty());
            assert!(sent[2..].iter().all(|body| body == &sent[1]));
            if recover {
                assert!(result.unwrap().approve_recommended);
            } else {
                assert!(result.unwrap_err().to_string().contains("HTTP 502"));
            }
        }
    }

    #[test]
    fn a_short_rate_limit_continues_the_same_conversation() {
        let limited = r#"{"error":{"message":"API key rate limit exceeded (25/25 requests per minute); retry after 50ms"}}"#;
        let f = fake::serve(vec![
            (ROUTE, 200, call("c1", "search", json!({"pattern":"run"}))),
            (ROUTE, 429, limited.into()),
            (ROUTE, 429, limited.into()),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        let sent = bodies(&f);
        assert_eq!(sent.len(), 4);
        assert!(!tool_results(&sent[1]).is_empty());
        assert!(sent[2..].iter().all(|body| body == &sent[1]));
    }

    #[test]
    fn a_long_rate_limit_preserves_only_reset_metadata() {
        for text in [
            "upstream account active session limit reached; retry in 319s",
            "You've reached your 5-hour usage limit",
        ] {
            let f = fake::serve(vec![(ROUTE, 429, text.into())]);
            let err = post(
                &config(&f.url, 0),
                &json!({"model":"m","messages":[]}),
                Duration::from_secs(900),
                true,
            )
            .unwrap_err();
            let PostError::RateLimited { retry_at } = err else {
                panic!("{err}")
            };
            if text.contains("retry in") {
                assert!(retry_at.is_some());
            } else {
                assert!(retry_at.is_none());
            }
            assert_eq!(bodies(&f).len(), 1);
        }
    }

    #[test]
    fn rate_limit_reset_accepts_seconds_dates_and_body_hints() {
        let now = crate::util::now();
        let at = rate_limit_at(Some("300"), "provider details").unwrap();
        assert!(at >= now + 299. && at <= now + 301.);
        let at = rate_limit_at(Some("Wed, 21 Oct 2015 07:28:00 GMT"), "provider details").unwrap();
        assert_eq!(at, 1_445_412_480.);
        let at = rate_limit_at(None, "retry in 5 minutes").unwrap();
        assert!(at >= now + 299. && at <= now + 301.);
    }

    #[test]
    fn rate_limit_waits_follow_the_server_and_grow() {
        let wait = |header, body: &str, tries| limit_wait(header, body, tries);
        let secs = Duration::from_secs;
        assert_eq!(wait(Some(7), "retry after 1s", 0), Some(secs(7)));
        assert_eq!(wait(Some(61), "", 0), None);
        let hinted = wait(None, "Rate limit exceeded; retry after 5s", 0).unwrap();
        assert!(hinted > secs(4) && hinted <= secs(5), "{hinted:?}");
        assert_eq!(wait(Some(0), "", 3), Some(LIMIT_STEP * 8));
        assert_eq!(wait(None, "too many requests", 1), Some(LIMIT_STEP * 6));
        assert_eq!(wait(None, "too many requests", 2), None);
    }

    #[test]
    fn a_rate_limit_holds_other_models_on_the_same_key_only() {
        let f = fake::serve(vec![(ROUTE, 200, reply("{}"))]);
        let cfg = config(&f.url, 0);
        hold_requests(&limit_key(&cfg.review.api), Duration::from_millis(600));
        let ask = |cfg: &Config| {
            let start = Instant::now();
            post(
                cfg,
                &json!({"model":"m","messages":[]}),
                Duration::from_secs(30),
                true,
            )
            .unwrap();
            start.elapsed()
        };
        let mut other_key = cfg.clone();
        other_key.review.api.key = "sk-other".into();
        assert!(ask(&other_key) < Duration::from_millis(400));
        let mut other_model = cfg.clone();
        other_model.review.api.model = "another".into();
        assert!(ask(&other_model) >= Duration::from_millis(100));
        // Too little time left to wait: send it now.
        hold_requests(&limit_key(&cfg.review.api), Duration::from_secs(60));
        let start = Instant::now();
        post(
            &cfg,
            &json!({"model":"m","messages":[]}),
            Duration::from_secs(30),
            true,
        )
        .unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn transient_502_is_retried_before_failing() {
        let f = fake::serve(vec![
            (ROUTE, 502, "<html>502 Bad Gateway</html>".into()),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 3));
        let v = Api
            .ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert!(v.approve_recommended);
        assert_eq!(bodies(&f).len(), 2);
    }

    #[test]
    fn merge_keeps_strongest_evidence_in_both_orders_with_or_without_issue_id() {
        let d = tempfile::tempdir().unwrap();
        let files = split_diff(&diff_of("a.py", 3));
        for id in ["", "ongoing"] {
            let outcome = |sev: &str| {
                let mut v = crate::review::tests::clean();
                let mut f = crate::review::tests::finding(sev, true, 1);
                f.issue_id = id.into();
                f.verification = format!("{sev} evidence");
                if !id.is_empty() && sev == "high" {
                    f.line = 20;
                }
                v.findings.push(f);
                Outcome {
                    verdict: v,
                    model: "fake".into(),
                    requests: 1,
                    input: 10,
                    cached: None,
                    output: None,
                    partial_usage: false,
                    unseen: vec![],
                    unseen_minor: vec![],
                    missing_ranges: HashMap::new(),
                    seen: BTreeSet::from(["a.py".to_string()]),
                }
            };
            for (a, b) in [("low", "high"), ("high", "low")] {
                let v = merge_batch_outcomes(
                    vec![("b1".into(), outcome(a)), ("b2".into(), outcome(b))],
                    &files,
                    d.path(),
                    None,
                    true,
                )
                .verdict;
                assert_eq!(v.findings.len(), 1);
                assert_eq!(v.findings[0].severity, "high");
                assert_eq!(v.findings[0].verification, "high evidence");
                assert!(!v.approve_recommended);
            }
        }
    }

    #[test]
    fn missing_patch_never_reaches_a_model() {
        let (_d, wt, ctx) = setup(&diff_of("src/main.rs", 2));
        fs::remove_file(ctx.join("diff.patch")).unwrap();
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let err = Api
            .ask(&config(&f.url, 200), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap_err();
        assert!(err.to_string().contains("diff.patch"));
        assert!(bodies(&f).is_empty());
    }

    #[test]
    fn merge_batch_outcomes_dedups_issue_ids_and_prefers_open_over_resolved() {
        let d = tempfile::tempdir().unwrap();
        let files = split_diff(&diff_of("src/a.rs", 3));
        let open_finding = crate::review::Finding {
            issue_id: "id-1".into(),
            status: "still_open".into(),
            verification: "checked".into(),
            severity: "medium".into(),
            path: "src/a.rs".into(),
            line: 1,
            title: "bug".into(),
            body: "still broken".into(),
            introduced_by_pr: true,
            found_by: vec![],
        };
        let dup_finding = crate::review::Finding {
            line: 2,
            ..open_finding.clone()
        };
        let o1 = Outcome {
            verdict: Verdict {
                coverage: vec![],
                resolved: vec![],
                summary: "batch 1".into(),
                verification_notes: vec!["Verify SDK callback".into()],
                findings: vec![open_finding],
                approve_recommended: false,
                unable_reason: String::new(),
                meta: Default::default(),
            },
            model: "m".into(),
            requests: 2,
            input: 100,
            cached: Some(50),
            output: Some(20),
            partial_usage: false,
            unseen: vec![],
            unseen_minor: vec![],
            missing_ranges: HashMap::new(),
            seen: BTreeSet::from(["src/a.rs".to_string()]),
        };
        let o2 = Outcome {
            verdict: Verdict {
                coverage: vec![],
                resolved: vec![
                    crate::review::Resolution {
                        issue_id: "id-1".into(),
                        status: "fixed".into(),
                        evidence: "conflicting batch".into(),
                    },
                    crate::review::Resolution {
                        issue_id: "id-2".into(),
                        status: "fixed".into(),
                        evidence: "verified fixed".into(),
                    },
                ],
                summary: "batch 2".into(),
                verification_notes: vec!["Verify SDK callback".into(), "Check archive".into()],
                findings: vec![dup_finding],
                approve_recommended: true,
                unable_reason: String::new(),
                meta: Default::default(),
            },
            model: "m".into(),
            requests: 1,
            input: 80,
            cached: Some(40),
            output: Some(10),
            partial_usage: false,
            unseen: vec![],
            unseen_minor: vec![],
            missing_ranges: HashMap::new(),
            seen: BTreeSet::new(),
        };
        let merged = merge_batch_outcomes(
            vec![("b1".into(), o1), ("b2".into(), o2)],
            &files,
            d.path(),
            None,
            true,
        );
        assert_eq!(merged.verdict.findings.len(), 1);
        assert_eq!(merged.verdict.findings[0].issue_id, "id-1");
        assert_eq!(
            merged.verdict.verification_notes,
            ["Verify SDK callback", "Check archive"]
        );
        assert!(!merged.verdict.approve_recommended);
        assert_eq!(merged.verdict.resolved.len(), 1);
        assert_eq!(merged.verdict.resolved[0].issue_id, "id-2");
    }

    #[test]
    fn batch_failure_keeps_completed_batches_with_unable_reason() {
        let mut diff = String::new();
        for i in 0..8 {
            diff.push_str(&diff_of(&format!("migrations/m{i:02}.sql"), 1600));
        }
        for i in 0..8 {
            diff.push_str(&diff_of(
                &format!("crates/persistence/src/p{i:02}.rs"),
                1600,
            ));
        }
        for i in 0..8 {
            diff.push_str(&diff_of(&format!("crates/api/src/a{i:02}.rs"), 1600));
        }
        let (_d, wt, ctx) = setup(&diff);
        let f = fake::serve(vec![
            (ROUTE, 200, reply(&verdict(true))),
            // Second batch fails with non-retried HTTP 500
            (ROUTE, 500, "internal error".into()),
        ]);
        let o = Api::try_batched(
            &config(&f.url, 512),
            &pr("alice"),
            &wt,
            &ctx,
            "",
            "GitHub",
            Instant::now(),
            &super::super::coverage::load(&ctx).unwrap(),
        )
        .unwrap()
        .expect("the oversized PR should use batches");
        assert!(!o.verdict.approve_recommended);
        assert!(
            o.verdict.unable_reason.contains("Batch 2/"),
            "{}",
            o.verdict.unable_reason
        );
        assert!(!o.unseen.is_empty());
    }

    #[test]
    fn retry_after_header_parses_http_dates_and_rejects_non_finite() {
        let now = 1_700_000_000.0;
        assert_eq!(retry_after_header(Some("7"), now), Some((7, now + 7.0)));
        assert_eq!(retry_after_header(Some("0"), now), Some((0, now)));
        assert_eq!(retry_after_header(Some("NaN"), now), None);
        assert_eq!(retry_after_header(Some("inf"), now), None);
        let future = chrono::DateTime::from_timestamp(now as i64 + 12, 0)
            .unwrap()
            .to_rfc2822();
        let (wait, at) = retry_after_header(Some(&future), now).unwrap();
        assert_eq!((wait, at), (12, now + 12.0));
        let past = chrono::DateTime::from_timestamp(now as i64 - 10, 0)
            .unwrap()
            .to_rfc2822();
        assert_eq!(retry_after_header(Some(&past), now), Some((0, now - 10.0)));
    }

    #[test]
    fn batch_propagates_rate_limit_auth_and_native_protocol_errors() {
        let mut diff = String::new();
        for i in 0..8 {
            diff.push_str(&diff_of(&format!("migrations/m{i:02}.sql"), 1600));
        }
        for i in 0..8 {
            diff.push_str(&diff_of(
                &format!("crates/persistence/src/p{i:02}.rs"),
                1600,
            ));
        }
        for i in 0..8 {
            diff.push_str(&diff_of(&format!("crates/api/src/a{i:02}.rs"), 1600));
        }
        let (_d, wt, ctx) = setup(&diff);
        let files = super::super::coverage::load(&ctx).unwrap();
        let native_body = json!({"error":{"message":
            "antigravity account pool is restricted to native AGY harness protocols (/v1beta and /v1internal:*)"
        }}).to_string();
        for (status, body, is_transient, is_native) in [
            (429, "quota exhausted".to_string(), true, false),
            (401, "unauthorized".to_string(), false, false),
            (403, "forbidden".to_string(), false, false),
            (400, native_body, false, true),
        ] {
            let f = fake::serve(vec![
                (ROUTE, 200, reply(&verdict(true))),
                (ROUTE, status, body),
            ]);
            let err = Api::try_batched(
                &config(&f.url, 512),
                &pr("alice"),
                &wt,
                &ctx,
                "",
                "GitHub",
                Instant::now(),
                &files,
            )
            .err()
            .expect("fatal batch error must propagate");
            assert_eq!(
                err.is::<super::super::TransientService>(),
                is_transient,
                "{err}"
            );
            assert_eq!(err.is::<NativeProtocolError>(), is_native, "{err}");
            if status == 401 || status == 403 {
                assert!(err.to_string().contains(&format!("HTTP {status}")), "{err}");
            }
        }
    }
}
