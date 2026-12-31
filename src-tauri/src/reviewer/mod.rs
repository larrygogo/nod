//! Review engines: Claude Code, OpenAI Codex CLI, Google Antigravity CLI, Kimi Code CLI, any OpenAI-compatible API,
//! and external plugins.
//!
//! Every engine gets the same checkout (made from the PR's code host) and must return the same structured verdict;
//! what happens with the verdict (comment or approve) is decided by the fixed rules in `review::decide`.

pub mod antigravity;
pub mod api;
pub mod api_anthropic;
pub mod api_google;
pub mod api_responses;
mod api_stream;
pub mod api_tools;
mod callers;
pub mod claude;
pub mod codex;
mod coverage;
pub(crate) mod independent;
pub(crate) use crate::review::CoverageFailure;
pub(crate) use coverage::load as load_patch;
pub(crate) use coverage::patch_manifest;
pub(crate) use coverage::MANIFEST;
pub mod draw;
pub mod external;
pub mod kimi;
pub mod models;
pub mod probe;
mod recheck;
pub mod registry;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};

use crate::config::{Config, Pick};
use crate::forge::{Forge, Pr, Remote};
use crate::paths;
use crate::review::Verdict;
use crate::util::{run, run_raw, RunOpts};

/// Where checkouts live: the data directory, or a separate one for dry runs (see [`Workspace::root`]).
pub fn workspace_root(dry_run: bool) -> PathBuf {
    if dry_run {
        paths::data_dir().join("dry-run")
    } else {
        paths::data_dir()
    }
}

fn ctx_of(wt: &Path) -> PathBuf {
    wt.with_file_name(format!("{}-ctx", wt.file_name().unwrap().to_string_lossy()))
}

/// git in `cwd`. `env` carries the auth header for hosts that need one: a partial clone downloads file contents
/// lazily (worktree, diff), so every git command of a checkout must be able to authenticate, not only clone/fetch.
fn git(
    args: &[&str],
    cwd: &Path,
    secs: u64,
    env: Option<&HashMap<String, String>>,
) -> Result<String> {
    let mut v = vec!["git"];
    v.extend_from_slice(args);
    run(
        &v,
        RunOpts {
            cwd: Some(cwd),
            timeout: Duration::from_secs(secs),
            env,
            ..Default::default()
        },
    )
}

/// The environment for git commands against `remote`: the auth header goes in through GIT_CONFIG_* variables, so it
/// is never on a command line (visible to other processes) or saved in the mirror's config.
fn git_env(remote: &Remote) -> Option<HashMap<String, String>> {
    match remote {
        Remote::Git {
            header: Some(h), ..
        } => {
            let mut env: HashMap<String, String> = std::env::vars().collect();
            env.insert("GIT_CONFIG_COUNT".into(), "1".into());
            env.insert("GIT_CONFIG_KEY_0".into(), "http.extraHeader".into());
            env.insert("GIT_CONFIG_VALUE_0".into(), h.clone());
            env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
            Some(env)
        }
        // still never wait for an interactive credential prompt in the background
        _ => {
            let mut env: HashMap<String, String> = std::env::vars().collect();
            env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
            Some(env)
        }
    }
}

/// Checkouts of pull requests from one code-host account: a partial mirror per repository under `repos/`, and a
/// worktree per review under `work/` with the diff and commit list next to it.
pub struct Workspace {
    pub forge: Arc<dyn Forge>,
    /// Account id; the original GitHub account ("github") keeps the original directory names.
    pub account: String,
    /// Holds `repos/` and `work/`. A dry run from the window uses its own root: it runs in another process at the
    /// same time as the worker, and sharing the worktree of a PR would delete the files the worker is reviewing.
    pub root: PathBuf,
}

/// One lock per mirror: reviews of several PRs of one repository run at the same time, and git cannot clone into,
/// fetch into or add worktrees to one repository from two processes at once (`cannot lock ref`, `config.lock`).
fn mirror_lock(mirror: &Path) -> Arc<std::sync::Mutex<()>> {
    static L: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, Arc<std::sync::Mutex<()>>>>> =
        std::sync::OnceLock::new();
    L.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(mirror.to_path_buf())
        .or_default()
        .clone()
}

/// The PR ref has advanced past the revision the host gave us. A fresh poll
/// must select the revision, including its metadata, before we review it.
#[derive(Debug)]
pub(crate) struct HeadMoved;

impl std::fmt::Display for HeadMoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PR head changed during fetch")
    }
}

impl std::error::Error for HeadMoved {}

impl Workspace {
    fn prefix(&self, pr: &Pr) -> String {
        let r = pr.repo.replace('/', "__");
        if self.account == "github" {
            r
        } else {
            format!("{}__{r}", self.account)
        }
    }

    fn mirror(&self, pr: &Pr) -> PathBuf {
        self.root.join("repos").join(self.prefix(pr))
    }

    /// Fetch both refs under the mirror lock. A PR API may keep reporting
    /// an older base SHA long after the branch advances. Pin the fetched tip
    /// and use its merge base with the exact PR head throughout this check.
    fn fetch_target(
        &self,
        pr: &Pr,
        mirror: &Path,
        env: Option<&HashMap<String, String>>,
        timeout: u64,
    ) -> Result<String> {
        let target = format!("refs/remotes/origin/{}", pr.base);
        let head = format!("refs/autoreview/pr-{}", pr.number);
        git(
            &[
                "fetch",
                "-q",
                "--no-tags",
                "origin",
                &format!("+refs/heads/{}:{target}", pr.base),
                &format!("+{}:{head}", self.forge.head_ref(pr.number)),
            ],
            mirror,
            timeout,
            env,
        )?;
        let fetched = git(&["rev-parse", "--verify", &head], mirror, 60, env)?;
        let fetched = fetched.trim();
        if fetched != pr.head {
            crate::debug!(
                "{}: expected PR head {}, fetched {}",
                pr.key(),
                &pr.head[..8.min(pr.head.len())],
                &fetched[..8.min(fetched.len())]
            );
            anyhow::bail!(HeadMoved);
        }
        let tip = git(&["rev-parse", "--verify", &target], mirror, 60, env)?;
        let tip = tip.trim();
        anyhow::ensure!(!tip.is_empty(), "unable to resolve target branch");
        if !pr.base_sha.is_empty() && pr.base_sha != tip {
            crate::debug!(
                "{}: host base {}, using fetched target {} to compute merge base",
                pr.key(),
                pr.base_sha,
                tip
            );
        }
        Ok(tip.to_owned())
    }

