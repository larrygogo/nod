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

use super::api_tools::{
    covered, is_low_value, opaque_section, pack, result_max, split_diff, FileDiff, Tools,
};
use super::{verdict_from_text, Engine};
use crate::config::Config;
use crate::forge::Pr;
use crate::review::{build_prompt_with, trace, Verdict};

pub struct Api;

// Remember only rejected defaults for this process. User overrides always win.
type ParameterScope = (String, String, String, &'static str);

fn rejected_defaults() -> &'static Mutex<std::collections::HashSet<ParameterScope>> {
    static CACHE: OnceLock<Mutex<std::collections::HashSet<ParameterScope>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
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
/// Once the model has had several tool exchanges, ask it to batch remaining
/// questions. The tools stay available for follow-up evidence.
const BATCH_REMINDER_TURN: usize = 5;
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
        "You cannot open the paths below directly. Instead you have read-only tools on this PR's checkout, with paths relative to the repository root: get_diff (one changed file's diff), read_file, list_dir and search. The diff stat, the commits and as much of the diff as fits are at the end of this message; fetch every diff marked as not included with get_diff before you conclude. In a long conversation older tool results may be taken out to fit your context, so note what you find as you go. The tools cannot change or run anything."
    } else {
        "你不能直接打开下面提到的路径，但可以用只读工具访问这个 PR 的检出（路径相对仓库根目录）：get_diff 取某个改动文件的 diff，read_file 读文件，list_dir 列目录，search 搜索。改动文件列表、提交列表和放得下的 diff 已经附在消息末尾；标明没有附上的文件，下结论前要用 get_diff 逐个取来看。对话长了，较早的工具结果可能会被移出对话以放进你的上下文，所以边看边记下发现。工具不能修改或执行任何东西。"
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

/// The first user message, and the diff split into files.
pub struct Prepared {
    pub user: String,
    pub files: Vec<FileDiff>,
    /// Files whose whole diff is in the message.
    pub included: Vec<String>,
    /// Changed files the last review saw and the newer commits did not touch (a review of what changed since).
    pub before: Vec<String>,
}

/// The user message, at most about `space` bytes: the prompt plus the change itself. With tools, a change that fits
/// with room for two tool results (`rmax` each) goes in whole; a bigger one leaves room for four results (but takes
/// at least half of what the prompt leaves). Without tools, all of the space.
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
    let read = |n: &str| std::fs::read_to_string(ctx.join(n)).unwrap_or_default();
    let en = cfg.language == "en";
    let line = if with_tools {
        tools_on(&cfg.language)
    } else {
        tools(&cfg.language)
    };
    let files = split_diff(&read("diff.patch"));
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
{summary:string,approve_recommended:boolean,unable_reason:string,findings:[{issue_id:string,status:string,verification:string,severity:high|medium|low|nit,path:string,line:integer,title:string,body:string,introduced_by_pr:boolean}],resolved:[{issue_id:string,status:fixed|invalid,evidence:string}]}"#,
        read("diffstat.txt").trim(),
        read("commits.txt").trim(),
    );
    let (now, before): (Vec<FileDiff>, Vec<FileDiff>) = match &prev {
        Some(p) => {
            let changed = crate::review::Previous::changed_files(ctx);
            files
                .iter()
                .cloned()
                .partition(|f| changed.contains(&f.path) || p.unseen.contains(&f.path))
        }
        None => (files.clone(), vec![]),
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
            (true, true) => "\nThe diffs of these changed files did not fit into this message. Fetch each with get_diff before you conclude:",
            (true, false) => "\n下面这些改动文件的 diff 放不下，没有附在这条消息里。下结论前用 get_diff 逐个取来看：",
            (false, true) => "\nThe diffs of these changed files did not fit and were not sent. Your verdict does not cover them and Nod will not approve on it; if what you can see is not enough for a trustworthy verdict, say so in unable_reason:",
            (false, false) => "\n下面这些改动文件的 diff 放不下，没有发给你。你的结论覆盖不到它们，Nod 不会据此 approve；如果看到的内容不足以给出可信的结论，在 unable_reason 里说明：",
        };
        user.push_str(head);
        user.push('\n');
        list_files(&mut user, &p.left_out, en);
    }
    if !before.is_empty() {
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
    let checks = crate::review::checks::for_diff(if prev.is_some() { &since } else { &p.text }, en);
    if user.len() + checks.len() + 2 * rmax <= space * 9 / 10 {
        user.push_str(&checks);
    }
    Prepared {
        user,
        files,
        included: p.included,
        before: before.into_iter().map(|f| f.path).collect(),
    }
}