    /// When the previous review still applies and the update is small, include the
    /// incremental diff beside the full diff (see [`write_incremental`]).
    pub fn checkout(&self, pr: &Pr, since: Option<ReviewPoint<'_>>) -> Result<(PathBuf, PathBuf)> {
        fs::create_dir_all(self.root.join("repos"))?;
        fs::create_dir_all(self.root.join("work"))?;
        let mirror = self.mirror(pr);
        let remote = self.forge.remote(&pr.repo)?;
        let env = git_env(&remote);
        let lock = mirror_lock(&mirror);
        let held = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !mirror.join(".git").exists() {
            let _ = fs::remove_dir_all(&mirror);
            let m = mirror.to_string_lossy().to_string();
            match &remote {
                Remote::Git { url, .. } => {
                    run(
                        &[
                            "git",
                            "clone",
                            "-q",
                            "--no-checkout",
                            "--filter=blob:none",
                            url,
                            &m,
                        ],
                        RunOpts {
                            timeout: Duration::from_secs(1800),
                            env: env.as_ref(),
                            ..Default::default()
                        },
                    )?;
                }
            }
        }
        let tip = self.fetch_target(pr, &mirror, env.as_ref(), 1800)?;
        let wt = self
            .root
            .join("work")
            .join(format!("{}-{}", self.prefix(pr), pr.number));
        self.remove_worktree(&mirror, &wt);
        // Symlinks in the PR are checked out as plain files, so they cannot point the reviewer outside the checkout.
        git(
            &["config", "core.symlinks", "false"],
            &mirror,
            60,
            env.as_ref(),
        )?;
        let wts = wt.to_string_lossy().to_string();
        git(
            &["worktree", "add", "-q", "--detach", &wts, &pr.head],
            &mirror,
            1800,
            env.as_ref(),
        )?;
        drop(held);
        match Self::prepare_context(&wt, pr, since, &tip, env.as_ref()) {
            Ok(ctx) => Ok((wt, ctx)),
            Err(err) => {
                self.cleanup(pr, &wt);
                Err(CoverageFailure::from(err).into())
            }
        }
    }

    fn prepare_context(
        wt: &Path,
        pr: &Pr,
        since: Option<ReviewPoint<'_>>,
        tip: &str,
        env: Option<&HashMap<String, String>>,
    ) -> Result<PathBuf> {
        let base = git(&["merge-base", "HEAD", tip], wt, 120, env)?
            .trim()
            .to_string();
        let ctx = ctx_of(wt);
        // Never reuse incremental files left by an interrupted checkout.
        fs::create_dir(&ctx).map_err(|e| anyhow!("cannot create fresh review context: {e}"))?;
        fs::write(ctx.join("merge_base.txt"), &base)?;
        fs::write(
            ctx.join("diffstat.txt"),
            git(
                &[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--stat=200",
                    &base,
                    "HEAD",
                ],
                wt,
                600,
                env,
            )?,
        )?;
        coverage::generate(wt, &ctx, &base, env, false)?;
        fs::write(
            ctx.join("commits.txt"),
            git(
                &["log", "--format=%h %an %s", &format!("{base}..HEAD")],
                wt,
                120,
                env,
            )?,
        )?;
        if let Some(prev) = since.filter(|s| s.head != pr.head) {
            match write_incremental(wt, &ctx, prev, &base, env) {
                Ok(true) => {
                    crate::info!(
                        "{}: reviewing the change since {}",
                        pr.key(),
                        short(prev.head)
                    )
                }
                Ok(false) => {}
                // the whole change is reviewed as before
                Err(e) => crate::warn!("{}: no diff since {}: {e:#}", pr.key(), short(prev.head)),
            }
        }
        Ok(ctx)
    }

    /// Recompute the comparison point even when the PR API hasn't observed a push.
    fn current_merge_base(&self, pr: &Pr) -> Result<String> {
        let mirror = self.mirror(pr);
        let env = git_env(&self.forge.remote(&pr.repo)?);
        let lock = mirror_lock(&mirror);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let tip = self.fetch_target(pr, &mirror, env.as_ref(), 120)?;
        let base = git(&["merge-base", &pr.head, &tip], &mirror, 120, env.as_ref())?;
        anyhow::ensure!(!base.trim().is_empty(), "unable to verify merge base");
        Ok(base.trim().to_owned())
    }

    pub fn cleanup(&self, pr: &Pr, wt: &Path) {
        let mirror = self.mirror(pr);
        let lock = mirror_lock(&mirror);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.remove_worktree(&mirror, wt);
    }

    /// Remove one review's worktree and its context; the caller holds the mirror's lock.
    fn remove_worktree(&self, mirror: &Path, wt: &Path) {
        let _ = fs::remove_dir_all(ctx_of(wt));
        if wt.exists() {
            let w = wt.to_string_lossy().to_string();
            let _ = run_raw(
                &["git", "worktree", "remove", "--force", &w],
                RunOpts {
                    cwd: Some(mirror),
                    ..Default::default()
                },
            );
            let _ = fs::remove_dir_all(wt);
        }
        if mirror.exists() {
            let _ = run_raw(
                &["git", "worktree", "prune"],
                RunOpts {
                    cwd: Some(mirror),
                    ..Default::default()
                },
            );
        }
    }
}

/// A newer commit is reviewed for what changed since the last review only when that change is at most this share
/// (of 10) of the whole PR's diff; a bigger one (a rebase, a rewrite) is reviewed whole.
const INCREMENTAL_MAX: usize = 6;
use crate::review::{INCREMENTAL_FILES, INCREMENTAL_PATCH};

fn short(sha: &str) -> &str {
    &sha[..8.min(sha.len())]
}

#[derive(Clone, Copy)]
pub struct ReviewPoint<'a> {
    pub head: &'a str,
    pub merge_base: &'a str,
}

/// Reuse a review only along the same history and against the same base. A merge can
/// change a caller outside the PR and invalidate what we concluded about the PR itself.
fn write_incremental(
    wt: &Path,
    ctx: &Path,
    prev: ReviewPoint<'_>,
    base: &str,
    env: Option<&HashMap<String, String>>,
) -> Result<bool> {
    if prev.merge_base.is_empty() || prev.merge_base != base {
        return Ok(false);
    }
    if git(
        &["merge-base", "--is-ancestor", prev.head, "HEAD"],
        wt,
        120,
        env,
    )
    .is_err()
    {
        return Ok(false);
    }
    let whole = fs::read_to_string(ctx.join("diff.patch"))?;
    let mine: std::collections::HashSet<String> = api_tools::split_diff(&whole)
        .into_iter()
        .map(|f| f.path)
        .collect();
    let since = coverage::generate(wt, ctx, prev.head, env, true)?;
    let patch: String = since.iter().map(|f| f.text.as_str()).collect();
    if patch.len() * 10 > whole.len() * INCREMENTAL_MAX {
        return Ok(false);
    }
    // Reverting a change can remove a file from the PR while changing a dependency.
    // The incremental file list is line-delimited. A path containing a
    // newline requires a full review.
    if since.iter().any(|f| f.path.contains(['\n', '\r'])) {
        return Ok(false);
    }
    if since.iter().any(|f| !mine.contains(&f.path)) {
        return Ok(false);
    }
    let files: Vec<&str> = since.iter().map(|f| f.path.as_str()).collect();
    fs::write(ctx.join(INCREMENTAL_FILES), files.join("\n"))?;
    fs::write(ctx.join(INCREMENTAL_PATCH), &patch)?;
    Ok(true)
}

/// One engine run that gave no verdict, for the PR's history.
#[derive(Debug, Clone)]
pub struct Failed {
    pub engine: String,
    /// The model the engine was set to use; empty = its default.
    pub model: String,
    pub error: String,
}

/// A temporary model-service outage. This marker survives the team task
/// journal and lets the review lifecycle retry it without treating it as a
/// coverage or checkpoint failure.
#[derive(Debug, Clone)]
pub(crate) struct TransientService {
    pub message: String,
    /// Absolute Unix time supplied by the service, when available.
    pub retry_at: Option<f64>,
}

impl TransientService {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_at: None,
        }
    }

    pub(crate) fn at(message: impl Into<String>, retry_at: Option<f64>) -> Self {
        Self {
            message: message.into(),
            retry_at,
        }
    }
}

impl std::fmt::Display for TransientService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for TransientService {}

pub trait Reviewer: Send + Sync {
    fn current_merge_base(&self, pr: &Pr) -> Result<String>;
    /// Returns (checkout, context dir with diff/commit files). `since` = the commit the last review looked at.
    fn checkout(&self, pr: &Pr, since: Option<ReviewPoint<'_>>) -> Result<(PathBuf, PathBuf)>;
    /// `started(engine, model)` is called as each engine begins, so the window can say which one is at it.
    #[allow(clippy::too_many_arguments)]
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        failed: &mut Vec<Failed>,
        started: &dyn Fn(&str, &str),
    ) -> Result<Verdict>;
    fn cleanup(&self, pr: &Pr, wt: &Path);
    /// The engine (and model) that reviews `pr` first; an empty engine = not known.
    fn primary(&self, _cfg: &Config, _pr: &Pr) -> Pick {
        Pick {
            engine: String::new(),
            model: String::new(),
        }
    }
}

pub use crate::util::safe_env;
pub use registry::engine_named;

/// Display name of the code host, for the prompt.
pub fn platform(kind: &str) -> &'static str {
    crate::forge::registry::builtin(kind).map_or("Git", |b| b.name)
}

/// Picks the engine for each pull request (per-repository rules, then the default) and runs it on the shared
/// workspace.
pub struct Router {
    pub ws: Arc<Workspace>,
    pub platform: &'static str,
    pub me: String,
}

/// Run the (engine, model) pairs in `order` until one gives a verdict: when one fails for any reason (out of quota,
/// signed out, a timeout, an answer that is not a verdict) the next takes over, since a review that gets done beats one
/// that waits. Not when the review was stopped on purpose (a direct approval, the worker exiting). When all fail, the
/// error carries every message, in the order they ran. Every run that failed is added to `failed`.
pub fn with_failover(
    key: &str,
    order: &[Pick],
    failed: &mut Vec<Failed>,
    started: &dyn Fn(&str, &str),
    run: impl Fn(&Pick) -> Result<Verdict>,
) -> Result<Verdict> {
    let _scope = crate::util::track_in_process(key);
    if order.is_empty() {
        bail!("no review engine is switched on");
    }
    let mut errors: Vec<String> = vec![];
    let mut coverage_failed = false;
    for (i, p) in order.iter().enumerate() {
        let name = &p.engine;
        if crate::util::stop_requested(key) {
            bail!("the review was stopped");
        }
        started(name, &p.model);
        if crate::util::stop_requested(key) {
            bail!("the review was stopped");
        }
        let err = match run(p) {
            Ok(_) if crate::util::stop_requested(key) => bail!("the review was stopped"),
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        coverage_failed |= err.is::<CoverageFailure>();
        failed.push(Failed {
            engine: name.clone(),
            model: p.model.clone(),
            error: format!("{err:#}"),
        });
        // two models of one engine: say which
        let label = if order.iter().filter(|o| o.engine == *name).count() > 1 && !p.model.is_empty()
        {
            format!("{name} ({})", p.model)
        } else {
            name.clone()
        };
        errors.push(if i == 0 {
            format!("{err:#}")
        } else {
            format!("{label}: {err:#}")
        });
        if crate::util::stop_requested(key) {
            break;
        }
        if let Some(next) = order.get(i + 1) {
            crate::warn!(
                "{key}: {label} failed ({err:#}); trying {} {}",
                next.engine,
                next.model
            );
        }
    }
    let message = errors.join("\n");
    if coverage_failed {
        bail!(CoverageFailure(message));
    }
    Err(anyhow!(message))
}

/// Why an engine could not give a verdict, as far as its message tells.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Trouble {
    /// Out of quota or rate limited: it will work again later, by itself. `until` = when, if the message says.
    Quota { until: Option<f64> },
    /// Cannot run here at all (not installed, signed out, a bad key) until someone fixes it.
    Unavailable,
    /// Anything else: a timeout, a malformed answer, a crash.
    Other,
}