/// Whether the review builds on the last one: there is one to build on, the model can fetch the diffs left out, and
/// the change since fits into half of the message's `space` (it cannot be fetched). Otherwise the whole PR.
fn builds_on_last(ctx: &Path, with_tools: bool, space: usize) -> bool {
    with_tools
        && crate::review::Previous::read(ctx).is_some()
        && std::fs::metadata(ctx.join(crate::review::INCREMENTAL_PATCH))
            .is_ok_and(|m| m.len() as usize + 64 <= space * 9 / 10 / 2)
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

#[allow(clippy::result_large_err)]
fn post(cfg: &Config, body: &Value, timeout: Duration) -> std::result::Result<Value, ureq::Error> {
    let a = &cfg.review.api;
    let base = a.base_url.trim_end_matches('/');
    // other protocols: the same conversation, translated on the way out and back
    let (path, out, back): (String, Value, fn(&Value) -> Value) = match a.protocol.as_str() {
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
            format!("models/{}:generateContent", a.model),
            super::api_google::request(body),
            super::api_google::response,
        ),
        _ => ("chat/completions".into(), body.clone(), |v: &Value| {
            v.clone()
        }),
    };
    let url = format!("{base}/{path}");
    let mut tries = 0;
    loop {
        let req = signed(a, agent().post(&url))
            .timeout(timeout)
            .set("Content-Type", "application/json");
        match req.send_json(out.clone()) {
            // the request never got to the server (refused, no local port free, name not resolved): nothing was
            // asked of the model yet, so asking again costs nothing
            Err(ureq::Error::Transport(e))
                if tries < CONNECT_RETRIES.len() && not_connected(&e) =>
            {
                crate::warn!("cannot reach {url} ({e}); trying again");
                std::thread::sleep(CONNECT_RETRIES[tries]);
                tries += 1;
            }
            r => {
                let res: Value = r?.into_json()?;
                return Ok(back(&res));
            }
        }
    }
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

/// One connection pool for every request to an endpoint. A new connection per request (a review makes dozens) leaves
/// each closed socket holding a local port for minutes, and a busy machine runs out of them (seen: os error 10048,
/// "only one usage of each socket address", on the very next request).
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        ureq::AgentBuilder::new()
            .tls_config(tls.into())
            .max_idle_connections_per_host(4)
            .build()
    })
}

/// The text of a reply: a string, or (some servers) a list of parts with text in them.
fn message_text(m: &Value) -> String {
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
        "google" if !a.key.is_empty() => req.set("x-goog-api-key", &a.key),
        "google" => req,
        _ if a.key.is_empty() => req,
        _ => req.set("Authorization", &format!("Bearer {}", a.key)),
    }
}

/// The request that lists the endpoint's models (also how the health check sees it is reachable and the key works).
pub fn models_request(a: &crate::config::ApiEngine, timeout: Duration) -> ureq::Request {
    let base = a.base_url.trim_end_matches('/');
    let url = match a.protocol.as_str() {
        "anthropic" => format!("{base}/models?limit=1000"),
        "google" => format!("{base}/models?pageSize=1000"),
        _ => format!("{base}/models"),
    };
    signed(a, agent().get(&url)).timeout(timeout)
}