/// Sort an engine's error message (`now` in unix seconds, for "try again in 2 hours").
pub fn classify(msg: &str, now: f64) -> Trouble {
    use regex_lite::Regex;
    let m = msg.to_lowercase();
    let quota = [
        "usage limit",
        "rate limit",
        "rate_limit",
        "ratelimit",
        "quota",
        "credit balance",
        "insufficient_quota",
        "insufficient balance",
        "resource_exhausted",
        "hit your limit",
        "limit reached",
        "too many requests",
        "out of credits",
        "billing",
        "余额不足",
        "额度",
        "限流",
    ];
    // Claude Code names the limit in between: "You've hit your 5-hour limit · resets 4pm", "… your weekly limit …"
    let hit = Regex::new(r"\b(?:hit|reached) (?:your|the) (?:[\w-]+ ){0,3}limit\b").unwrap();
    if quota.iter().any(|w| m.contains(w))
        || hit.is_match(&m)
        || Regex::new(r"\b429\b").unwrap().is_match(&m)
    {
        return Trouble::Quota {
            until: reset_time(&m, now),
        };
    }
    let unavailable = [
        "not found on path",
        "no such file",
        "not logged in",
        "not signed in",
        "please run /login",
        "please log in",
        "please login",
        "invalid api key",
        "invalid x-api-key",
        "invalid_api_key",
        "incorrect api key",
        "authentication",
        "unauthorized",
        "api key not valid",
        "oauth token has expired",
        // Claude Code when its sign-in expired and the refresh token no longer works:
        // "Failed to authenticate: OAuth session expired and could not be refreshed"
        "failed to authenticate",
        "session expired",
        "could not be refreshed",
        // Gemini CLI with no sign-in configured
        "please set an auth method",
        // Kimi Code before its first sign-in: "No model configured. Run `kimi` and use /login to sign in, …"
        "no model configured",
        "/login to sign in",
        // Antigravity CLI in print mode before its first sign-in
        "authentication required",
    ];
    if unavailable.iter().any(|w| m.contains(w)) || Regex::new(r"\b401\b").unwrap().is_match(&m) {
        return Trouble::Unavailable;
    }
    Trouble::Other
}

/// The next time it is `h:min` on this machine's clock, after `now`.
fn next_local(now: f64, h: u32, min: u32) -> Option<f64> {
    use chrono::{Local, TimeZone};
    let base = Local.timestamp_opt(now as i64, 0).single()?;
    let mut day = base.date_naive();
    for _ in 0..2 {
        let t = day
            .and_hms_opt(h, min, 0)?
            .and_local_timezone(Local)
            .earliest()?;
        if t.timestamp() as f64 > now {
            return Some(t.timestamp() as f64);
        }
        day = day.succ_opt()?;
    }
    None
}

/// When a quota message says the limit lifts: "…|1736280000" (Claude), "try again in 2 hours 5 minutes" (Codex),
/// "retry in 23.5s" / "retry after 60 seconds" (Gemini, APIs). Kept within a minute and a day from now.
fn reset_time(m: &str, now: f64) -> Option<f64> {
    Some(reset_at(m, now)?.clamp(now + 60.0, now + 86400.0))
}

/// The same time exactly as stated (`m` in lower case). An API's limit per minute often lifts within seconds.
fn reset_at(m: &str, now: f64) -> Option<f64> {
    use regex_lite::Regex;
    let at = if let Some(c) = Regex::new(r"\|(\d{10})\b").unwrap().captures(m) {
        c[1].parse::<f64>().ok()?
    } else if let Some(c) = Regex::new(r"resets\s+(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)")
        .unwrap()
        .captures(m)
    {
        // Claude Code: "5-hour limit reached · resets 3pm (Asia/Shanghai)": the next 3 pm, in this machine's time
        let h: u32 = c[1].parse().ok()?;
        let min: u32 = c.get(2).map_or(Some(0), |x| x.as_str().parse().ok())?;
        let h = h % 12 + if &c[3] == "pm" { 12 } else { 0 };
        next_local(now, h, min)?
    } else {
        let c = Regex::new(
            r"(?:try again|retry|resets?)\s+(?:in|after)\s+((?:[\d.]+\s*[a-z]+[\s,]*(?:and\s+)?)+)",
        )
        .unwrap()
        .captures(m)?;
        let mut secs = 0.0;
        for p in Regex::new(r"([\d.]+)\s*([a-z]+)")
            .unwrap()
            .captures_iter(&c[1])
        {
            let n: f64 = p[1].parse().ok()?;
            let unit = &p[2];
            secs += n * if unit.starts_with('d') {
                86400.0
            } else if unit.starts_with('h') {
                3600.0
            } else if unit.starts_with("ms") {
                0.001
            } else if unit.starts_with('m') {
                60.0
            } else {
                1.0
            };
        }
        if secs <= 0.0 {
            return None;
        }
        now + secs
    };
    Some(at)
}

/// One review engine: turn a prompt and a checkout into a verdict.
pub trait Engine {
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        platform: &str,
    ) -> Result<Verdict>;
}

impl Reviewer for Router {
    fn current_merge_base(&self, pr: &Pr) -> Result<String> {
        self.ws.current_merge_base(pr)
    }

    fn checkout(&self, pr: &Pr, since: Option<ReviewPoint<'_>>) -> Result<(PathBuf, PathBuf)> {
        self.ws.checkout(pr, since)
    }

    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        failed: &mut Vec<Failed>,
        started: &dyn Fn(&str, &str),
    ) -> Result<Verdict> {
        // Validate before failover too. No alternative engine can fix a
        // missing or inconsistent patch.
        let files = coverage::load(ctx).map_err(CoverageFailure::from)?;
        // Preserve the preflight result even if every engine fails before
        // it can attach unseen paths to a verdict for the text files.
        let opaque: Vec<_> = files
            .iter()
            .filter(|f| api_tools::opaque_section(&f.text))
            .map(|f| f.path.clone())
            .collect();
        if opaque.len() == files.len() {
            let mut verdict = Verdict::default();
            verdict.meta.engine = self.primary(cfg, pr).engine;
            coverage::mark_opaque(&mut verdict, opaque, cfg.language == "en");
            return Ok(verdict);
        }
        let audit = callers::Audit::prepare(cfg, wt, &files, &pr.tracking_key());
        let followup = cfg.review.followup();
        let independent = followup == crate::config::Followup::OtherTargeted;
        let dual = followup == crate::config::Followup::DualFull;
        let plan = (!dual && followup != crate::config::Followup::Off)
            .then(|| recheck::Plan::build(files, ctx, wt, cfg));
        let mut order = draw::review_order(cfg, &pr.repo, &self.me);
        if !order.is_empty() {
            order.retain(|p| cfg.compatible_route(p));
            if order.is_empty() {
                bail!(crate::i18n::t(&cfg.language, "api.native_gemini"));
            }
        }
        with_failover(&pr.tracking_key(), &order, failed, started, |p| {
            // A previous attempt (possibly a sibling) may have rejected
            // this protocol since the draw. Do not charge another request.
            if !cfg.compatible_route(p) {
                bail!(crate::i18n::t(&cfg.language, "api.native_gemini"));
            }
            let mut c = registry::with_exact_model(cfg, &p.engine, &p.model);
            if independent || dual || !audit.windows.is_empty() {
                c.inputs = Some(audit.inputs());
            }
            if let Some(task) = &c.task {
                task.select_engine(&p.engine, &p.model)?;
                c.review.timeout_min = c
                    .review
                    .timeout_min
                    .min(task.remaining()?.as_secs_f64() / 60.);
            }
            let engine = engine_named(&c, &p.engine)?;
            let start = std::time::Instant::now();
            let mut v = engine.ask(&c, pr, wt, ctx, discussion, self.platform)?;
            if dual {
                v.meta.actual_models = independent::ids(&c)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
            }
            audit.finish(&c, &mut v);
            if let Some(plan) = &plan {
                if crate::util::stop_requested(&pr.tracking_key()) {
                    bail!("the review was stopped");
                }
                plan.run(&c, pr, ctx, start, &mut v, |limited, dir| {
                    if independent {
                        return independent::Verifier {
                            primary: &c,
                            pick: p,
                            order: &order,
                            pr,
                            wt,
                            discussion,
                            platform: self.platform,
                        }
                        .ask(limited, dir);
                    }
                    engine.ask(limited, pr, wt, dir, discussion, self.platform)
                })?;
            }
            v.meta.required_policy = cfg.review.required_policy(&pr.repo, &self.me);
            if cfg.review.required_checks(&pr.repo, &self.me)
                && v.partial()
                && !v.meta.has_coverage_gap()
            {
                v.meta.required_gaps.push(v.unable_reason.clone());
            }
            Ok(v)
        })
        .map_err(|err| {
            if opaque.is_empty() || err.is::<TransientService>() {
                err
            } else {
                let reason = coverage::opaque_reason(&opaque, cfg.language == "en");
                CoverageFailure(format!("{reason}\n{err:#}")).into()
            }
        })
    }

    fn primary(&self, cfg: &Config, pr: &Pr) -> Pick {
        draw::review_order(cfg, &pr.repo, &self.me)
            .into_iter()
            .next()
            .unwrap_or(Pick {
                engine: String::new(),
                model: String::new(),
            })
    }

    fn cleanup(&self, pr: &Pr, wt: &Path) {
        self.ws.cleanup(pr, wt)
    }
}

/// For engines without a native structured-output option: how to answer.
/// For engines that take the prompt only as a command-line argument (too short for a PR's text on Windows): the
/// prompt goes into a file of the context directory, and the short request to read it is returned.
pub fn prompt_in_file(ctx: &Path, prompt: &str) -> Result<String> {
    let p = ctx.join("review-prompt.md");
    std::fs::write(&p, prompt)?;
    Ok(format!(
        "Your task is in the file {}. Read all of it with your file tools first, then follow its instructions exactly and reply with the JSON verdict only.",
        p.display()
    ))
}

pub fn json_only(lang: &str) -> String {
    let lead = if lang == "en" {
        "Reply with exactly one JSON object that follows this JSON Schema, with no other text:"
    } else {
        "只回复一个符合下面 JSON Schema 的 JSON 对象，不要输出任何其他文字："
    };
    format!(
        "{lead}
```json
{}
```",
        crate::review::SCHEMA.trim()
    )
}