/// The endpoint's models: id, the context length when the endpoint says it, and its display name.
pub fn list_models(a: &crate::config::ApiEngine) -> Result<Vec<crate::config::ApiModel>> {
    let v: Value = match models_request(a, Duration::from_secs(20)).call() {
        Ok(r) => r.into_json()?,
        Err(ureq::Error::Status(code, r)) => {
            // the provider's own words when it gives them ({"error": {"message": …}} or {"message": …})
            let body = r.into_string().unwrap_or_default();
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
        if a.protocol == "google"
            && !m["supportedGenerationMethods"]
                .as_array()
                .is_some_and(|x| x.iter().any(|g| g == "generateContent"))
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
}

/// Sort the changed files the model did not see: low-value and really binary ones are listed only; the rest hold
/// the approval. A file git showed only as "Binary files … differ" was never seen, whatever the message held.
fn unseen(tools: &Tools, seen: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    let (mut hold, mut minor) = (vec![], vec![]);
    for f in tools.files() {
        let opaque = opaque_section(&f.text);
        if !opaque && seen.contains(&f.path) {
            continue;
        }
        if is_low_value(&f.path) || (opaque && tools.really_binary(&f.path)) {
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
    /// The part of a changed file's diff the result holds (get_diff).
    range: Option<(String, usize, usize)>,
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
        let p = message(
            self.cfg,
            self.pr,
            self.ctx,
            self.discussion,
            self.platform,
            self.with_tools,
            first.saturating_sub(by),
            result_max(self.window),
            self.incremental,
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
                .position(|c| !c.removed && c.idx < before && c.range.is_some() == diff)
        };
        let Some(i) = pick(false).or_else(|| if diffs { pick(true) } else { None }) else {
            return false;
        };
        let stub = self.removed_text();
        let c = &mut self.calls[i];
        c.removed = true;
        c.range = None;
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
            c.range = self.tools.last_range.clone();
            self.msgs[c.idx]["content"] = json!(out);
        }
        Ok(())
    }

    /// A request was answered and not cut: what it held reached the model.
    fn delivered(&mut self) {
        self.seen_inline.extend(self.inline.iter().cloned());
        for c in self.calls.iter_mut().filter(|c| !c.removed && !c.delivered) {
            c.delivered = true;
            self.seen_ranges.extend(c.range.clone());
        }
    }

    /// The changed files whose whole diff reached the model: in the first message, or in get_diff results (also
    /// those taken out of the conversation later; the model read them and was told to note what it found).
    fn seen(&self) -> BTreeSet<String> {
        let mut s = covered(self.tools.files(), &self.seen_ranges);
        s.extend(self.seen_inline.iter().cloned());
        s
    }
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
) -> Result<Ended> {
    let en = cfg.language == "en";
    let key = pr.tracking_key();
    // the review's time limit: past it the tools are withdrawn and one last request (at most 5 minutes) may answer,
    // which keeps the review well inside the limit after which the worker takes it for dead and queues it again
    let limit = Duration::from_secs_f64(cfg.review.timeout_min * 60.0);
    let mut late_sent = false;
    // a request that broke off (timed out at the limit, or the network) after some reading: withdraw and ask once
    let mut broke_off = false;
    let window = start_window(cfg);
    let defs = if with_tools { size(&Tools::defs()) } else { 0 };
    let rmax = result_max(window);
    let space = window.saturating_sub(reserve(window) + SYSTEM.len() + 64 + defs);
    let incremental = builds_on_last(ctx, with_tools, space);
    let prep = message(
        cfg,
        pr,
        ctx,
        discussion,
        platform,
        with_tools,
        space,
        rmax,
        incremental,
    );
    trace::emit(pr, "api.context", || {
        json!({
            "model": cfg.review.api.model, "protocol": cfg.review.api.protocol,
            "tools": with_tools, "incremental": incremental, "window_bytes": window,
            "prompt_bytes": prep.user.len(), "files": prep.files.len(),
            "included": prep.included.len(), "previous": prep.before.len(),
            "discussion_bytes": discussion.len()
        })
    });
    let mut t = Talk {
        cfg,
        pr,
        ctx,
        discussion,
        platform,
        with_tools,
        incremental,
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
        // what the last review saw and the newer commits left alone counts as seen
        seen_inline: prep.before.into_iter().collect(),
        tools: Tools::new(wt, prep.files, rmax),
    };
    t.size_pages();
    let mut requests = 0u64;
    let (mut input, mut cached, mut output) = (0u64, None::<u64>, None::<u64>);
    let mut partial_usage = false;
    // whether the endpoint has answered at all yet
    let mut answered = false;
    let (mut closing, mut json_mode, mut fixed) = (false, true, false);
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
    let mut temperature = !extra.contains_key("temperature")
        && !rejected_defaults()
            .lock()
            .unwrap()
            .contains(&scope("temperature"));
    // OpenAI routes requests with the same key to the same cache, and relays keep them on the same upstream account:
    // without it the requests of one review can land where the conversation so far was never cached
    let mut cache_key = matches!(
        cfg.review.api.protocol.as_str(),
        "" | "openai" | "openai-responses"
    )
    .then(|| cache_key(pr))
    .filter(|_| {
        !rejected_defaults()
            .lock()
            .unwrap()
            .contains(&scope("prompt_cache_key"))
    });
    loop {
        if crate::util::stop_requested(&key) {
            bail!("the review was stopped");
        }
        let late = start.elapsed() >= limit;
        if late && late_sent {
            bail!(
                "the API review did not finish within {} minutes",
                cfg.review.timeout_min
            );
        }
        if with_tools && !closing && late {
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
                if v.is_null() {
                    b.remove(k);
                } else {
                    b.insert(k.clone(), v.clone());
                }
            }
        }
        requests += 1;
        let sent = size(&body["messages"]);
        let timeout = if late {
            late_sent = true;
            limit.clamp(Duration::from_secs(60), Duration::from_secs(300))
        } else {
            limit
                .saturating_sub(start.elapsed())
                .max(Duration::from_secs(60))
        };
        trace::emit(pr, "api.request", || {
            json!({
                "request": requests, "messages_bytes": sent, "window_bytes": t.window,
                "tool_rounds": t.turns, "closing": closing, "timeout_ms": timeout.as_millis()
            })
        });
        let request_started = Instant::now();
        let result = post(cfg, &body, timeout);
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
                Err(ureq::Error::Status(code, _)) => data["http_error"] = json!(code),
                Err(_) => data["transport_error"] = json!(true),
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
        let res = match result {
            Ok(v) => v,
            Err(ureq::Error::Status(code, r)) => {
                let text = r.into_string().unwrap_or_default();
                if too_long(code, &text) {
                    t.narrow(after_refusal(&text, sent), &key)?;
                    retry("context_limit");
                    late_sent = false;
                    continue;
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
                    400 | 422 if !with_tools && json_mode && text.contains("response_format") => {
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
            Err(ureq::Error::Transport(e))
                if with_tools && answered && !broke_off && !late_sent =>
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
                // the last request gets its own time even past the limit
                late_sent = false;
                continue;
            }
            Err(e) => bail!("cannot reach the API: {e}"),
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
        t.delivered();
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
                        range: t.tools.last_range.clone(),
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
            if stale >= STALE_TURNS && !closing {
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
                trace::emit(
                    pr,
                    "api.batch_reminder",
                    || json!({"request": requests, "turn": t.turns}),
                );
                t.msgs.push(json!({"role":"user","content": if en {
                    "Check which changed files and earlier issues still need evidence. If coverage is complete, give the concise JSON verdict now. Otherwise batch independent lookups for the remaining questions in one turn. Use existing results for facts already checked. Record essential gaps in unable_reason."
                } else {
                    "核对还有哪些改动文件和历史问题缺证据。已覆盖就直接给精简 JSON 结论。还有具体疑点时，把独立查询放在同一轮，已核实的事实复用已有结果。影响判断的证据缺口写入 unable_reason。"
                }}));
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
                let (unseen, unseen_minor) = unseen(&t.tools, &t.seen());
                return Ok(Ended::Done(Box::new(Outcome {
                    verdict,
                    model: res["model"].as_str().unwrap_or("").to_string(),
                    requests,
                    input,
                    cached,
                    output,
                    partial_usage,
                    unseen,
                    unseen_minor,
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

/// The prompt cache key of a review: the same for every request about one commit of one PR, and saying nothing about
/// the repository to the endpoint.
fn cache_key(pr: &Pr) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (pr.key(), &pr.head).hash(&mut h);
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
        let o = match converse(cfg, pr, wt, ctx, discussion, platform, true, start)? {
            Ended::Done(o) => o,
            Ended::NoTools => {
                crate::warn!(
                    "{}: the API rejected the request with tools; reviewing with the diff alone",
                    pr.key()
                );
                match converse(cfg, pr, wt, ctx, discussion, platform, false, start)? {
                    Ended::Done(o) => o,
                    Ended::NoTools => unreachable!("only a request with tools ends this way"),
                }
            }
        };
        let mut v = o.verdict;
        // the model's own "_meta", if it wrote one, is not trusted
        v.meta = Default::default();
        v.meta.unseen = o.unseen;
        v.meta.unseen_minor = o.unseen_minor;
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
        fs::write(ctx.join("diffstat.txt"), "src/main.rs | 3 +").unwrap();
        fs::write(ctx.join("commits.txt"), "abc fix").unwrap();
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
        )
        .unwrap_err();
        assert!(matches!(err, ureq::Error::Transport(_)));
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
        let m = list_models(&a).unwrap();
        assert_eq!((m[0].id.as_str(), m[0].context), ("deepseek-chat", 65536));
        assert_eq!(f.seen.lock().unwrap()[0].auth, "Bearer sk-test");

        let g = fake::serve(vec![("GET /v1/models", 200, json!({"models": [
            {"name": "models/gemini-3-pro", "displayName": "Gemini 3 Pro", "inputTokenLimit": 1048576, "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/text-embedding-004", "supportedGenerationMethods": ["embedContent"]},
        ]}).to_string())]);
        a.base_url = format!("{}/v1", g.url);
        a.protocol = "google".into();
        let m = list_models(&a).unwrap();
        assert_eq!(
            m,
            vec![crate::config::ApiModel {
                id: "gemini-3-pro".into(),
                context: 1048576,
                name: "Gemini 3 Pro".into()
            }]
        );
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
        let v = Api
            .ask(&config(&f.url, 140), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        assert_eq!(b.len(), 6);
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
        // every page of src/big.rs was fetched: seen; Cargo.lock never: listed, not blocking
        assert!(v.meta.unseen.is_empty(), "{:?}", v.meta.unseen);
        assert_eq!(v.meta.unseen_minor, ["Cargo.lock"]);
        assert_eq!(v.meta.turns, Some(6));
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
            fs::write(ctx.join(crate::review::INCREMENTAL_PATCH), "+SINCE-LINE\n").unwrap();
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
            let v = Api
                .ask(&config(&f.url, 30), &pr("alice"), &wt, &ctx, "", "GitHub")
                .unwrap();
            let user = bodies(&f)[0]["messages"][1]["content"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(user.contains("## incremental.patch\n```diff\n+SINCE-LINE\n"));
            assert!(user.contains("PREVIOUS_REVIEW") && user.contains("+line 2 of src/main.rs"));
            assert!(!user.contains("+line 0 of src/big.rs"));
            if unseen_before {
                assert_eq!(v.meta.unseen, ["src/big.rs"]);
                assert!(!user.contains("newer commits do not touch"));
            } else {
                assert!(v.meta.unseen.is_empty(), "{:?}", v.meta.unseen);
                assert!(
                    user.contains("newer commits do not touch them")
                        && user.contains("- src/big.rs (")
                );
            }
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
        let diff = diff_of("src/main.rs", 3) + &diff_of("src/big.rs", 2000);
        let f = fake::serve(vec![(ROUTE, 200, reply(&verdict(true)))]);
        let (_d, wt, ctx) = setup(&diff);
        let v = Api
            .ask(&config(&f.url, 30), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert_eq!(v.meta.unseen, ["src/big.rs"]);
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
        let v = Api
            .ask(&config(&f.url, 30), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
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
        assert_eq!(v.meta.unseen, ["src/big.rs"]);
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
        p.body = "x".repeat(5500);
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
        let diff: String = names.iter().map(|p| diff_of(p, 700)).collect();
        let (_d, wt, ctx) = setup(&diff);
        for name in &names {
            fs::write(wt.join(name), "line 1 of\n".repeat(50)).unwrap();
        }
        Api.ask(&config(&f.url, 384), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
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
        p.body = "x".repeat(3100);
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
        p.body = "x".repeat(3100);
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
        let v = Api
            .ask(&config(&f.url, 260), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        let first = b[0]["messages"][1]["content"].as_str().unwrap();
        assert!(first.contains("+line 3799 of src/mid.rs") && !first.contains("END_MARKER"));
        let results: String = tool_results(b.last().unwrap()).concat();
        assert!(results.contains("END_MARKER") && !results.contains("output cut"));
        assert_eq!(v.meta.unseen, ["src/other.rs"]);
        // only the first page: unseen, so no approval
        let f = fake::serve(vec![
            (
                ROUTE,
                200,
                call("p1", "get_diff", json!({"path": "src/data.rs"})),
            ),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        let v = Api
            .ask(&config(&f.url, 260), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        assert_eq!(v.meta.unseen, ["src/data.rs", "src/other.rs"]);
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
        p.body = "背景说明。".repeat(200); // 3 KB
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
        let cfg = config(&f.url, 0);
        let v = Api
            .ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        assert_eq!(b.len(), 2);
        let sent = size(&b[0]["messages"]);
        let second = size(&b[1]["messages"]) + size(&b[1]["tools"]);
        assert!(sent > 250 * 1024);
        assert!(second <= sent / 3, "{second} after {sent}");
        assert!(b[1]["tools"].is_array(), "still with tools");
        let user = b[1]["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("- src/big.rs ("));
        assert_eq!(v.meta.unseen, ["src/big.rs"]);
        // learned
        Api.ask(&cfg, &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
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
        let v = Api
            .ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        assert_eq!(b.len(), 2);
        assert!(size(&b[0]["messages"]) > 90 * 1024);
        let n = size(&b[1]["messages"]) + size(&b[1]["tools"]);
        assert!(n <= 4096 * BYTES_PER_TOKEN, "{n}");
        assert_eq!(
            v.meta.unseen,
            ["src/big.rs"],
            "the cut verdict was not used"
        );

        // loaded in Ollama with 8192 tokens: the first request already fits
        let ps = json!({"models": [{"name": "deepseek-chat:latest", "context_length": 8192}]})
            .to_string();
        let f = fake::serve(vec![
            ("GET /api/ps", 200, ps),
            (ROUTE, 200, reply(&verdict(true))),
        ]);
        Api.ask(&config(&f.url, 0), &pr("alice"), &wt, &ctx, "", "GitHub")
            .unwrap();
        let b = bodies(&f);
        assert_eq!(b.len(), 1);
        assert!(size(&b[0]["messages"]) + size(&b[0]["tools"]) <= 8192 * BYTES_PER_TOKEN);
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

    /// Regression (redteam-3): one `-diff` line in the PR's .gitattributes made git print a source file's change as
    /// "Binary files … differ"; that line counted as seen and the review approved. A file git showed no changes of is
    /// never seen, and only a really binary one (binary extension and content, or deleted) is let through.
    #[test]
    fn a_change_git_did_not_show_holds_the_approval_unless_really_binary() {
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
            assert_eq!(
                v.meta.unseen,
                ["src/auth.rs", "img/fake.png"],
                "tools: {with_tools}"
            );
            assert_eq!(v.meta.unseen_minor, ["img/logo.png", "img/gone.png"]);
            let c = Config::default();
            assert_eq!(
                crate::review::decide(&c, &pr("alice"), &v, "success", "me").0,
                "COMMENT"
            );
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
        fs::write(
            ctx.join("diff.patch"),
            git(&["diff", "-U8", &base, &commit], &wt),
        )
        .unwrap();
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
}