/// Read a verdict an engine wrote as JSON text: alone, in a ```json fence, or with prose around it. Prose can hold
/// braces of its own (Kimi Code once opened with `` `bp_pass:{pass_id}` `` and the verdict came after it in a fence),
/// so the verdict is the last fenced JSON object, or else the last object in the text that has a verdict's fields.
pub fn verdict_from_text(text: &str) -> Result<Verdict> {
    let looks_like =
        |v: &serde_json::Value| v.get("summary").is_some() || v.get("findings").is_some();
    // ``` blocks: every other piece between fences, without its language tag
    let fenced = text.split("```").skip(1).step_by(2).filter_map(|b| {
        let body = b.strip_prefix("json").unwrap_or(b);
        serde_json::from_str::<serde_json::Value>(body.trim()).ok()
    });
    let mut found: Option<serde_json::Value> = fenced.filter(looks_like).last();
    let mut first_err = None;
    if found.is_none() {
        for (i, _) in text.match_indices('{') {
            // the first value from here on; what follows it is not read
            match serde_json::Deserializer::from_str(&text[i..])
                .into_iter::<serde_json::Value>()
                .next()
            {
                Some(Ok(v)) if looks_like(&v) => found = Some(v),
                Some(Err(e)) if first_err.is_none() => first_err = Some(e),
                _ => {}
            }
        }
    }
    match (found, first_err) {
        (Some(v), _) => crate::review::validate_verdict(&v),
        (None, Some(e)) => Err(anyhow!("the verdict is not valid JSON: {e}")),
        (None, None) => Err(anyhow!("no JSON verdict in the reply")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The change since the last reviewed commit is written only for the PR's own files, only when it is small next to
    /// the whole diff, and not when that commit is gone.
    #[test]
    fn the_change_since_the_last_review_is_written_when_small() {
        let d = tempfile::tempdir().unwrap();
        let (wt, ctx) = (d.path().join("wt"), d.path().join("ctx"));
        fs::create_dir_all(&wt).unwrap();
        fs::create_dir_all(&ctx).unwrap();
        let g = |args: &[&str]| git(args, &wt, 60, None).unwrap().trim().to_string();
        let commit = |files: &[(&str, String)], msg: &str| {
            for (f, text) in files {
                fs::write(wt.join(f), text).unwrap();
            }
            g(&["add", "-A"]);
            g(&[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                msg,
            ]);
            g(&["rev-parse", "HEAD"])
        };
        let lines =
            |tag: &str, n: usize| (0..n).map(|i| format!("{tag} {i}\n")).collect::<String>();
        g(&["init", "-q"]);
        let base = commit(
            &[
                ("a.rs", lines("a", 50)),
                ("b.rs", lines("b", 50)),
                ("c.rs", lines("c", 5)),
            ],
            "base",
        );
        // the PR: a.rs and b.rs rewritten
        let reviewed = commit(&[("a.rs", lines("A", 50)), ("b.rs", lines("B", 50))], "pr");
        // the newer commit: one line of a.rs
        let head = commit(
            &[("a.rs", lines("A", 50).replace("A 7\n", "fixed\n"))],
            "fix",
        );
        let whole = |ctx: &Path| {
            fs::write(
                ctx.join("diff.patch"),
                g(&["diff", "-U8", &base, "HEAD"]) + "\n",
            )
            .unwrap()
        };
        whole(&ctx);
        let point = |head| ReviewPoint {
            head,
            merge_base: &base,
        };
        assert!(write_incremental(&wt, &ctx, point(&reviewed), &base, None).unwrap());
        assert_eq!(
            fs::read_to_string(ctx.join(INCREMENTAL_FILES)).unwrap(),
            "a.rs"
        );
        let patch = fs::read_to_string(ctx.join(INCREMENTAL_PATCH)).unwrap();
        assert!(
            patch.contains("+fixed") && !patch.contains("b.rs"),
            "{patch}"
        );
        // a commit that is not here: the whole PR
        let gone = "0123456789abcdef0123456789abcdef01234567";
        assert!(!write_incremental(&wt, &ctx, point(gone), &base, None).unwrap());
        // The last round also changed c.rs. Reverting just that file removes it from
        // the current PR diff and must not produce an empty incremental review.
        let with_c = commit(&[("c.rs", lines("C", 5))], "include caller");
        commit(&[("c.rs", lines("c", 5))], "revert caller");
        whole(&ctx);
        assert!(!write_incremental(&wt, &ctx, point(&with_c), &base, None).unwrap());
        // most of the PR rewritten since: the whole PR
        commit(
            &[("a.rs", lines("x", 50)), ("b.rs", lines("y", 50))],
            "rewrite",
        );
        whole(&ctx);
        assert!(!write_incremental(&wt, &ctx, point(&head), &base, None).unwrap());

        // A force-pushed sibling with the same tree still requires a fresh review.
        g(&["checkout", "-q", "--detach", &base]);
        commit(
            &[("a.rs", lines("A", 50)), ("b.rs", lines("B", 50))],
            "new history",
        );
        whole(&ctx);
        assert!(!write_incremental(&wt, &ctx, point(&reviewed), &base, None).unwrap());
    }

    #[test]
    fn merging_an_upstream_caller_invalidates_the_review_of_the_callee() {
        let d = tempfile::tempdir().unwrap();
        let wt = d.path();
        let ctx = tempfile::tempdir().unwrap();
        let g = |args: &[&str]| git(args, wt, 60, None).unwrap().trim().to_owned();
        let commit = |path, content: &str| {
            fs::write(wt.join(path), content).unwrap();
            g(&["add", path]);
            g(&[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                path,
            ]);
            g(&["rev-parse", "HEAD"])
        };
        g(&["init", "-q"]);
        commit("provider.js", "more(1)");
        let base = commit(
            "more.js",
            "function more(cursor) { return cursor !== null; }",
        );
        g(&["checkout", "-qb", "topic"]);
        let reviewed = commit(
            "more.js",
            "function more(cursor) { return Boolean(cursor); }",
        );
        g(&["checkout", "-q", "--detach", &base]);
        let upstream = commit("provider.js", "more(0)");
        g(&["checkout", "-q", "topic"]);
        g(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "merge",
            "-q",
            "--no-edit",
            &upstream,
        ]);
        let diff = g(&["diff", "-U8", &upstream, "HEAD"]);
        assert!(diff.contains("more.js") && !diff.contains("provider.js"));
        fs::write(ctx.path().join("diff.patch"), diff).unwrap();
        for previous in [&base[..], ""] {
            let point = ReviewPoint {
                head: &reviewed,
                merge_base: previous,
            };
            assert!(!write_incremental(wt, ctx.path(), point, &upstream, None).unwrap());
            assert!(!ctx.path().join(INCREMENTAL_PATCH).exists());
        }
    }

    /// Regression (code review): a dry run from the window used the worker's directories, and checking out deleted
    /// the worktree the worker was reviewing in.
    #[test]
    fn dry_runs_check_out_apart_from_the_worker() {
        let (real, dry) = (workspace_root(false), workspace_root(true));
        assert_ne!(real, dry);
        assert!(
            !real.join("work").starts_with(dry.join("work"))
                && !dry.join("work").starts_with(real.join("work"))
        );
    }

    #[test]
    fn discussion_keeps_its_newest_part() {
        assert_eq!(crate::util::keep_last("评论一二三", 3), "一二三");
        assert_eq!(crate::util::keep_last("ab", 5), "ab");
    }

    #[test]
    fn verdicts_from_text() {
        let v = verdict_from_text(
            "Here you go:\n```json\n{\"summary\":\"ok\",\"findings\":[],\"approve_recommended\":true,\"unable_reason\":\"\"}\n```",
        )
        .unwrap();
        assert!(v.approve_recommended);
        assert!(verdict_from_text("no json").is_err());
        assert!(verdict_from_text("{\"summary\": 1}").is_err());
    }

    /// Seen from Kimi Code: prose with braces of its own before the fenced verdict; and prose after it ending in `}`.
    #[test]
    fn braces_in_the_prose_around_a_verdict_are_skipped() {
        let verdict = r#"{"summary":"ok","findings":[{"severity":"low","path":"a.rs","line":3,"title":"t"}],"approve_recommended":true,"unable_reason":""}"#;
        let before = format!("Checked the cookie path `bp_pass:{{pass_id}}` and `{{a: 1}}`.\n\n```json\n{verdict}\n```\n");
        assert_eq!(verdict_from_text(&before).unwrap().findings.len(), 1);
        let after = format!("{verdict}\n\nNote: the map is `{{k}}`");
        assert!(verdict_from_text(&after).unwrap().approve_recommended);
        let bare = format!("Here: {verdict} done }}");
        assert!(verdict_from_text(&bare).is_ok());
        // two verdicts: the last one counts
        let two = format!(
            "{}\n```json\n{verdict}\n```",
            verdict.replace("true", "false")
        );
        assert!(verdict_from_text(&two).unwrap().approve_recommended);
        // a verdict cut off midway still says so
        let cut = &verdict[..60];
        assert!(verdict_from_text(cut)
            .unwrap_err()
            .to_string()
            .contains("EOF while parsing"));
    }

    #[test]
    fn env_hides_credentials_but_keeps_the_engines_login() {
        std::env::set_var("RW_TEST_API_KEY", "x");
        std::env::set_var("RW_TEST_OTHER_TOKEN", "y");
        let env = safe_env(&["RW_TEST_API_KEY"]);
        assert!(env.contains_key("RW_TEST_API_KEY"));
        assert!(!env.contains_key("RW_TEST_OTHER_TOKEN"));
    }

    #[test]
    fn git_auth_stays_off_the_command_line() {
        let env = git_env(&Remote::Git {
            url: "https://x/y.git".into(),
            header: Some("Authorization: Basic abc".into()),
        })
        .unwrap();
        assert_eq!(env["GIT_CONFIG_KEY_0"], "http.extraHeader");
        assert_eq!(env["GIT_CONFIG_VALUE_0"], "Authorization: Basic abc");
        let plain = git_env(&Remote::Git {
            url: "https://x/y.git".into(),
            header: None,
        })
        .unwrap();
        assert!(!plain.contains_key("GIT_CONFIG_COUNT"));
        assert_eq!(plain["GIT_TERMINAL_PROMPT"], "0");
    }

    #[test]
    fn engine_errors_are_sorted() {
        let now = 1_000_000.0;
        assert_eq!(
            classify(
                "Claude returned an error: \"Claude AI usage limit reached|1000900\"",
                now
            ),
            Trouble::Quota { until: None } // not ten digits: no time
        );
        assert_eq!(
            classify(
                "Claude returned an error: \"Claude AI usage limit reached|1736280000\"",
                1_736_270_000.0
            ),
            Trouble::Quota {
                until: Some(1_736_280_000.0)
            }
        );
        assert_eq!(
            classify(
                "Codex exited 1: You've hit your usage limit. Try again in 2 hours 5 minutes.",
                now
            ),
            Trouble::Quota {
                until: Some(now + 7500.0)
            }
        );
        assert_eq!(
            classify(
                "Gemini exited 1: 429 RESOURCE_EXHAUSTED. Please retry in 30s.",
                now
            ),
            Trouble::Quota {
                until: Some(now + 60.0)
            } // at least a minute
        );
        assert_eq!(
            classify("HTTP 429 Too Many Requests", now),
            Trouble::Quota { until: None }
        );
        // "resets 3pm": the next 3 pm on this machine, within a day
        let Trouble::Quota { until: Some(t) } =
            classify("You've hit your limit · resets 3pm (Asia/Shanghai)", now)
        else {
            panic!("no reset time")
        };
        use chrono::{Local, TimeZone, Timelike};
        let lt = Local.timestamp_opt(t as i64, 0).unwrap();
        assert!((lt.hour(), lt.minute()) == (15, 0) && t > now && t <= now + 86400.0);
        // Claude Code names the limit (seen 2026-11-24 and 26: the backup engine did not take over)
        for msg in [
            "Claude returned an error: \"You've hit your 5-hour limit · resets 4pm (Asia/Singapore)\"",
            "Claude returned an error: \"You've hit your weekly limit · resets 5pm (Asia/Singapore)\"",
            "You've hit your Opus limit · resets 7:20pm (Asia/Singapore)",
        ] {
            let Trouble::Quota { until: Some(t) } = classify(msg, now) else {
                panic!("not taken for a quota with a reset time: {msg}")
            };
            assert!(t > now && t <= now + 86400.0, "{msg}");
        }
        assert_eq!(
            classify("the time limit of the test was hit", now),
            Trouble::Other
        );
        assert_eq!(
            classify("Your credit balance is too low", now),
            Trouble::Quota { until: None }
        );
        assert_eq!(
            classify("Claude Code (\"claude\") not found on PATH", now),
            Trouble::Unavailable
        );
        assert_eq!(
            classify("Invalid API key · Please run /login", now),
            Trouble::Unavailable
        );
        assert_eq!(
            classify("HTTP 401: unauthorized", now),
            Trouble::Unavailable
        );
        // seen in use
        assert_eq!(
            classify(
                "Claude returned an error: \"Failed to authenticate: OAuth session expired and could not be refreshed\"",
                now
            ),
            Trouble::Unavailable
        );
        assert_eq!(
            classify("Claude did not finish within 20 minutes", now),
            Trouble::Other
        );
        assert_eq!(
            classify("Claude gave no structured verdict: line 1429", now),
            Trouble::Other
        );
    }

    #[test]
    fn the_next_engine_steps_in_when_one_cannot_run() {
        use std::cell::RefCell;
        let ran = RefCell::new(vec![]);
        let run = |fail: &'static str, bad: &'static [&'static str]| {
            let ran = &ran;
            move |p: &Pick| -> Result<Verdict> {
                let name = p.engine.as_str();
                ran.borrow_mut().push(name.to_string());
                if bad.contains(&name) {
                    anyhow::bail!("{fail}")
                }
                Ok(crate::review::tests::clean())
            }
        };
        let order = |v: &[&str]| {
            v.iter()
                .map(|s| Pick {
                    engine: s.to_string(),
                    model: String::new(),
                })
                .collect::<Vec<_>>()
        };
        // one engine only: its error stands
        assert!(with_failover(
            "k",
            &order(&["claude"]),
            &mut vec![],
            &|_, _| {},
            run("usage limit reached", &["claude"])
        )
        .is_err());
        // any failure: the next reviews
        for msg in [
            "did not finish within 20 minutes",
            "the reply is not a verdict: expected value at line 1",
            "Claude exited Some(1): something broke",
            "usage limit reached",
            "Claude Code (\"claude\") not found on PATH",
            "Claude returned an error: \"You've hit your 5-hour limit · resets 4pm (Asia/Singapore)\"",
        ] {
            ran.borrow_mut().clear();
            let mut failed = vec![];
            assert!(with_failover("k", &order(&["claude", "codex", "kimi"]), &mut failed, &|_, _| {}, run(msg, &["claude"])).is_ok());
            assert_eq!(*ran.borrow(), ["claude", "codex"]);
            // the failure is kept for the history
            assert_eq!(failed.iter().map(|f| (f.engine.as_str(), f.error.as_str())).collect::<Vec<_>>(), [("claude", msg)]);
        }
        // all fail: every one ran, and the error says each
        ran.borrow_mut().clear();
        let mut failed = vec![];
        let e = with_failover(
            "k",
            &order(&["claude", "codex"]),
            &mut failed,
            &|_, _| {},
            run("broke", &["claude", "codex"]),
        )
        .unwrap_err();
        assert_eq!(*ran.borrow(), ["claude", "codex"]);
        assert_eq!(
            format!("{e:#}"),
            "broke
codex: broke"
        );
        assert_eq!(failed.len(), 2);
        // stopped on purpose (a direct approval) while it ran: no other engine
        ran.borrow_mut().clear();
        let stopped = |p: &Pick| -> Result<Verdict> {
            ran.borrow_mut().push(p.engine.clone());
            let _running = crate::util::track_in_process("k-stopped");
            assert!(crate::util::abort("k-stopped"));
            anyhow::bail!("the review was stopped")
        };
        assert!(with_failover(
            "k-stopped",
            &order(&["claude", "codex"]),
            &mut vec![],
            &|_, _| {},
            stopped
        )
        .is_err());
        assert_eq!(*ran.borrow(), ["claude"]);
        // A successful result delivered after cancellation is also stale.
        assert!(with_failover(
            "late-verdict",
            &order(&["claude", "codex"]),
            &mut vec![],
            &|_, _| {},
            |_| {
                assert!(crate::util::abort("late-verdict"));
                Ok(crate::review::tests::clean())
            }
        )
        .is_err());
        // the next review of that PR is not held back by the old stop
        ran.borrow_mut().clear();
        assert!(with_failover(
            "k-stopped",
            &order(&["claude", "codex"]),
            &mut vec![],
            &|_, _| {},
            run("usage limit reached", &["claude"])
        )
        .is_ok());
        assert_eq!(*ran.borrow(), ["claude", "codex"]);
        // none switched on
        assert!(with_failover("k", &[], &mut vec![], &|_, _| {}, run("x", &[])).is_err());
    }

    /// Codex prints a banner, echoes the whole prompt (the PR text, which may hold error lines of its own), retries,
    /// and only then says what failed. The review error is that last word, so a signed-out Codex is seen as such and
    /// the backup engine takes over (it was cut to the first 300 characters before, which held only the banner).
    /// Shape taken from codex-cli 0.169.0 run signed out.
    #[test]
    fn a_signed_out_codex_is_recognised_behind_its_banner() {
        let banner = "OpenAI Codex v0.169.0 (research preview)\n--------\nworkdir: C:\\tmp\\wt\nmodel: gpt-5\n\
                      provider: openai\napproval: never\nsandbox: read-only\n\
                      session id: 01a20698-0000-0000-0000-000000000000\n--------\nuser\n";
        let prompt = "You are reviewing a pull request. ".repeat(200)
            + "\nerror: linking with link.exe failed: exit code: 1181\n\
               Error: rate limit exceeded while calling upstream\nERROR: pasted into the PR text\n";
        let retries: String = (1..=9)
            .map(|i| format!("ERROR: Reconnecting... {}/5\n", i.min(5)))
            .collect();
        let tail = format!(
            "\n{retries}ERROR: unexpected status 401 Unauthorized: Missing bearer or basic authentication in header\n"
        );
        let msg = format!(
            "Codex exited Some(1) without a verdict: {}",
            crate::util::cli_error(&format!("{banner}{prompt}{tail}"), 300)
        );
        assert_eq!(classify(&msg, 0.0), Trouble::Unavailable, "{msg}");
        // the engine's own last word is not an ERROR line (a crash): an ERROR line echoed from the PR text must not
        // decide; the crash is Other, so the review fails instead of handing over
        let msg = crate::util::cli_error(
            &format!("{banner}{prompt}thread 'main' panicked at src/main.rs:1:1:\nboom\n"),
            300,
        );
        assert_eq!(classify(&msg, 0.0), Trouble::Other, "{msg}");
        assert!(!msg.contains('\n'), "one line for the notification: {msg}");
        // the engine's 401 followed by a line of its own still counts
        let msg = crate::util::cli_error(&format!("{banner}{prompt}{tail}tokens used: 0\n"), 300);
        assert_eq!(classify(&msg, 0.0), Trouble::Unavailable, "{msg}");
        // no ERROR line: the end of the output, where the error is, not the banner
        let msg = crate::util::cli_error(
            &format!("{banner}{prompt}you have hit your usage limit"),
            300,
        );
        assert!(
            matches!(classify(&msg, 0.0), Trouble::Quota { .. }),
            "{msg}"
        );
    }

    /// Gemini with no sign-in prints a JSON error: its message is the error, and it counts as unavailable, so the
    /// backup engine takes over. Shape taken from Gemini CLI 0.68.0 with an empty home.
    #[test]
    fn a_gemini_without_sign_in_hands_over_to_the_backup() {
        let msg = crate::util::cli_error(
            r#"{"error":{"message":"Please set an Auth method in your settings.json or specify one of the following environment variables before running: GEMINI_API_KEY, GOOGLE_GENAI_USE_VERTEXAI","code":41}}"#,
            300,
        );
        assert!(msg.starts_with("Please set an Auth method"), "{msg}");
        assert_eq!(classify(&msg, 0.0), Trouble::Unavailable);
    }
}
